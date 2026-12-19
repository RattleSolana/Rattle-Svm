//! `rattle-svm-call <program-id> <payer-keypair.json> <rpc-url> <data-hex>`
//!
//! Sends one instruction with the given data and no accounts, and prints the
//! program's logs and the signature. Failed transactions are sent too
//! (preflight skipped), so they are recorded on chain.

use solana_address::Address;
use solana_commitment_config::CommitmentConfig;
use solana_instruction::Instruction;
use solana_keypair::Keypair;
use solana_message::Message;
use solana_rpc_client::rpc_client::RpcClient;
use solana_rpc_client_api::config::RpcSendTransactionConfig;
use solana_signer::Signer;
use solana_transaction::Transaction;
use std::str::FromStr;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 4 {
        eprintln!("usage: rattle-svm-call <program-id> <payer-keypair.json> <rpc-url> <data-hex>");
        std::process::exit(2);
    }
    let program = Address::from_str(&args[0]).expect("a program id");
    let text = std::fs::read_to_string(&args[1]).unwrap();
    let bytes: Vec<u8> = text.trim().trim_matches(['[', ']']).split(',').map(|n| n.trim().parse().unwrap()).collect();
    let payer = Keypair::try_from(&bytes[..]).unwrap();
    let rpc = RpcClient::new_with_commitment(args[2].clone(), CommitmentConfig::confirmed());
    let hex = args[3].trim_start_matches("0x");
    let data: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();

    let ix = Instruction { program_id: program, accounts: vec![], data };
    let tx = Transaction::new(&[&payer], Message::new(&[ix], Some(&payer.pubkey())), rpc.get_latest_blockhash().unwrap());
    let sim = rpc.simulate_transaction(&tx).unwrap().value;
    for log in sim.logs.unwrap_or_default() {
        println!("  {log}");
    }
    println!("result: {}", sim.err.map(|e| format!("{e:?}")).unwrap_or_else(|| "success".into()));
    let config = RpcSendTransactionConfig { skip_preflight: true, ..Default::default() };
    let sig = rpc.send_transaction_with_config(&tx, config).unwrap();
    let _ = rpc.confirm_transaction_with_spinner(&sig, &tx.message.recent_blockhash, CommitmentConfig::confirmed());
    println!("signature: {sig}");
}
