//! Accounts the generated loading creates, `#[init(payer = .., space = ..)]`,
//! and the attacks on them.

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
    owner: [u8; 32],
}

#[accounts]
struct Open {
    #[signer]
    #[writable]
    payer: Account,
    #[init(payer = payer)]
    #[writable]
    #[seeds("vault", payer)]
    vault: Account<Vault>,
    #[address("11111111111111111111111111111111")]
    system: Account,
}

#[accounts]
struct Fresh {
    #[signer]
    #[writable]
    payer: Account,
    #[init(payer = payer, space = 200)]
    #[signer]
    #[writable]
    fresh: Account<Vault>,
    #[address("11111111111111111111111111111111")]
    system: Account,
}

#[accounts]
struct Shut {
    #[signer]
    #[writable]
    payer: Account,
    #[writable]
    #[seeds("vault", payer)]
    #[close(to = payer)]
    vault: Account<Vault>,
}

#[accounts]
struct Use {
    #[signer]
    payer: Account,
    #[writable]
    #[seeds("vault", payer)]
    vault: Account<Vault>,
}

#[instruction(2)]
fn shut(a: &mut Shut, fail: bool) -> u64 {
    if fail {
        return 6000;
    }
    0
}

#[instruction(3)]
fn add(a: &mut Use, n: u64) -> u64 {
    a.vault.amount += n;
    0
}

#[instruction(0)]
fn open(a: &mut Open, amount: u64) -> u64 {
    a.vault.amount = amount;
    0
}

#[instruction(1)]
fn fresh(a: &mut Fresh, amount: u64) -> u64 {
    a.fresh.amount = amount;
    0
}
"#;

struct T {
    svm: LiteSVM,
    id: Address,
    payer: Keypair,
}

fn setup() -> T {
    let elf = rattle_svm::compile(SRC).unwrap_or_else(|e| panic!("{e}"));
    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_unique();
    svm.add_program(id, &elf).unwrap();
    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), 10_000_000_000).unwrap();
    T { svm, id, payer }
}

fn system() -> Address {
    Address::default()
}

fn vault_of(t: &T, payer: &Address) -> Address {
    Address::find_program_address(&[b"vault", payer.as_ref()], &t.id).0
}

fn send(t: &mut T, metas: Vec<AccountMeta>, data: Vec<u8>, extra: &[&Keypair]) -> Result<(), String> {
    t.svm.expire_blockhash();
    let ix = Instruction { program_id: t.id, accounts: metas, data };
    let mut signers = vec![&t.payer];
    signers.extend_from_slice(extra);
    let tx = Transaction::new(&signers, Message::new(&[ix], Some(&t.payer.pubkey())), t.svm.latest_blockhash());
    t.svm.send_transaction(tx).map(|_| ()).map_err(|e| format!("{:?} {:#?}", e.err, e.meta.logs))
}

fn open(t: &mut T, vault: Address, amount: u64) -> Result<(), String> {
    let mut data = vec![0u8];
    data.extend(amount.to_le_bytes());
    let metas = vec![AccountMeta::new(t.payer.pubkey(), true), AccountMeta::new(vault, false), AccountMeta::new_readonly(system(), false)];
    send(t, metas, data, &[])
}

fn check_created(t: &T, at: &Address, len: usize, amount: u64) {
    let acc = t.svm.get_account(at).expect("created");
    assert_eq!(acc.owner, t.id);
    assert_eq!(acc.data.len(), len);
    assert!(acc.lamports >= t.svm.minimum_balance_for_rent_exemption(len));
    assert_eq!(u64::from_le_bytes(acc.data[..8].try_into().unwrap()), rattle_svm::accounts::discriminator("Vault"));
    assert_eq!(u64::from_le_bytes(acc.data[8..16].try_into().unwrap()), amount);
    assert!(acc.data[16..].iter().all(|b| *b == 0));
}

#[test]
fn init_creates_a_pda_in_one_instruction() {
    let mut t = setup();
    let vault = vault_of(&t, &t.payer.pubkey());
    open(&mut t, vault, 77).unwrap();
    check_created(&t, &vault, 48, 77);
    assert_eq!(t.svm.get_account(&vault).unwrap().lamports, t.svm.minimum_balance_for_rent_exemption(48));
    // Once created, never again: not even to reset it.
    let e = open(&mut t, vault, 1).unwrap_err();
    assert!(e.contains("Custom(2015)") && e.contains("already in use"), "{e}");
    check_created(&t, &vault, 48, 77);
}

#[test]
fn init_takes_over_a_prefunded_address() {
    // Someone sent lamports to the address first, which would make a plain
    // CreateAccount fail: the program tops it up, allocates and assigns.
    for lamports in [1_000u64, 5_000_000_000] {
        let mut t = setup();
        let vault = vault_of(&t, &t.payer.pubkey());
        t.svm.set_account(vault, Account { lamports, data: vec![], owner: system(), executable: false, rent_epoch: 0 }).unwrap();
        open(&mut t, vault, 9).unwrap();
        check_created(&t, &vault, 48, 9);
        let want = lamports.max(t.svm.minimum_balance_for_rent_exemption(48));
        assert_eq!(t.svm.get_account(&vault).unwrap().lamports, want);
    }
}

#[test]
fn init_refuses_what_it_should() {
    let mut t = setup();
    let vault = vault_of(&t, &t.payer.pubkey());
    // Another payer's vault, or any other address: not the seeds'.
    let other = vault_of(&t, &Address::new_unique());
    let e = open(&mut t, other, 1).unwrap_err();
    assert!(e.contains("Custom(2008)"), "{e}");
    let e = open(&mut t, Address::new_unique(), 1).unwrap_err();
    assert!(e.contains("Custom(2008)"), "{e}");
    // An address holding data already, or owned by a program: in use.
    t.svm.set_account(vault, Account { lamports: 1_000_000, data: vec![0; 48], owner: system(), executable: false, rent_epoch: 0 }).unwrap();
    let e = open(&mut t, vault, 1).unwrap_err();
    assert!(e.contains("Custom(2015)"), "{e}");
    t.svm.set_account(vault, Account { lamports: 1_000_000, data: vec![], owner: Address::new_unique(), executable: false, rent_epoch: 0 }).unwrap();
    let e = open(&mut t, vault, 1).unwrap_err();
    assert!(e.contains("Custom(2015)"), "{e}");
    // A fake system program.
    let mut t = setup();
    let vault = vault_of(&t, &t.payer.pubkey());
    let metas = vec![AccountMeta::new(t.payer.pubkey(), true), AccountMeta::new(vault, false), AccountMeta::new_readonly(Address::new_unique(), false)];
    let e = send(&mut t, metas, [vec![0u8], 5u64.to_le_bytes().to_vec()].concat(), &[]).unwrap_err();
    assert!(e.contains("Custom(2006)"), "{e}");
    // A payer that doesn't sign.
    let other = Keypair::new();
    t.svm.airdrop(&other.pubkey(), 1_000_000_000).unwrap();
    let theirs = vault_of(&t, &other.pubkey());
    let metas = vec![AccountMeta::new(other.pubkey(), false), AccountMeta::new(theirs, false), AccountMeta::new_readonly(system(), false)];
    let e = send(&mut t, metas, [vec![0u8], 5u64.to_le_bytes().to_vec()].concat(), &[]).unwrap_err();
    assert!(e.contains("Custom(2002)"), "{e}");
    assert!(t.svm.get_account(&theirs).is_none_or(|a| a.data.is_empty()));
}

#[test]
fn init_creates_a_keypair_account_with_its_space() {
    let mut t = setup();
    let fresh = Keypair::new();
    let metas = vec![AccountMeta::new(t.payer.pubkey(), true), AccountMeta::new(fresh.pubkey(), true), AccountMeta::new_readonly(system(), false)];
    send(&mut t, metas.clone(), [vec![1u8], 5u64.to_le_bytes().to_vec()].concat(), &[&fresh]).unwrap();
    check_created(&t, &fresh.pubkey(), 200, 5);
    let e = send(&mut t, metas, [vec![1u8], 6u64.to_le_bytes().to_vec()].concat(), &[&fresh]).unwrap_err();
    assert!(e.contains("Custom(2015)"), "{e}");
}

#[test]
fn init_with_a_payer_is_checked_when_compiled() {
    let base = |payer: &str, extra: &str| {
        format!(
            "use sol::*;\n#[repr(C)]\nstruct V {{ x: u64 }}\n#[accounts]\nstruct S {{\n    {payer}\n    p: Account,\n    #[init(payer = p)]\n    #[writable]\n    #[seeds(\"v\")]\n    v: Account<V>,\n    {extra}\n}}\n#[instruction(0)]\nfn f(a: &S) -> u64 {{ 0 }}\n"
        )
    };
    let system = "#[address(\"11111111111111111111111111111111\")]\n    system: Account,";
    let e = rattle_svm::compile(&base("#[signer]", system)).err().expect("payer read-only").to_string();
    assert!(e.contains("its payer `p` must be another account, `#[signer]` and `#[writable]`"), "{e}");
    let e = rattle_svm::compile(&base("#[signer]\n    #[writable]", "")).err().expect("no system program").to_string();
    assert!(e.contains("which `S` must list"), "{e}");
    rattle_svm::compile(&base("#[signer]\n    #[writable]", system)).unwrap_or_else(|e| panic!("{e}"));
    let e = rattle_svm::compile(&base("#[signer]\n    #[writable]", system).replace("#[init(payer = p)]", "#[init(space = 8)]")).err().expect("no payer").to_string();
    assert!(e.contains("it needs `payer = account`"), "{e}");
}

#[test]
fn the_idl_says_who_pays_and_how_much() {
    let json = rattle_svm::idl_files("p.rt", SRC, &mut |_| None, "p").unwrap();
    assert!(json.contains(r#""name": "vault", "signer": false, "writable": true, "owner": "program", "data": "Vault", "init": true, "payer": "payer""#), "{json}");
    assert!(json.contains(r#""init": true, "payer": "payer", "space": 200"#), "{json}");
    assert!(json.contains(r#""code": 2015, "name": "AccountInUse""#), "{json}");
}

fn shut_ix(t: &T, vault: Address, fail: bool) -> Instruction {
    Instruction { program_id: t.id, accounts: vec![AccountMeta::new(t.payer.pubkey(), true), AccountMeta::new(vault, false)], data: vec![2, fail as u8] }
}

fn add_ix(t: &T, vault: Address, n: u64) -> Instruction {
    Instruction { program_id: t.id, accounts: vec![AccountMeta::new_readonly(t.payer.pubkey(), true), AccountMeta::new(vault, false)], data: [vec![3u8], n.to_le_bytes().to_vec()].concat() }
}

fn send_all(t: &mut T, ixs: &[Instruction]) -> Result<(), String> {
    t.svm.expire_blockhash();
    let tx = Transaction::new(&[&t.payer], Message::new(ixs, Some(&t.payer.pubkey())), t.svm.latest_blockhash());
    t.svm.send_transaction(tx).map(|_| ()).map_err(|e| format!("{:?} {:#?}", e.err, e.meta.logs))
}

#[test]
fn close_moves_the_lamports_and_wipes_the_account() {
    let mut t = setup();
    let vault = vault_of(&t, &t.payer.pubkey());
    open(&mut t, vault, 77).unwrap();
    let rent = t.svm.get_account(&vault).unwrap().lamports;
    let before = t.svm.get_account(&t.payer.pubkey()).unwrap().lamports;
    // An instruction that fails closes nothing.
    let ix = shut_ix(&t, vault, true);
    assert!(send_all(&mut t, &[ix]).unwrap_err().contains("Custom(6000)"));
    check_created(&t, &vault, 48, 77);
    let ix = shut_ix(&t, vault, false);
    send_all(&mut t, &[ix]).unwrap();
    assert!(t.svm.get_account(&vault).is_none_or(|a| a.lamports == 0 && a.data.is_empty() && a.owner == system()));
    let after = t.svm.get_account(&t.payer.pubkey()).unwrap().lamports;
    assert_eq!(after, before + rent - 5000 * 2);
    // Closed, it isn't a `Vault`, and `#[init(payer)]` can make a new one.
    let ix = add_ix(&t, vault, 1);
    assert!(send_all(&mut t, &[ix]).is_err());
    open(&mut t, vault, 3).unwrap();
    check_created(&t, &vault, 48, 3);
}

#[test]
fn a_closed_account_stays_closed_within_the_transaction() {
    let mut t = setup();
    let vault = vault_of(&t, &t.payer.pubkey());
    open(&mut t, vault, 77).unwrap();
    // Closed, then used: its owner is the system program now.
    let (shut, add) = (shut_ix(&t, vault, false), add_ix(&t, vault, 1));
    let e = send_all(&mut t, &[shut.clone(), add.clone()]).unwrap_err();
    assert!(e.contains("Custom(2004)"), "{e}");
    // Closed, given lamports again (revived), then used: still refused,
    // its data gone and its owner the system program.
    let refund = Instruction {
        program_id: system(),
        accounts: vec![AccountMeta::new(t.payer.pubkey(), true), AccountMeta::new(vault, false)],
        data: [2u32.to_le_bytes().to_vec(), 10_000_000u64.to_le_bytes().to_vec()].concat(),
    };
    let e = send_all(&mut t, &[shut, refund, add]).unwrap_err();
    assert!(e.contains("Custom(2004)"), "{e}");
    check_created(&t, &vault, 48, 77);
}

#[test]
fn close_is_checked_when_compiled() {
    let src = |close: &str, dest: &str| {
        format!(
            "use sol::*;\n#[repr(C)]\nstruct V {{ x: u64 }}\n#[accounts]\nstruct S {{\n    #[signer]\n    {dest}\n    p: Account,\n    #[writable]\n    {close}\n    v: Account<V>,\n}}\n#[instruction(0)]\nfn f(a: &S) -> u64 {{ 0 }}\n"
        )
    };
    rattle_svm::compile(&src("#[close(to = p)]", "#[writable]")).unwrap_or_else(|e| panic!("{e}"));
    for (close, dest, want) in [
        ("#[close(to = v)]", "#[writable]", "isn't `#[init]`, its lamports going to another"),
        ("#[close(to = p)]", "", "isn't `#[init]`, its lamports going to another"),
        ("#[close(to = q)]", "#[writable]", "names `q`, which isn't one of its accounts"),
        ("#[close(p)]", "#[writable]", "`#[close(..)]` takes `to = account`"),
    ] {
        let e = rattle_svm::compile(&src(close, dest)).err().unwrap_or_else(|| panic!("{close} compiled")).to_string();
        assert!(e.contains(want), "{close}: {e}");
    }
    let json = rattle_svm::idl_files("p.rt", SRC, &mut |_| None, "p").unwrap();
    assert!(json.contains(r#""close": "payer""#), "{json}");
}

/// Audit: an `#[init(payer)]` account's `#[address]` is checked too, so a
/// keypair account of the signer's choosing can't pose as the one the IDL
/// names; and `#[owner]` beside it doesn't compile (the program owns it).
#[test]
fn init_with_a_payer_keeps_its_address_check() {
    let src = SRC.replace(
        "#[init(payer = payer, space = 200)]\n    #[signer]\n    #[writable]\n    fresh: Account<Vault>,",
        "#[init(payer = payer, space = 200)]\n    #[signer]\n    #[writable]\n    #[address(\"So11111111111111111111111111111111111111112\")]\n    fresh: Account<Vault>,",
    );
    assert_ne!(src, SRC);
    let elf = rattle_svm::compile(&src).unwrap_or_else(|e| panic!("{e}"));
    let mut t = setup();
    t.svm.add_program(t.id, &elf).unwrap();
    let rogue = Keypair::new();
    let metas = vec![AccountMeta::new(t.payer.pubkey(), true), AccountMeta::new(rogue.pubkey(), true), AccountMeta::new_readonly(system(), false)];
    let e = send(&mut t, metas, [vec![1u8], 5u64.to_le_bytes().to_vec()].concat(), &[&rogue]).unwrap_err();
    assert!(e.contains("Custom(2006)"), "{e}");
    assert!(t.svm.get_account(&rogue.pubkey()).is_none_or(|a| a.data.is_empty()));
    let e = rattle_svm::compile(&SRC.replace("#[init(payer = payer)]\n    #[writable]", "#[init(payer = payer)]\n    #[owner(program)]\n    #[writable]")).err().expect("owner with a payer").to_string();
    assert!(e.contains("`#[owner(..)]` can't go with `#[init(payer = ..)]`"), "{e}");
}

/// Audit: a closed account can't be another's close target, which would
/// leave lamports in an account already closed.
#[test]
fn a_close_target_is_not_closed_itself() {
    let src = "use sol::*;\n#[repr(C)]\nstruct V { x: u64 }\n#[accounts]\nstruct S {\n    #[signer]\n    #[writable]\n    p: Account,\n    #[writable]\n    #[close(to = b)]\n    a: Account<V>,\n    #[writable]\n    #[close(to = p)]\n    b: Account<V>,\n}\n#[instruction(0)]\nfn f(a: &S) -> u64 { 0 }\n";
    let e = rattle_svm::compile(src).err().expect("a chained close").to_string();
    assert!(e.contains("`a`: its lamports go to `b`, which is closed too"), "{e}");
}

/// Audit: `space` is a number, a constant or `T::SIZE` arithmetic, known
/// when compiled: in range, and given in the IDL.
#[test]
fn space_is_known_when_compiled() {
    let base = |space: &str| SRC.replace("#[init(payer = payer, space = 200)]", &format!("#[init(payer = payer, space = {space})]"));
    for (space, want) in [
        ("sol::load_u64(ix + 9)", "`space` is a number, a constant or `T::SIZE` arithmetic"),
        ("program_id", "`space` is a number, a constant or `T::SIZE` arithmetic"),
        ("8", "`fresh`: `space` is 8, not from 48 to 10240"),
        ("20000", "`fresh`: `space` is 20000, not from 48 to 10240"),
    ] {
        let e = rattle_svm::compile(&base(space)).err().unwrap_or_else(|| panic!("{space} compiled")).to_string();
        assert!(e.contains(want), "{space}: {e}");
    }
    let src = format!("const EXTRA: u64 = 10;\n{}", base("8 + Vault::SIZE * 2 + EXTRA"));
    let json = rattle_svm::idl_files("p.rt", &src, &mut |_| None, "p").unwrap_or_else(|e| panic!("{e}"));
    assert!(json.contains(r#""payer": "payer", "space": 98"#), "{json}");
    assert!(json.contains(r#""init": true, "payer": "payer", "space": 48"#), "{json}");
    let big = SRC.replace("struct Vault {\n    amount: u64,", "struct Vault {\n    pad: [u8; 10240],\n    amount: u64,");
    let e = rattle_svm::compile(&big).err().expect("a type too big to create").to_string();
    assert!(e.contains("`space` is 10288, not from 10288 to 10240"), "{e}");
}
