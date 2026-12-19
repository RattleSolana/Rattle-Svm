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
    let src = std::fs::read_to_string(&path).unwrap();
    rattle_svm::compile(&src).unwrap_or_else(|e| panic!("{path}:{e}"))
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
fn every_helper_block_matches_lib() {
    let lib = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../lib/cpi.rt")).unwrap();
    for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../examples")).unwrap() {
        let path = entry.unwrap().path();
        let src = std::fs::read_to_string(&path).unwrap();
        if src.contains("Cross-program invocation helpers for rattle-svm programs.") {
            assert!(src.contains(lib.trim()), "{} has an outdated copy of lib/cpi.rt", path.display());
        }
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
