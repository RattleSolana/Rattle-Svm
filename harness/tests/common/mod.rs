//! Runs a program in Solana's VM and in the reference interpreter, with the
//! same instruction data and no accounts, and requires the same logs and
//! outcome.
#![allow(dead_code)]

use litesvm::LiteSVM;
use rattle_svm::interp::{self, Stop};
use solana_address::Address;
use solana_instruction::Instruction;
use solana_keypair::Keypair;
use solana_message::Message;
use solana_signer::Signer;
use solana_transaction::Transaction;

pub const PROGRAM_ID: [u8; 32] = [7; 32];

#[derive(Debug)]
pub enum Ending {
    Success,
    Code(u64),
    /// A panic, with its message.
    Panic(String),
    Abort,
}

/// The program's logs and ending, which the VM and the interpreter agree on.
pub fn run(src: &str, data: &[u8]) -> (Vec<String>, Ending) {
    let program = rattle_svm::compile(src).unwrap_or_else(|e| panic!("doesn't compile: {e}"));
    let ast = rattle_svm::parse_program(src).unwrap();
    let mut input = vec![0u8; 8];
    input.extend_from_slice(&(data.len() as u64).to_le_bytes());
    input.extend_from_slice(data);
    input.extend_from_slice(&PROGRAM_ID);
    let want = interp::run(&ast, interp::Config { input, rent: (2575, 1.0), ..interp::Config::default() });

    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_from_array(PROGRAM_ID);
    svm.add_program(id, &program).expect("the VM accepts the program");
    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), 1_000_000_000).unwrap();
    let ix = Instruction { program_id: id, accounts: vec![], data: data.to_vec() };
    let tx = Transaction::new(&[&payer], Message::new(&[ix], Some(&payer.pubkey())), svm.latest_blockhash());
    let (ok, logs, err) = match svm.send_transaction(tx) {
        Ok(meta) => (true, meta.logs, String::new()),
        Err(failed) => (false, failed.meta.logs, format!("{:?}", failed.err)),
    };
    let logs: Vec<String> = logs.iter().filter_map(|l| l.strip_prefix("Program log: ").map(str::to_string)).collect();
    assert_eq!(want.logs, logs, "logs: interpreter {:?}, vm {err}", want.result);
    let ending = match &want.result {
        Ok(0) => Ending::Success,
        Ok(c) => Ending::Code(*c),
        Err(Stop::Panic) => Ending::Panic(want.logs.last().cloned().unwrap_or_default()),
        Err(Stop::Abort) => Ending::Abort,
        Err(other) => panic!("the interpreter stopped with {other:?}"),
    };
    match &ending {
        Ending::Success => assert!(ok, "vm failed: {err}"),
        Ending::Code(c) => assert!(err.contains(&format!("Custom({c})")), "vm: {err}"),
        _ => assert!(!ok && !err.contains("Custom("), "vm: {err}"),
    }
    (logs, ending)
}

pub fn both(src: &str, data: &[u8]) -> Ending {
    run(src, data).1
}
