//! Compiles the examples with rattle-svm and runs them in Solana's VM
//! (litesvm, with mainnet's features, so sBPF v3 is on).

use litesvm::LiteSVM;
use solana_address::Address;
use solana_instruction::Instruction;
use solana_keypair::Keypair;
use solana_message::Message;
use solana_signer::Signer;
use solana_transaction::Transaction;

fn example(name: &str) -> Vec<u8> {
    let path = format!("{}/../examples/{name}.rt", env!("CARGO_MANIFEST_DIR"));
    let src = std::fs::read_to_string(&path).unwrap();
    rattle_svm::compile(&src).unwrap_or_else(|e| panic!("{path}:{e}"))
}

struct Run {
    ok: bool,
    logs: Vec<String>,
    err: String,
}

fn run(program: &[u8], data: &[u8]) -> Run {
    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_unique();
    svm.add_program(id, program).expect("the VM accepts the program");
    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), 1_000_000_000).unwrap();
    let ix = Instruction { program_id: id, accounts: vec![], data: data.to_vec() };
    let msg = Message::new(&[ix], Some(&payer.pubkey()));
    let tx = Transaction::new(&[&payer], msg, svm.latest_blockhash());
    match svm.send_transaction(tx) {
        Ok(meta) => Run { ok: true, logs: meta.logs, err: String::new() },
        Err(failed) => Run { ok: false, logs: failed.meta.logs, err: format!("{:?}", failed.err) },
    }
}

#[test]
fn hello_logs() {
    let r = run(&example("hello"), &[]);
    println!("{:#?}", r.logs);
    assert!(r.ok, "{}", r.err);
    assert!(r.logs.iter().any(|l| l == "Program log: hello from Rattle"));
}

const CODE: u64 = 0x5241_5454_4c45_2121;

#[test]
fn the_right_code_unlocks() {
    let r = run(&example("unlock"), &CODE.to_le_bytes());
    println!("{:#?}", r.logs);
    assert!(r.ok, "{}", r.err);
    assert!(r.logs.iter().any(|l| l == "Program log: unlocked"));
}

#[test]
fn wrong_codes_fail() {
    let program = example("unlock");
    for bad in [0u64, 1, CODE - 1, CODE + 1, CODE ^ (1 << 63), u64::MAX] {
        let r = run(&program, &bad.to_le_bytes());
        assert!(!r.ok, "code {bad:#x} must not unlock");
        assert!(r.err.contains("Custom(1)"), "{}", r.err);
        assert!(r.logs.iter().any(|l| l == "Program log: wrong code"));
    }
}

#[test]
fn malformed_input_fails() {
    let program = example("unlock");
    for data in [&[][..], &CODE.to_le_bytes()[..7], &[0u8; 9][..]] {
        let r = run(&program, data);
        assert!(!r.ok);
        assert!(r.err.contains("Custom(2)"), "{}", r.err);
    }
}

/// Ten thousand pseudo-random codes, each run through the VM: only `CODE` opens.
#[test]
fn only_the_code_unlocks_over_many_random_codes() {
    let program = example("unlock");
    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_unique();
    svm.add_program(id, &program).unwrap();
    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), 100_000_000_000).unwrap();
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    for i in 0..10_000u64 {
        // splitmix64
        x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = x;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        let code = if i == 5_000 { CODE } else { z ^ (z >> 31) };
        // A distinct second byte of data would change the instruction; vary the
        // blockhash instead by expiring it, so every transaction is unique.
        svm.expire_blockhash();
        let ix = Instruction { program_id: id, accounts: vec![], data: code.to_le_bytes().to_vec() };
        let tx = Transaction::new(&[&payer], Message::new(&[ix], Some(&payer.pubkey())), svm.latest_blockhash());
        let ok = svm.send_transaction(tx).is_ok();
        assert_eq!(ok, code == CODE, "code {code:#x}");
    }
}
