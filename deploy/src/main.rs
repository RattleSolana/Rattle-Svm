//! `rattle-svm-deploy <program.so> <program-keypair.json> <payer-keypair.json> <rpc-url>`
//!
//! Deploys a program with the upgradeable BPF loader (loader-v3): creates a
//! buffer, writes the program into it in chunks, then deploys it. The cluster
//! verifies the program; this tool doesn't parse it, so it works for sBPF v3
//! programs that older CLIs can't read.

use solana_commitment_config::CommitmentConfig;
use solana_instruction::Instruction;
use solana_keypair::Keypair;
use solana_loader_v3_interface::{instruction as loader, state::UpgradeableLoaderState};
use solana_message::Message;
use solana_rpc_client::rpc_client::RpcClient;
use solana_signer::Signer;
use solana_transaction::Transaction;

fn read_keypair(path: &str) -> Keypair {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("can't read {path}: {e}"));
    let bytes: Vec<u8> = text
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(|n| n.trim().parse().expect("a keypair file is a JSON array of bytes"))
        .collect();
    Keypair::try_from(&bytes[..]).expect("a keypair is 64 bytes")
}

fn send(rpc: &RpcClient, ixs: &[Instruction], payer: &Keypair, signers: &[&Keypair]) -> String {
    let blockhash = rpc.get_latest_blockhash().expect("blockhash");
    let tx = Transaction::new(signers, Message::new(ixs, Some(&payer.pubkey())), blockhash);
    rpc.send_and_confirm_transaction(&tx).unwrap_or_else(|e| panic!("transaction failed: {e}")).to_string()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 4 {
        eprintln!("usage: rattle-svm-deploy <program.so> <program-keypair.json> <payer-keypair.json> <rpc-url>");
        std::process::exit(2);
    }
    let program = std::fs::read(&args[0]).expect("read the program");
    let program_kp = read_keypair(&args[1]);
    let payer = read_keypair(&args[2]);
    let rpc = RpcClient::new_with_commitment(args[3].clone(), CommitmentConfig::confirmed());

    let buffer = Keypair::new();
    let buffer_len = UpgradeableLoaderState::size_of_buffer(program.len());
    let buffer_lamports = rpc.get_minimum_balance_for_rent_exemption(buffer_len).unwrap();
    let ixs = loader::create_buffer(&payer.pubkey(), &buffer.pubkey(), &payer.pubkey(), buffer_lamports, program.len()).unwrap();
    send(&rpc, &ixs, &payer, &[&payer, &buffer]);
    eprintln!("buffer {} created", buffer.pubkey());

    const CHUNK: usize = 900;
    for (i, chunk) in program.chunks(CHUNK).enumerate() {
        let ix = loader::write(&buffer.pubkey(), &payer.pubkey(), (i * CHUNK) as u32, chunk.to_vec());
        send(&rpc, &[ix], &payer, &[&payer]);
    }
    eprintln!("{} bytes written", program.len());

    let program_lamports = rpc.get_minimum_balance_for_rent_exemption(UpgradeableLoaderState::size_of_program()).unwrap();
    #[allow(deprecated)]
    let ixs = loader::deploy_with_max_program_len(
        &payer.pubkey(),
        &program_kp.pubkey(),
        &buffer.pubkey(),
        &payer.pubkey(),
        program_lamports,
        program.len(),
    )
    .unwrap();
    let sig = send(&rpc, &ixs, &payer, &[&payer, &program_kp]);
    println!("program {}", program_kp.pubkey());
    println!("deployed in {sig}");
}
