//! lib/system.rt and lib/token.rt in Solana's VM, against the real system,
//! SPL Token, Token-2022 and associated token account programs: each helper
//! does what the program does, a fake program account is refused before
//! any call, and a program address signs with its canonical bump only.

use litesvm::LiteSVM;
use solana_account::Account;
use solana_address::Address;
use solana_instruction::{AccountMeta, Instruction};
use solana_keypair::Keypair;
use solana_message::Message;
use solana_signer::Signer;
use solana_transaction::Transaction;
use std::str::FromStr;

const TOKEN: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
const TOKEN_2022: &str = "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb";
const ATA: &str = "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL";

fn key(s: &str) -> Address {
    Address::from_str(s).unwrap()
}

fn system() -> Address {
    Address::default()
}

struct T {
    svm: LiteSVM,
    id: Address,
    payer: Keypair,
}

fn setup() -> T {
    let path = format!("{}/tests/programs/typed_cpi.rt", env!("CARGO_MANIFEST_DIR"));
    let elf = rattlec::compile_file(&path).unwrap_or_else(|e| panic!("{path}:{e}"));
    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_unique();
    svm.add_program(id, &elf).unwrap();
    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), 10_000_000_000).unwrap();
    T { svm, id, payer }
}

/// Sends instruction `tag` with a `u64` argument (or none), the payer
/// signing; the error and logs when it fails.
fn send(t: &mut T, tag: u8, arg: Option<Vec<u8>>, accounts: Vec<AccountMeta>) -> Result<Vec<String>, (String, Vec<String>)> {
    let data = [vec![tag], arg.unwrap_or_default()].concat();
    let ix = Instruction { program_id: t.id, accounts, data };
    t.svm.expire_blockhash();
    let tx = Transaction::new(&[&t.payer], Message::new(&[ix], Some(&t.payer.pubkey())), t.svm.latest_blockhash());
    t.svm.send_transaction(tx).map(|m| m.logs).map_err(|e| (format!("{:?}", e.err), e.meta.logs))
}

fn u64a(v: u64) -> Option<Vec<u8>> {
    Some(v.to_le_bytes().to_vec())
}

fn lamports(t: &T, k: &Address) -> u64 {
    t.svm.get_account(k).map_or(0, |a| a.lamports)
}

fn refused_as_wrong_program(r: Result<Vec<String>, (String, Vec<String>)>, why: &str) {
    let (e, logs) = r.expect_err("a fake program");
    assert!(e.contains("Custom(3000)"), "{e} {logs:#?}");
    assert!(logs.iter().any(|l| l.contains(why)), "{logs:#?}");
    // Refused before any call: no program was invoked from this one.
    assert!(!logs.iter().any(|l| l.contains("invoke [2]")), "{logs:#?}");
}

#[test]
fn system_transfer_and_a_fake_system_program() {
    let mut t = setup();
    let to = Address::new_unique();
    let metas = |payer: Address, sys: Address| vec![AccountMeta::new(payer, true), AccountMeta::new(to, false), AccountMeta::new_readonly(sys, false)];
    let p = t.payer.pubkey();
    send(&mut t, 0, u64a(1_000_000), metas(p, system())).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
    assert_eq!(lamports(&t, &to), 1_000_000);
    // Another program in the system program's place: refused, logged.
    let fake = t.id;
    refused_as_wrong_program(send(&mut t, 0, u64a(5), metas(p, fake)), "isn't it");
    let other = Address::new_unique();
    t.svm.set_account(other, Account { lamports: 1, data: vec![], owner: system(), executable: false, rent_epoch: 0 }).unwrap();
    refused_as_wrong_program(send(&mut t, 0, u64a(5), metas(p, other)), "isn't it");
    assert_eq!(lamports(&t, &to), 1_000_000);
}

#[test]
fn a_program_address_signs_with_its_canonical_bump() {
    let mut t = setup();
    let p = t.payer.pubkey();
    let (vault, bump) = Address::find_program_address(&[b"vault", p.as_ref()], &t.id);
    let to = Address::new_unique();
    let metas = |v: Address| vec![AccountMeta::new(p, true), AccountMeta::new(v, false), AccountMeta::new(to, false), AccountMeta::new_readonly(system(), false)];
    // create_account at the address, signed by the seeds and the bump.
    send(&mut t, 1, u64a(5_000_000), metas(vault)).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
    let v = t.svm.get_account(&vault).unwrap();
    assert_eq!((v.lamports, v.owner, v.data.len()), (5_000_000, system(), 0));
    // transfer out of it, signed the same way.
    send(&mut t, 2, u64a(1_000_000), metas(vault)).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
    assert_eq!(lamports(&t, &to), 1_000_000);
    assert_eq!(lamports(&t, &vault), 4_000_000);
    // An address from the same seeds with another bump is refused by
    // `signer_for` before any call.
    let other = (0..bump).rev().find_map(|b| Address::create_program_address(&[b"vault", p.as_ref(), &[b]], &t.id).ok()).expect("another bump");
    let (e, logs) = send(&mut t, 2, u64a(1), metas(other)).unwrap_err();
    assert!(e.contains("Custom(7)"), "{e} {logs:#?}");
    // And an address from other seeds.
    let (e, _) = send(&mut t, 2, u64a(1), metas(Address::new_unique())).unwrap_err();
    assert!(e.contains("Custom(7)"), "{e}");
}

#[test]
fn transfer_allocate_assign_makes_a_prefunded_address_the_programs() {
    let mut t = setup();
    let p = t.payer.pubkey();
    let (vault, _) = Address::find_program_address(&[b"vault", p.as_ref()], &t.id);
    // Someone sent it lamports first, which create_account would refuse.
    t.svm.set_account(vault, Account { lamports: 1_000, data: vec![], owner: system(), executable: false, rent_epoch: 0 }).unwrap();
    let to = Address::new_unique();
    let metas = vec![AccountMeta::new(p, true), AccountMeta::new(vault, false), AccountMeta::new(to, false), AccountMeta::new_readonly(system(), false)];
    send(&mut t, 3, u64a(2_000_000), metas).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
    let v = t.svm.get_account(&vault).unwrap();
    assert_eq!((v.lamports, v.owner, v.data.len()), (2_001_000, t.id, 16));
}

#[test]
fn create_or_adopt_takes_fresh_and_prefunded_addresses() {
    for prefund in [0u64, 1, 1_000, 3_000_000] {
        let mut t = setup();
        let p = t.payer.pubkey();
        let (vault, _) = Address::find_program_address(&[b"vault", p.as_ref()], &t.id);
        if prefund > 0 {
            // Someone sent it lamports first, which create_account refuses.
            t.svm.set_account(vault, Account { lamports: prefund, data: vec![], owner: system(), executable: false, rent_epoch: 0 }).unwrap();
        }
        let metas = vec![AccountMeta::new(p, true), AccountMeta::new(vault, false), AccountMeta::new(Address::new_unique(), false), AccountMeta::new_readonly(system(), false)];
        send(&mut t, 11, u64a(2_000_000), metas).unwrap_or_else(|(e, l)| panic!("{prefund}: {e} {l:#?}"));
        let v = t.svm.get_account(&vault).unwrap();
        assert_eq!((v.lamports, v.owner, v.data.len()), (prefund.max(2_000_000), t.id, 16), "{prefund}");
    }
    // An address that already has data, or is someone else's, isn't taken.
    let mut t = setup();
    let p = t.payer.pubkey();
    let (vault, _) = Address::find_program_address(&[b"vault", p.as_ref()], &t.id);
    t.svm.set_account(vault, Account { lamports: 5_000_000, data: vec![0; 16], owner: t.id, executable: false, rent_epoch: 0 }).unwrap();
    let metas = vec![AccountMeta::new(p, true), AccountMeta::new(vault, false), AccountMeta::new(Address::new_unique(), false), AccountMeta::new_readonly(system(), false)];
    assert!(send(&mut t, 11, u64a(2_000_000), metas).is_err());
}

#[test]
fn require_classic_takes_spl_token_only() {
    let mut t = setup();
    let (auth, _) = Address::find_program_address(&[b"auth"], &t.id);
    let metas = |token: Address| {
        vec![AccountMeta::new(Address::new_unique(), false), AccountMeta::new(Address::new_unique(), false), AccountMeta::new(Address::new_unique(), false), AccountMeta::new_readonly(auth, false), AccountMeta::new_readonly(token, false)]
    };
    send(&mut t, 12, None, metas(key(TOKEN))).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
    for other in [key(TOKEN_2022), system(), Address::new_unique()] {
        let (e, logs) = send(&mut t, 12, None, metas(other)).unwrap_err();
        assert!(e.contains("Custom(3000)"), "{e}");
        assert!(logs.iter().any(|l| l.contains("only SPL Token is taken here")), "{logs:#?}");
    }
}

/// A mint's 82 bytes: authority, supply, decimals 6, initialized.
fn mint_data(authority: &Address, supply: u64) -> Vec<u8> {
    let mut d = vec![0u8; 82];
    d[0] = 1;
    d[4..36].copy_from_slice(authority.as_ref());
    d[36..44].copy_from_slice(&supply.to_le_bytes());
    d[44] = 6;
    d[45] = 1;
    d
}

/// A token account's 165 bytes: mint, owner, amount, initialized.
fn token_data(mint: &Address, owner: &Address, amount: u64) -> Vec<u8> {
    let mut d = vec![0u8; 165];
    d[0..32].copy_from_slice(mint.as_ref());
    d[32..64].copy_from_slice(owner.as_ref());
    d[64..72].copy_from_slice(&amount.to_le_bytes());
    d[108] = 1;
    d
}

fn amount(t: &T, k: &Address) -> u64 {
    u64::from_le_bytes(t.svm.get_account(k).unwrap().data[64..72].try_into().unwrap())
}

fn token_flow(program: &str) {
    let mut t = setup();
    let prog = key(program);
    let (auth, _) = Address::find_program_address(&[b"auth"], &t.id);
    let (mint, from, to) = (Address::new_unique(), Address::new_unique(), Address::new_unique());
    let rich = |data: Vec<u8>| Account { lamports: 1_000_000_000, data, owner: prog, executable: false, rent_epoch: 0 };
    t.svm.set_account(mint, rich(mint_data(&auth, 0))).unwrap();
    t.svm.set_account(from, rich(token_data(&mint, &auth, 0))).unwrap();
    t.svm.set_account(to, rich(token_data(&mint, &Address::new_unique(), 0))).unwrap();
    let metas = |token: Address| {
        vec![AccountMeta::new(mint, false), AccountMeta::new(from, false), AccountMeta::new(to, false), AccountMeta::new_readonly(auth, false), AccountMeta::new_readonly(token, false)]
    };
    let ok = |r: Result<Vec<String>, (String, Vec<String>)>| r.unwrap_or_else(|(e, l)| panic!("{program}: {e} {l:#?}"));
    ok(send(&mut t, 4, u64a(1_000), metas(prog)));
    assert_eq!(amount(&t, &from), 1_000);
    ok(send(&mut t, 5, u64a(300), metas(prog)));
    assert_eq!((amount(&t, &from), amount(&t, &to)), (700, 300));
    // A transfer_checked with the wrong decimals for the mint fails in
    // the token program, failing the transaction.
    let mut m = t.svm.get_account(&mint).unwrap();
    m.data[44] = 9;
    t.svm.set_account(mint, m.clone()).unwrap();
    assert!(send(&mut t, 5, u64a(1), metas(prog)).is_err());
    m.data[44] = 6;
    t.svm.set_account(mint, m).unwrap();
    ok(send(&mut t, 6, u64a(50), metas(prog)));
    let d = t.svm.get_account(&from).unwrap().data;
    assert_eq!((d[72], &d[76..108], u64::from_le_bytes(d[121..129].try_into().unwrap())), (1, to.as_ref(), 50));
    ok(send(&mut t, 7, u64a(700), metas(prog)));
    assert_eq!(amount(&t, &from), 0);
    let supply = u64::from_le_bytes(t.svm.get_account(&mint).unwrap().data[36..44].try_into().unwrap());
    assert_eq!(supply, 300);
    let before = lamports(&t, &to);
    ok(send(&mut t, 8, None, metas(prog)));
    assert_eq!(lamports(&t, &from), 0);
    assert_eq!(lamports(&t, &to), before + 1_000_000_000);
    // The mint's authority to `to`'s key, then none.
    t.svm.set_account(from, rich(token_data(&mint, &auth, 0))).unwrap();
    ok(send(&mut t, 9, Some(vec![0]), metas(prog)));
    assert_eq!(&t.svm.get_account(&mint).unwrap().data[4..36], to.as_ref());
    // The program's address is no longer the authority: mint_to fails.
    assert!(send(&mut t, 4, u64a(1), metas(prog)).is_err());
    // A fake token program is refused before any call.
    let fake = Address::new_unique();
    t.svm.set_account(fake, Account { lamports: 1, data: vec![], owner: system(), executable: false, rent_epoch: 0 }).unwrap();
    for tag in [4u8, 5, 6, 7] {
        refused_as_wrong_program(send(&mut t, tag, u64a(1), metas(fake)), "neither SPL Token nor Token-2022");
    }
    let me = t.id;
    refused_as_wrong_program(send(&mut t, 8, None, metas(me)), "neither SPL Token nor Token-2022");
    refused_as_wrong_program(send(&mut t, 9, Some(vec![1]), metas(system())), "neither SPL Token nor Token-2022");
}

#[test]
fn spl_token_through_the_helpers() {
    token_flow(TOKEN);
}

#[test]
fn token_2022_through_the_helpers() {
    token_flow(TOKEN_2022);
}

#[test]
fn an_associated_token_account_made_idempotently() {
    let mut t = setup();
    let mint = Address::new_unique();
    let wallet = Address::new_unique();
    t.svm.set_account(mint, Account { lamports: 1_000_000_000, data: mint_data(&wallet, 0), owner: key(TOKEN), executable: false, rent_epoch: 0 }).unwrap();
    let ata = Address::find_program_address(&[wallet.as_ref(), key(TOKEN).as_ref(), mint.as_ref()], &key(ATA)).0;
    let p = t.payer.pubkey();
    let metas = |ata_prog: Address, sys: Address| {
        vec![
            AccountMeta::new(p, true),
            AccountMeta::new(ata, false),
            AccountMeta::new_readonly(wallet, false),
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new_readonly(sys, false),
            AccountMeta::new_readonly(key(TOKEN), false),
            AccountMeta::new_readonly(ata_prog, false),
        ]
    };
    send(&mut t, 10, None, metas(key(ATA), system())).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
    let a = t.svm.get_account(&ata).unwrap();
    assert_eq!((a.owner, &a.data[0..32], &a.data[32..64]), (key(TOKEN), mint.as_ref(), wallet.as_ref()));
    // Again: it already is the account, so nothing changes and it succeeds.
    send(&mut t, 10, None, metas(key(ATA), system())).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
    let me = t.id;
    refused_as_wrong_program(send(&mut t, 10, None, metas(me, system())), "isn't it");
    refused_as_wrong_program(send(&mut t, 10, None, metas(key(ATA), me)), "isn't it");
}

/// A padded struct argument, copied into the dispatcher's frame (audit
/// L1), reads the same after the handler calls another program.
#[test]
fn a_padded_argument_survives_a_call() {
    let mut t = setup();
    let to = Address::new_unique();
    let p = t.payer.pubkey();
    let metas = vec![AccountMeta::new(p, true), AccountMeta::new(to, false), AccountMeta::new_readonly(system(), false)];
    // Borsh: fee u16, amount u64, open bool, tag [u8; 3].
    let arg = [&30u16.to_le_bytes()[..], &2_000_000u64.to_le_bytes(), &[1], &[7, 8, 9]].concat();
    let logs = send(&mut t, 13, Some(arg), metas).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
    assert_eq!(lamports(&t, &to), 2_000_000);
    assert!(logs.iter().any(|l| l == "Program log: 0x1e, 0x1e8480, 0x1, 0x9, 0x0"), "{logs:#?}");
}
