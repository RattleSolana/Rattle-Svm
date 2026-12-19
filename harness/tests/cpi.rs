//! Cross-program invocation in Solana's VM: rattle-svm programs calling the
//! system program, signing for program addresses, and driving SPL Token.

use litesvm::LiteSVM;
use solana_address::Address;
use solana_instruction::{AccountMeta, Instruction};
use solana_keypair::Keypair;
use solana_message::Message;
use solana_signer::Signer;
use solana_transaction::Transaction;
use std::str::FromStr;

fn compile(name: &str) -> Vec<u8> {
    let path = format!("{}/../examples/{name}.rt", env!("CARGO_MANIFEST_DIR"));
    rattle_svm::compile_file(&path).unwrap_or_else(|e| panic!("{path}:{e}"))
}

pub fn system() -> Address {
    Address::from_str("11111111111111111111111111111111").unwrap()
}

fn words(ws: &[u64]) -> Vec<u8> {
    ws.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn send(svm: &mut LiteSVM, ix: Instruction, signers: &[&Keypair]) -> Result<Vec<String>, String> {
    svm.expire_blockhash();
    let tx = Transaction::new(signers, Message::new(&[ix], Some(&signers[0].pubkey())), svm.latest_blockhash());
    svm.send_transaction(tx).map(|m| m.logs).map_err(|e| format!("{:?} {:#?}", e.err, e.meta.logs))
}

fn setup(name: &str) -> (LiteSVM, Address, Keypair) {
    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_unique();
    svm.add_program(id, &compile(name)).unwrap();
    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), 10_000_000_000).unwrap();
    (svm, id, payer)
}

#[test]
fn the_examples_import_the_library() {
    // The examples load lib/cpi.rt as a module rather than keep copies.
    for name in ["cpi", "token"] {
        let path = format!("{}/../examples/{name}.rt", env!("CARGO_MANIFEST_DIR"));
        let src = std::fs::read_to_string(&path).unwrap();
        assert!(src.contains("#[path = \"../lib/cpi.rt\"]\nmod cpi;"), "{path} doesn't import lib/cpi.rt");
        assert!(!src.contains("Cross-program invocation helpers for rattle-svm programs."), "{path} has a copy of lib/cpi.rt");
    }
}

#[test]
fn transfers_sol_through_the_system_program() {
    let (mut svm, id, payer) = setup("cpi");
    let to = Address::new_unique();
    let ix = Instruction {
        program_id: id,
        accounts: vec![AccountMeta::new(payer.pubkey(), true), AccountMeta::new(to, false), AccountMeta::new_readonly(system(), false)],
        data: words(&[0, 1_234_567]),
    };
    let logs = send(&mut svm, ix, &[&payer]).unwrap();
    assert!(logs.iter().any(|l| l.contains("invoke [2]")), "{logs:#?}");
    assert_eq!(svm.get_account(&to).unwrap().lamports, 1_234_567);
}

#[test]
fn a_transfer_needs_the_payers_signature() {
    let (mut svm, id, payer) = setup("cpi");
    let victim = Keypair::new();
    svm.airdrop(&victim.pubkey(), 1_000_000_000).unwrap();
    let ix = Instruction {
        program_id: id,
        accounts: vec![AccountMeta::new(victim.pubkey(), false), AccountMeta::new(payer.pubkey(), false), AccountMeta::new_readonly(system(), false)],
        data: words(&[0, 500_000_000]),
    };
    assert!(send(&mut svm, ix, &[&payer]).is_err());
    assert_eq!(svm.get_account(&victim.pubkey()).unwrap().lamports, 1_000_000_000);
}

#[test]
fn creates_an_account_at_a_program_address() {
    let (mut svm, id, payer) = setup("cpi");
    let (vault, _) = Address::find_program_address(&[b"vault", payer.pubkey().as_ref()], &id);
    let rent = svm.minimum_balance_for_rent_exemption(64);
    let ix = |vault| Instruction {
        program_id: id,
        accounts: vec![AccountMeta::new(payer.pubkey(), true), AccountMeta::new(vault, false), AccountMeta::new_readonly(system(), false)],
        data: words(&[1, rent, 64]),
    };
    send(&mut svm, ix(vault), &[&payer]).unwrap();
    let a = svm.get_account(&vault).unwrap();
    assert_eq!((a.owner, a.data.len(), a.lamports), (id, 64, rent));
    // Any other address is refused, so nobody can make the program sign for it.
    let other = Address::new_unique();
    let err = send(&mut svm, ix(other), &[&payer]).unwrap_err();
    assert!(err.contains("Custom(3)"), "{err}");
}

mod token {
    use super::*;

    pub fn token_program() -> Address {
        Address::from_str("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA").unwrap()
    }

    struct T {
        svm: LiteSVM,
        id: Address,
        payer: Keypair,
        mint: Address,
        authority: Address,
    }

    fn create_mint() -> T {
        let (mut svm, id, payer) = setup("token");
        let (mint, _) = Address::find_program_address(&[b"mint"], &id);
        let (authority, _) = Address::find_program_address(&[b"authority"], &id);
        let rent = svm.minimum_balance_for_rent_exemption(82);
        let ix = Instruction {
            program_id: id,
            accounts: vec![
                AccountMeta::new(payer.pubkey(), true),
                AccountMeta::new(mint, false),
                AccountMeta::new_readonly(authority, false),
                AccountMeta::new_readonly(system(), false),
                AccountMeta::new_readonly(token_program(), false),
            ],
            data: words(&[0, rent, 6]),
        };
        send(&mut svm, ix, &[&payer]).unwrap();
        T { svm, id, payer, mint, authority }
    }

    /// A token account for `owner`, made the way a client would.
    fn token_account(t: &mut T, owner: &Address) -> Address {
        let account = Keypair::new();
        let rent = t.svm.minimum_balance_for_rent_exemption(165);
        let mut create = 0u32.to_le_bytes().to_vec();
        create.extend_from_slice(&rent.to_le_bytes());
        create.extend_from_slice(&165u64.to_le_bytes());
        create.extend_from_slice(token_program().as_ref());
        let mut init = vec![18u8];
        init.extend_from_slice(owner.as_ref());
        let ixs = [
            Instruction { program_id: system(), accounts: vec![AccountMeta::new(t.payer.pubkey(), true), AccountMeta::new(account.pubkey(), true)], data: create },
            Instruction { program_id: token_program(), accounts: vec![AccountMeta::new(account.pubkey(), false), AccountMeta::new_readonly(t.mint, false)], data: init },
        ];
        t.svm.expire_blockhash();
        let tx = Transaction::new(&[&t.payer, &account], Message::new(&ixs, Some(&t.payer.pubkey())), t.svm.latest_blockhash());
        t.svm.send_transaction(tx).unwrap();
        account.pubkey()
    }

    fn balance(t: &T, account: &Address) -> u64 {
        let d = t.svm.get_account(account).unwrap().data;
        u64::from_le_bytes(d[64..72].try_into().unwrap())
    }

    fn mint_to(t: &mut T, to: &Address, authority: Address, token: Address, amount: u64) -> Result<Vec<String>, String> {
        let ix = Instruction {
            program_id: t.id,
            accounts: vec![
                AccountMeta::new(t.mint, false),
                AccountMeta::new(*to, false),
                AccountMeta::new_readonly(authority, false),
                AccountMeta::new_readonly(token, false),
            ],
            data: words(&[1, amount]),
        };
        let payer = t.payer.insecure_clone();
        send(&mut t.svm, ix, &[&payer])
    }

    #[test]
    fn creates_a_mint_whose_authority_is_a_program_address() {
        let t = create_mint();
        let m = t.svm.get_account(&t.mint).unwrap();
        assert_eq!(m.owner, token_program());
        assert_eq!(&m.data[0..4], &[1, 0, 0, 0], "a mint authority is set");
        assert_eq!(&m.data[4..36], t.authority.as_ref());
        assert_eq!(m.data[44], 6, "decimals");
        assert_eq!(m.data[45], 1, "initialized");
    }

    #[test]
    fn mints_and_transfers_real_tokens() {
        let mut t = create_mint();
        let alice = Keypair::new();
        let bob = Address::new_unique();
        let a = token_account(&mut t, &alice.pubkey());
        let b = token_account(&mut t, &bob);
        let (authority, token) = (t.authority, token_program());
        mint_to(&mut t, &a, authority, token, 1_000_000).unwrap();
        assert_eq!(balance(&t, &a), 1_000_000);
        let supply = u64::from_le_bytes(t.svm.get_account(&t.mint).unwrap().data[36..44].try_into().unwrap());
        assert_eq!(supply, 1_000_000);

        let ix = Instruction {
            program_id: t.id,
            accounts: vec![
                AccountMeta::new(a, false),
                AccountMeta::new(b, false),
                AccountMeta::new_readonly(alice.pubkey(), true),
                AccountMeta::new_readonly(token_program(), false),
            ],
            data: words(&[2, 300_000]),
        };
        let payer = t.payer.insecure_clone();
        send(&mut t.svm, ix.clone(), &[&payer, &alice]).unwrap();
        assert_eq!((balance(&t, &a), balance(&t, &b)), (700_000, 300_000));

        // Without the owner's signature the program refuses.
        let mut unsigned = ix;
        unsigned.accounts[2].is_signer = false;
        let err = send(&mut t.svm, unsigned, &[&payer]).unwrap_err();
        assert!(err.contains("Custom(5)"), "{err}");
    }

    #[test]
    fn nobody_else_can_mint() {
        let mut t = create_mint();
        let a = token_account(&mut t, &Address::new_unique());
        // An attacker's own key as the authority.
        let err = mint_to(&mut t, &a, Address::new_unique(), token_program(), 5).unwrap_err();
        assert!(err.contains("Custom(3)"), "{err}");
        // A fake token program.
        let authority = t.authority;
        let err = mint_to(&mut t, &a, authority, Address::new_unique(), 5).unwrap_err();
        assert!(err.contains("Custom(4)"), "{err}");
        assert_eq!(balance(&t, &a), 0);
    }
}

/// A duplicate account's entry is 8 bytes, not a header: lib/cpi.rt's
/// `account` finds the account it repeats, and `next_account` refuses to
/// read one as a header (which would read the instruction data after it).
#[test]
fn duplicate_accounts_resolve_to_the_original() {
    let root = r#"
use sol::*;
#[path = "../lib/cpi.rt"]
mod cpi;
use cpi::*;

#[accounts]
struct S { #[signer] user: Account, a: Account }

#[instruction(0)]
fn look(s: &S) -> u64 {
    let input = s.user as u64 - 8;
    let a = account(input, 1);
    let dup = account(input, 2);
    log_u64(load_u64(dup + ACC_OWNER), load_u64(a + ACC_OWNER), (dup == a) as u64, 0, 0);
    0
}

#[instruction(1)]
fn step(s: &S) -> u64 {
    next_account(s.a as u64);
    0
}
"#;
    let lib = std::fs::read_to_string(format!("{}/../lib/cpi.rt", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let mut read = |name: &str| name.ends_with("cpi.rt").then(|| lib.clone());
    let elf = rattle_svm::compile_files("examples/dup.rt", root, &mut read, rattle_svm::Options::default()).unwrap_or_else(|e| panic!("{e}"));
    let elf = rattle_svm::elf::write(&elf);
    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_unique();
    svm.add_program(id, &elf).unwrap();
    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), 10_000_000_000).unwrap();
    let a = Address::new_unique();
    let owner = Address::new_from_array([0x22; 32]);
    svm.set_account(a, solana_account::Account { lamports: 1_000_000, data: vec![0; 8], owner, executable: false, rent_epoch: 0 }).unwrap();
    let metas = vec![AccountMeta::new(payer.pubkey(), true), AccountMeta::new(a, false), AccountMeta::new(a, false)];
    let ix = Instruction { program_id: id, accounts: metas.clone(), data: vec![0] };
    let logs = send(&mut svm, ix, &[&payer]).unwrap();
    let want = format!("Program log: {:#x}, {:#x}, 0x1, 0x0, 0x0", u64::from_le_bytes([0x22; 8]), u64::from_le_bytes([0x22; 8]));
    assert!(logs.contains(&want), "{logs:#?}");
    // `next_account` from `a` reaches the duplicate and aborts.
    let ix = Instruction { program_id: id, accounts: metas, data: vec![1] };
    let err = send(&mut svm, ix, &[&payer]).unwrap_err();
    assert!(err.contains("the next account is a duplicate"), "{err}");
}
