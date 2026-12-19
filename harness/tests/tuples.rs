//! Tuples as values (0.5.0): parameters, arguments, copies, assignment,
//! in the VM and the interpreter, with the optimizer on and off.

mod common;
use common::{run, Ending, PROGRAM_ID};
use litesvm::LiteSVM;
use solana_address::Address;
use solana_instruction::Instruction;
use solana_keypair::Keypair;
use solana_message::Message;
use solana_signer::Signer;
use solana_transaction::Transaction;

fn logs(src: &str) -> Vec<String> {
    let (logs, ending) = run(src, &[]);
    assert!(matches!(ending, Ending::Success), "{ending:?}\n{logs:#?}");
    let out = rattlec::compile_with(src, rattlec::Options { optimize: false }).unwrap_or_else(|e| panic!("{e}"));
    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_from_array(PROGRAM_ID);
    svm.add_program(id, &rattlec::elf::write(&out)).expect("the VM accepts the program");
    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), 1_000_000_000).unwrap();
    let ix = Instruction { program_id: id, accounts: vec![], data: vec![] };
    let tx = Transaction::new(&[&payer], Message::new(&[ix], Some(&payer.pubkey())), svm.latest_blockhash());
    let raw = match svm.send_transaction(tx) {
        Ok(meta) => meta.logs,
        Err(failed) => failed.meta.logs,
    };
    let plain: Vec<String> = raw.iter().filter_map(|l| l.strip_prefix("Program log: ").map(str::to_string)).collect();
    assert_eq!(plain, logs, "with the optimizer off");
    logs
}

#[test]
fn tuples_passed_and_assigned() {
    let src = "use sol::*;

#[repr(C)]
struct Acc { n: u64 }

fn swap(t: (u64, u64)) -> (u64, u64) {
    (t.1, t.0)
}

fn wide(t: (u128, bool), mut k: (u8, u16)) -> u64 {
    k.0 += 1;
    k = (k.0, k.1 * 2);
    if t.1 { (t.0 >> 64) as u64 + k.0 as u64 + k.1 as u64 } else { 0 }
}

fn bump(t: (&mut Acc, u64)) -> (&mut Acc, u64) {
    t.0.n += t.1;
    t
}

fn many(a: u64, t: (u64, u64, u64), b: (u32, u32)) -> u64 {
    a + t.0 * 2 + t.1 * 3 + t.2 * 4 + (b.0 as u64) * 5 + (b.1 as u64) * 6
}

fn entrypoint() -> u64 {
    let p = (3u64, 9u64);
    let mut q = swap(p);
    let r = q;
    q = swap(q);
    q.1 += 100;
    let w = wide(((7u128 << 64) | 1, true), (4, 10));
    let (a, n) = bump((Acc::at(0x3_0000_0000), 5));
    bump((a, n + 1));
    log_u64(p.0, r.0, r.1, q.0, q.1);
    log_u64(w, Acc::at(0x3_0000_0000).n, many(1, (2, 3, 4), (5, 6)), swap((1, 2)).0, 0);
    0
}";
    assert_eq!(logs(src), ["0x3, 0x9, 0x3, 0x3, 0x6d", "0x20, 0xb, 0x5b, 0x2, 0x0"]);
}
