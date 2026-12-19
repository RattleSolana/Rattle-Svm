//! `amm <program-id> <pool-keypair.json> <payer-keypair.json> <rpc-url> <tag> <a> <b>`
//!
//! Creates the pool account (24 bytes, owned by the program) on first use,
//! then sends one instruction (tag, a, b) and prints the logs, the signature
//! and the reserves.

use solana_address::Address;
use solana_commitment_config::CommitmentConfig;
use solana_instruction::{AccountMeta, Instruction};
use solana_keypair::Keypair;
use solana_message::Message;
use solana_rpc_client::rpc_client::RpcClient;
use solana_signer::Signer;
use solana_transaction::Transaction;
use std::str::FromStr;

fn read_keypair(path: &str) -> Keypair {
    let text = std::fs::read_to_string(path).unwrap();
    let bytes: Vec<u8> = text.trim().trim_matches(['[', ']']).split(',').map(|n| n.trim().parse().unwrap()).collect();
    Keypair::try_from(&bytes[..]).unwrap()
}

/// The system program's `CreateAccount`: tag 0 (u32), lamports, space, owner.
fn create_account(payer: &Address, new: &Address, lamports: u64, space: u64, owner: &Address) -> Instruction {
    let mut data = 0u32.to_le_bytes().to_vec();
    data.extend_from_slice(&lamports.to_le_bytes());
    data.extend_from_slice(&space.to_le_bytes());
    data.extend_from_slice(owner.as_ref());
    Instruction {
        program_id: Address::from_str("11111111111111111111111111111111").unwrap(),
        accounts: vec![AccountMeta::new(*payer, true), AccountMeta::new(*new, true)],
        data,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 7 {
        eprintln!("usage: amm <program-id> <pool-keypair.json> <payer-keypair.json> <rpc-url> <tag> <a> <b>");
        std::process::exit(2);
    }
    let program = Address::from_str(&args[0]).unwrap();
    let counter = read_keypair(&args[1]);
    let payer = read_keypair(&args[2]);
    let rpc = RpcClient::new_with_commitment(args[3].clone(), CommitmentConfig::confirmed());

    if rpc.get_account(&counter.pubkey()).is_err() {
        let lamports = rpc.get_minimum_balance_for_rent_exemption(24).unwrap();
        let ix = create_account(&payer.pubkey(), &counter.pubkey(), lamports, 24, &program);
        let tx = Transaction::new(&[&payer, &counter], Message::new(&[ix], Some(&payer.pubkey())), rpc.get_latest_blockhash().unwrap());
        let sig = rpc.send_and_confirm_transaction(&tx).unwrap();
        println!("created pool {} in {sig}", counter.pubkey());
    }

    let mut data = Vec::new();
    for arg in &args[4..7] {
        data.extend_from_slice(&arg.parse::<u64>().expect("tag, a and b are u64s").to_le_bytes());
    }
    let ix = Instruction { program_id: program, accounts: vec![AccountMeta::new(counter.pubkey(), false)], data };
    let tx = Transaction::new(&[&payer], Message::new(&[ix], Some(&payer.pubkey())), rpc.get_latest_blockhash().unwrap());
    let sim = rpc.simulate_transaction(&tx).unwrap().value;
    for log in sim.logs.unwrap_or_default() {
        println!("  {log}");
    }
    if let Some(err) = sim.err {
        println!("result: {err:?}");
        std::process::exit(1);
    }
    let sig = rpc.send_and_confirm_transaction(&tx).unwrap();
    let data = rpc.get_account_data(&counter.pubkey()).unwrap();
    println!("signature: {sig}");
    let word = |i: usize| u64::from_le_bytes(data[i..i + 8].try_into().unwrap());
    println!("reserves: x = {}, y = {}", word(8), word(16));
}
