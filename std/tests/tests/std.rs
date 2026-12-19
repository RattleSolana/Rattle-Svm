//! The standard library (std/rattle) in Solana's VM, through one test
//! program, std/tests/programs/std_test.rt, that calls each module.

use litesvm::LiteSVM;
use solana_account::Account;
use solana_address::Address;
use solana_instruction::{AccountMeta, Instruction};
use solana_keypair::Keypair;
use solana_message::Message;
use solana_signer::Signer;
use solana_transaction::Transaction;
use std::str::FromStr;

fn program() -> Vec<u8> {
    let path = format!("{}/programs/std_test.rt", env!("CARGO_MANIFEST_DIR"));
    rattle_svm::compile_file(&path).unwrap_or_else(|e| panic!("{path}:{e}"))
}

fn system() -> Address {
    Address::from_str("11111111111111111111111111111111").unwrap()
}
fn token() -> Address {
    Address::from_str("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA").unwrap()
}
fn ata_program() -> Address {
    Address::from_str("ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL").unwrap()
}

fn words(ws: &[u64]) -> Vec<u8> {
    ws.iter().flat_map(|w| w.to_le_bytes()).collect()
}

struct T {
    svm: LiteSVM,
    id: Address,
    payer: Keypair,
}

impl T {
    fn new() -> T {
        let mut svm = LiteSVM::new().with_mainnet_features();
        let id = Address::new_unique();
        svm.add_program(id, &program()).unwrap();
        let payer = Keypair::new();
        svm.airdrop(&payer.pubkey(), 100_000_000_000).unwrap();
        T { svm, id, payer }
    }

    fn run(&mut self, data: &[u64], accounts: Vec<AccountMeta>, extra: &[&Keypair]) -> Result<Vec<String>, String> {
        self.svm.expire_blockhash();
        let ix = Instruction { program_id: self.id, accounts, data: words(data) };
        let mut signers: Vec<&Keypair> = vec![&self.payer];
        signers.extend_from_slice(extra);
        let tx = Transaction::new(&signers, Message::new(&[ix], Some(&self.payer.pubkey())), self.svm.latest_blockhash());
        self.svm.send_transaction(tx).map(|m| m.logs).map_err(|e| format!("{:?} {:#?}", e.err, e.meta.logs))
    }

    fn pda(&self, seeds: &[&[u8]]) -> (Address, u8) {
        Address::find_program_address(seeds, &self.id)
    }

    fn data(&self, a: &Address) -> Vec<u8> {
        self.svm.get_account(a).map(|a| a.data).unwrap_or_default()
    }

    fn lamports(&self, a: &Address) -> u64 {
        self.svm.get_account(a).map(|a| a.lamports).unwrap_or(0)
    }
}

fn u64_at(d: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(d[at..at + 8].try_into().unwrap())
}

/// The value `log_u64` writes for these five words.
fn logged(ws: [u64; 5]) -> String {
    format!("Program log: {:#x}, {:#x}, {:#x}, {:#x}, {:#x}", ws[0], ws[1], ws[2], ws[3], ws[4])
}

fn has(logs: &[String], line: &str) -> bool {
    logs.iter().any(|l| l == line)
}

#[test]
fn math_rounds_as_documented() {
    let mut t = T::new();
    let p = t.payer.pubkey();
    let cases = [(10u64, 3u64, 4u64), (1_000_000, 30, 7), (u64::MAX, 2, 3), (12, 12, 4), (5, 9999, 10_000), (0, 5, 3)];
    for (a, b, c) in cases {
        let logs = t.run(&[0, a, b, c], vec![AccountMeta::new(p, true)], &[]).unwrap();
        let p128 = a as u128 * b as u128;
        let down = (p128 / c as u128) as u64;
        let up = p128.div_ceil(c as u128) as u64;
        let bps_down = (a as u128 * b as u128 / 10_000) as u64;
        let bps_up = (a as u128 * b as u128).div_ceil(10_000) as u64;
        let sqrt = {
            let mut x = (p128 as f64).sqrt() as u128;
            while x * x > p128 {
                x -= 1;
            }
            while (x + 1) * (x + 1) <= p128 {
                x += 1;
            }
            x as u64
        };
        assert!(has(&logs, &logged([down, up, bps_down, bps_up, sqrt])), "{a} {b} {c}: {logs:#?}");
        assert!(has(&logs, &logged([a.min(b), a.max(b), up, 0, 0])), "{logs:#?}");
    }
}

#[test]
fn math_refuses_results_that_dont_fit() {
    let mut t = T::new();
    let p = t.payer.pubkey();
    let err = t.run(&[0, u64::MAX, u64::MAX, 1], vec![AccountMeta::new(p, true)], &[]).unwrap_err();
    assert!(err.contains("doesn't fit in a u64"), "{err}");
    assert!(t.run(&[0, 1, 1, 0], vec![AccountMeta::new(p, true)], &[]).is_err(), "dividing by zero aborts");
}

#[test]
fn accounts_reads_flags_lengths_and_keys() {
    let mut t = T::new();
    let owned = Address::new_unique();
    t.svm.set_account(owned, Account { lamports: 1_000_000_000, data: vec![0; 40], owner: t.id, executable: false, rent_epoch: 0 }).unwrap();
    let p = t.payer.pubkey();
    let logs = t.run(&[1, 0], vec![AccountMeta::new(p, true), AccountMeta::new(owned, false)], &[]).unwrap();
    assert!(has(&logs, &logged([2, 0, 1, 40, 16])), "{logs:#?}");
    assert!(has(&logs, &format!("Program log: {owned}")), "{logs:#?}");
    assert!(has(&logs, &format!("Program log: {}", t.id)), "{logs:#?}");
    assert!(has(&logs, "Program log: owned by this program"));
    assert!(has(&logs, "Program log: has 8 bytes"));
}

#[test]
fn begin_refuses_duplicate_accounts() {
    let mut t = T::new();
    let p = t.payer.pubkey();
    let other = Address::new_unique();
    let err = t.run(&[1], vec![AccountMeta::new(p, true), AccountMeta::new(other, false), AccountMeta::new(other, false)], &[]).unwrap_err();
    assert!(err.contains("Custom(100)"), "{err}");
}

#[test]
fn system_transfer_needs_the_senders_signature() {
    let mut t = T::new();
    let p = t.payer.pubkey();
    let to = Address::new_unique();
    t.run(&[2, 1_000_000], vec![AccountMeta::new(p, true), AccountMeta::new(to, false), AccountMeta::new_readonly(system(), false)], &[]).unwrap();
    assert_eq!(t.lamports(&to), 1_000_000);
    // From someone who didn't sign: the runtime refuses.
    let victim = Keypair::new();
    t.svm.airdrop(&victim.pubkey(), 1_000_000).unwrap();
    assert!(t.run(&[2, 5_000], vec![AccountMeta::new(victim.pubkey(), false), AccountMeta::new(to, false), AccountMeta::new_readonly(system(), false)], &[]).is_err());
    assert_eq!(t.lamports(&victim.pubkey()), 1_000_000);
}

#[test]
fn calls_refuse_a_fake_program_account() {
    let mut t = T::new();
    let p = t.payer.pubkey();
    let to = Address::new_unique();
    let fake = Address::new_unique();
    let err = t.run(&[2, 5_000], vec![AccountMeta::new(p, true), AccountMeta::new(to, false), AccountMeta::new_readonly(fake, false)], &[]).unwrap_err();
    assert!(err.contains("Custom(4294901761)"), "{err}");
}

#[test]
fn creates_an_account_at_a_program_address() {
    let mut t = T::new();
    let p = t.payer.pubkey();
    let (vault, _) = t.pda(&[b"vault", p.as_ref()]);
    t.run(&[3, 64], vec![AccountMeta::new(p, true), AccountMeta::new(vault, false), AccountMeta::new_readonly(system(), false)], &[]).unwrap();
    let a = t.svm.get_account(&vault).unwrap();
    assert_eq!((a.owner, a.data.len(), a.lamports), (t.id, 64, 1_000_000_000));
    // Someone else's vault address: refused before any call.
    let other = Address::new_unique();
    let err = t.run(&[3, 64], vec![AccountMeta::new(p, true), AccountMeta::new(other, false), AccountMeta::new_readonly(system(), false)], &[]).unwrap_err();
    assert!(err.contains("Custom(101)"), "{err}");
}

#[test]
fn program_addresses_check_with_a_stored_bump() {
    let mut t = T::new();
    let p = t.payer.pubkey();
    let n: u64 = 42;
    let (vault, _) = t.pda(&[b"vault", &n.to_le_bytes()]);
    t.run(&[13, n], vec![AccountMeta::new_readonly(vault, false), AccountMeta::new(p, true)], &[]).unwrap();
    let err = t.run(&[13, n + 1], vec![AccountMeta::new_readonly(vault, false), AccountMeta::new(p, true)], &[]).unwrap_err();
    assert!(err.contains("Custom(106)"), "{err}");
}

/// A mint at ("mint") with authority ("authority"), a user's associated
/// token account, minting, transfer, burn and approve.
#[test]
fn spl_token_end_to_end() {
    let mut t = T::new();
    let p = t.payer.pubkey();
    let (mint, _) = t.pda(&[b"mint"]);
    let (authority, _) = t.pda(&[b"authority"]);
    t.run(
        &[4],
        vec![
            AccountMeta::new(p, true),
            AccountMeta::new(mint, false),
            AccountMeta::new_readonly(authority, false),
            AccountMeta::new_readonly(system(), false),
            AccountMeta::new_readonly(token(), false),
        ],
        &[],
    )
    .unwrap();
    let m = t.data(&mint);
    assert_eq!((m.len(), m[44], m[45]), (82, 6, 1), "decimals 6, initialized");
    assert_eq!(&m[4..36], authority.as_ref());

    // Associated token accounts for the payer and for a second user, paid by
    // a third account: an account may appear only once in an instruction
    // (rattle::accounts::begin refuses duplicates).
    let user = Keypair::new();
    let funder = Keypair::new();
    t.svm.airdrop(&funder.pubkey(), 1_000_000_000).unwrap();
    let ata = |owner: &Address| Address::find_program_address(&[owner.as_ref(), token().as_ref(), mint.as_ref()], &ata_program()).0;
    for owner in [p, user.pubkey()] {
        let accounts = vec![
            AccountMeta::new(funder.pubkey(), true),
            AccountMeta::new(ata(&owner), false),
            AccountMeta::new_readonly(owner, false),
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new_readonly(system(), false),
            AccountMeta::new_readonly(token(), false),
            AccountMeta::new_readonly(ata_program(), false),
        ];
        t.run(&[5], accounts.clone(), &[&funder]).unwrap();
        // Idempotent: creating it again is fine.
        t.run(&[5], accounts, &[&funder]).unwrap();
    }
    let (mine, theirs) = (ata(&p), ata(&user.pubkey()));

    // Mint 1,000 to the payer, signed by the program's authority address.
    let mint_to = |amount| (vec![6, amount], vec![AccountMeta::new(mint, false), AccountMeta::new(mine, false), AccountMeta::new_readonly(authority, false), AccountMeta::new_readonly(token(), false)]);
    let (d, a) = mint_to(1_000);
    t.run(&d, a, &[]).unwrap();
    assert_eq!(u64_at(&t.data(&mine), 64), 1_000);
    assert_eq!(u64_at(&t.data(&mint), 36), 1_000, "supply");

    // A wrong authority account is refused before the call.
    let (d, mut a) = mint_to(1);
    a[2] = AccountMeta::new_readonly(Address::new_unique(), false);
    assert!(t.run(&d, a, &[]).unwrap_err().contains("Custom(101)"));

    // Transfer 300 to the user, signed by the payer.
    t.run(&[7, 300], vec![AccountMeta::new(mine, false), AccountMeta::new(theirs, false), AccountMeta::new_readonly(p, true), AccountMeta::new_readonly(token(), false)], &[]).unwrap();
    assert_eq!((u64_at(&t.data(&mine), 64), u64_at(&t.data(&theirs), 64)), (700, 300));

    // The user can't move the payer's tokens.
    let err = t.run(&[7, 1], vec![AccountMeta::new(mine, false), AccountMeta::new(theirs, false), AccountMeta::new_readonly(user.pubkey(), true), AccountMeta::new_readonly(token(), false)], &[&user]);
    assert!(err.is_err());

    // Burn 200 of the payer's.
    t.run(&[8, 200], vec![AccountMeta::new(mine, false), AccountMeta::new(mint, false), AccountMeta::new_readonly(p, true), AccountMeta::new_readonly(token(), false)], &[]).unwrap();
    assert_eq!(u64_at(&t.data(&mine), 64), 500);
    assert_eq!(u64_at(&t.data(&mint), 36), 800, "supply after burning");

    // Approve the user for 50, then read both layouts through rattle::token.
    t.run(&[9, 50], vec![AccountMeta::new(mine, false), AccountMeta::new_readonly(user.pubkey(), false), AccountMeta::new_readonly(p, true), AccountMeta::new_readonly(token(), false)], &[]).unwrap();
    let logs = t.run(&[10], vec![AccountMeta::new_readonly(mine, false), AccountMeta::new_readonly(mint, false), AccountMeta::new_readonly(p, false)], &[]).unwrap();
    assert!(has(&logs, &logged([500, 50, 1, 800, 6])), "{logs:#?}");
    // The wrong owner: refused.
    let err = t.run(&[10], vec![AccountMeta::new_readonly(mine, false), AccountMeta::new_readonly(mint, false), AccountMeta::new_readonly(user.pubkey(), false)], &[]).unwrap_err();
    assert!(err.contains("Custom(105)"), "{err}");
    // A mint passed as a token account: refused.
    let err = t.run(&[10], vec![AccountMeta::new_readonly(mint, false), AccountMeta::new_readonly(mine, false), AccountMeta::new_readonly(p, false)], &[]).unwrap_err();
    assert!(err.contains("Custom(103)"), "{err}");
}

/// After a call grows an account, the accounts after it are still found:
/// the walk uses each account's starting length.
#[test]
fn accounts_after_a_resized_one_are_still_found() {
    let mut t = T::new();
    let p = t.payer.pubkey();
    let new = Keypair::new();
    let last = Address::new_unique();
    // Funded, so the program's small payment to it needs no rent.
    t.svm.airdrop(&last, 1_000_000).unwrap();
    for space in [0u64, 1, 100, 1000] {
        let new = if space == 0 { Keypair::new() } else { new.insecure_clone() };
        let fresh = Keypair::new();
        let target = if space == 0 { &new } else { &fresh };
        let logs = t
            .run(
                &[11, space],
                vec![AccountMeta::new(p, true), AccountMeta::new(target.pubkey(), true), AccountMeta::new_readonly(system(), false), AccountMeta::new(last, false)],
                &[target],
            )
            .unwrap();
        assert!(has(&logs, &format!("Program log: {last}")), "{space}: {logs:#?}");
        assert_eq!(t.svm.get_account(&target.pubkey()).unwrap().data.len() as u64, space);
    }
    assert_eq!(t.lamports(&last), 1_000_000 + 777 * 4);
}

#[test]
fn logging_labels_values() {
    let mut t = T::new();
    let p = t.payer.pubkey();
    let logs = t.run(&[12], vec![AccountMeta::new(p, true)], &[]).unwrap();
    for line in [
        "Program log: value".to_string(),
        logged([1000, 0, 0, 0, 0]),
        "Program log: big".to_string(),
        logged([7, 9, 0, 0, 0]),
        "Program log: program".to_string(),
        format!("Program log: {}", t.id),
        "Program log: first".to_string(),
        format!("Program log: {p}"),
    ] {
        assert!(has(&logs, &line), "{line}: {logs:#?}");
    }
}

#[test]
fn move_lamports_between_accounts() {
    let mut t = T::new();
    let p = t.payer.pubkey();
    let a = Address::new_unique();
    let b = Address::new_unique();
    t.svm.set_account(a, Account { lamports: 10_000_000, data: vec![], owner: t.id, executable: false, rent_epoch: 0 }).unwrap();
    t.svm.set_account(b, Account { lamports: 10_000_000, data: vec![], owner: system(), executable: false, rent_epoch: 0 }).unwrap();
    t.run(&[14, 1_000], vec![AccountMeta::new(a, false), AccountMeta::new(b, false), AccountMeta::new(p, true)], &[]).unwrap();
    assert_eq!((t.lamports(&a), t.lamports(&b)), (10_000_000 - 1_000, 10_000_000 + 1_000));
    // From an account this program doesn't own: the runtime refuses.
    assert!(t.run(&[14, 1_000], vec![AccountMeta::new(b, false), AccountMeta::new(a, false), AccountMeta::new(p, true)], &[]).is_err());
}
