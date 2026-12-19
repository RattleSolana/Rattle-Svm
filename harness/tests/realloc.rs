//! `#[realloc(space = N, payer = p, zero)]`: resizing an account as its
//! accounts load, its rent topped up or refunded.

use litesvm::LiteSVM;
use solana_account::Account;
use solana_address::Address;
use solana_instruction::{AccountMeta, Instruction};
use solana_keypair::Keypair;
use solana_message::Message;
use solana_signer::Signer;
use solana_transaction::Transaction;

const SRC: &str = r#"
use sol::*;

#[repr(C)]
struct Vault {
    amount: u64,
}

#[accounts]
struct Grow {
    #[signer]
    #[writable]
    payer: Account,
    #[writable]
    #[realloc(space = 300, payer = payer, zero)]
    vault: Account<Vault>,
    #[address("11111111111111111111111111111111")]
    system: Account,
}

#[accounts]
struct Shrink {
    #[signer]
    #[writable]
    payer: Account,
    #[writable]
    #[realloc(space = 16, payer = payer)]
    vault: Account<Vault>,
    #[address("11111111111111111111111111111111")]
    system: Account,
}

#[accounts]
struct Huge {
    #[signer]
    #[writable]
    payer: Account,
    #[writable]
    #[realloc(space = 20000, payer = payer)]
    vault: Account<Vault>,
    #[address("11111111111111111111111111111111")]
    system: Account,
}

#[accounts]
struct Both {
    #[signer]
    #[writable]
    payer: Account,
    #[writable]
    #[realloc(space = 16, payer = payer)]
    vault: Account<Vault>,
    #[address("11111111111111111111111111111111")]
    system: Account,
    #[writable]
    #[realloc(space = 300, payer = payer, zero)]
    other: Account<Vault>,
}

#[instruction(3)]
fn both(a: &mut Both) -> u64 {
    0
}

#[instruction(0)]
fn grow(a: &mut Grow) -> u64 {
    a.vault.amount += 1;
    0
}

#[instruction(1)]
fn shrink(a: &mut Shrink) -> u64 {
    0
}

#[instruction(2)]
fn huge(a: &mut Huge) -> u64 {
    0
}

"#;

struct T {
    svm: LiteSVM,
    id: Address,
    payer: Keypair,
    vault: Address,
}

fn setup() -> T {
    let elf = rattle_svm::compile(SRC).unwrap_or_else(|e| panic!("{e}"));
    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_unique();
    svm.add_program(id, &elf).unwrap();
    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), 10_000_000_000).unwrap();
    let vault = Address::new_unique();
    let mut data = rattle_svm::accounts::discriminator("Vault").to_le_bytes().to_vec();
    data.extend(41u64.to_le_bytes());
    let lamports = svm.minimum_balance_for_rent_exemption(16);
    svm.set_account(vault, Account { lamports, data, owner: id, executable: false, rent_epoch: 0 }).unwrap();
    T { svm, id, payer, vault }
}

fn send(t: &mut T, tag: u8) -> Result<(), String> {
    t.svm.expire_blockhash();
    let metas = vec![AccountMeta::new(t.payer.pubkey(), true), AccountMeta::new(t.vault, false), AccountMeta::new_readonly(Address::default(), false)];
    let ix = Instruction { program_id: t.id, accounts: metas, data: vec![tag] };
    let tx = Transaction::new(&[&t.payer], Message::new(&[ix], Some(&t.payer.pubkey())), t.svm.latest_blockhash());
    t.svm.send_transaction(tx).map(|_| ()).map_err(|e| format!("{:?} {:#?}", e.err, e.meta.logs))
}

fn lamports(t: &T, a: &Address) -> u64 {
    t.svm.get_account(a).unwrap().lamports
}

#[test]
fn realloc_grows_and_shrinks_paying_and_refunding_rent() {
    let mut t = setup();
    let payer = t.payer.pubkey();
    let (p0, rent16, rent300) = (lamports(&t, &payer), t.svm.minimum_balance_for_rent_exemption(16), t.svm.minimum_balance_for_rent_exemption(300));
    send(&mut t, 0).unwrap();
    let v = t.svm.get_account(&t.vault).unwrap();
    assert_eq!(v.data.len(), 300);
    assert_eq!(u64::from_le_bytes(v.data[8..16].try_into().unwrap()), 42);
    assert!(v.data[16..].iter().all(|b| *b == 0));
    assert_eq!(v.lamports, rent300);
    assert_eq!(lamports(&t, &payer), p0 - (rent300 - rent16) - 5000);
    // Back down: the rent a smaller account doesn't need goes back.
    send(&mut t, 1).unwrap();
    let v = t.svm.get_account(&t.vault).unwrap();
    assert_eq!((v.data.len(), v.lamports), (16, rent16));
    assert_eq!(u64::from_le_bytes(v.data[8..16].try_into().unwrap()), 42);
    assert_eq!(lamports(&t, &payer), p0 - 10_000);
}

#[test]
fn realloc_refuses_what_it_should() {
    let mut t = setup();
    // More than 10,240 bytes of growth; less than the type doesn't compile.
    let e = send(&mut t, 2).unwrap_err();
    assert!(e.contains("Custom(2019)"), "{e}");
    let e = rattle_svm::compile(&SRC.replace("space = 16,", "space = 8,")).err().expect("smaller than the type").to_string();
    assert!(e.contains("`vault`: `space` is 8, not at least 16"), "{e}");
    // Another program's account, or an account of another type.
    let theirs = Address::new_unique();
    let data = t.svm.get_account(&t.vault).unwrap().data;
    t.svm.set_account(theirs, Account { lamports: 1_000_000, data, owner: Address::new_unique(), executable: false, rent_epoch: 0 }).unwrap();
    t.vault = theirs;
    let e = send(&mut t, 0).unwrap_err();
    assert!(e.contains("Custom(2004)"), "{e}");
    let other = Address::new_unique();
    let id = t.id;
    t.svm.set_account(other, Account { lamports: 1_000_000, data: vec![1; 16], owner: id, executable: false, rent_epoch: 0 }).unwrap();
    t.vault = other;
    let e = send(&mut t, 0).unwrap_err();
    assert!(e.contains("Custom(2007)"), "{e}");
    // Checked when compiled.
    let e = rattle_svm::compile(&SRC.replace("#[realloc(space = 16, payer = payer)]", "#[realloc(space = 16)]")).err().expect("no payer").to_string();
    assert!(e.contains("needs `space = bytes` and `payer = account`"), "{e}");
    let e = rattle_svm::compile(&SRC.replacen("    #[signer]\n    #[writable]\n    payer: Account,\n    #[writable]\n    #[realloc(space = 300", "    #[signer]\n    payer: Account,\n    #[writable]\n    #[realloc(space = 300", 1))
        .err()
        .expect("read-only payer")
        .to_string();
    assert!(e.contains("its payer another `#[signer]` `#[writable]` account"), "{e}");
    let json = rattle_svm::idl_files("p.rt", SRC, &mut |_| None, "p").unwrap();
    assert!(json.contains(r#""realloc": { "payer": "payer", "space": 300, "zero": true }"#), "{json}");
}

/// Audit: shrinking gives back only the rent the account no longer needs
/// (not deposits above it), and after the instruction, so that a call of
/// the system program in the same instruction still balances.
#[test]
fn shrinking_refunds_the_rent_difference_after_the_instruction() {
    let mut t = setup();
    let payer = t.payer.pubkey();
    let (rent16, rent300) = (t.svm.minimum_balance_for_rent_exemption(16), t.svm.minimum_balance_for_rent_exemption(300));
    // A 300-byte vault holding 5 SOL of deposits besides its rent.
    let mut data = t.svm.get_account(&t.vault).unwrap().data;
    data.resize(300, 0);
    let id = t.id;
    t.svm.set_account(t.vault, Account { lamports: rent300 + 5_000_000_000, data, owner: id, executable: false, rent_epoch: 0 }).unwrap();
    // And another, 16 bytes, to grow in the same instruction.
    let other = Address::new_unique();
    let mut d = rattle_svm::accounts::discriminator("Vault").to_le_bytes().to_vec();
    d.extend(0u64.to_le_bytes());
    t.svm.set_account(other, Account { lamports: rent16, data: d, owner: id, executable: false, rent_epoch: 0 }).unwrap();
    let p0 = lamports(&t, &payer);
    t.svm.expire_blockhash();
    let metas = vec![AccountMeta::new(payer, true), AccountMeta::new(t.vault, false), AccountMeta::new_readonly(Address::default(), false), AccountMeta::new(other, false)];
    let ix = Instruction { program_id: t.id, accounts: metas, data: vec![3] };
    let tx = Transaction::new(&[&t.payer], Message::new(&[ix], Some(&payer)), t.svm.latest_blockhash());
    t.svm.send_transaction(tx).unwrap_or_else(|e| panic!("{:?} {:#?}", e.err, e.meta.logs));
    let v = t.svm.get_account(&t.vault).unwrap();
    assert_eq!((v.data.len(), v.lamports), (16, rent16 + 5_000_000_000));
    assert_eq!(lamports(&t, &other), rent300);
    // Paid the other's growth, got the vault's rent difference back.
    assert_eq!(lamports(&t, &payer), p0 - (rent300 - rent16) + (rent300 - rent16) - 5000);
}
