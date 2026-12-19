//! u128 arithmetic in Solana's VM against Rust's own u128.
//!
//! One program reads cases from its instruction data: two operands and the
//! results Rust computes for them. It checks each result and returns the
//! number of the first case and operation that differ. The operands have
//! every mix of bit lengths, so each path of the multiplication and
//! division helpers runs: one-word operands, a one-word divisor with a
//! two-word dividend, and two-word divisors of every leading-zero count.

use litesvm::LiteSVM;
use solana_address::Address;
use solana_instruction::Instruction;
use solana_keypair::Keypair;
use solana_message::Message;
use solana_signer::Signer;
use solana_transaction::Transaction;

const PROGRAM: &str = r#"
use sol::*;

// Each case: a, b, a / b, a % b, a.wrapping_mul(b), whether a * b fits,
// s, a << s, a >> s, a.wrapping_add(b), a.wrapping_sub(b), a < b.
const CASE: u64 = 192;

#[entrypoint]
fn check(input: u64) -> u64 {
    let len = load_u64(input + 8);
    let mut at = input + 16;
    let end = at + len;
    let mut i = 0u64;
    while at < end {
        let a = load_u128(at);
        let b = load_u128(at + 16);
        let s = load_u128(at + 96) as u32;
        if a / b != load_u128(at + 32) { return 100 * i + 1; }
        if a % b != load_u128(at + 48) { return 100 * i + 2; }
        let p = load_u128(at + 64);
        if a.wrapping_mul(b) != p { return 100 * i + 3; }
        if load_u128(at + 80) == 1 && a * b != p { return 100 * i + 4; }
        if a << s != load_u128(at + 112) { return 100 * i + 5; }
        if a >> s != load_u128(at + 128) { return 100 * i + 6; }
        if a.wrapping_add(b) != load_u128(at + 144) { return 100 * i + 7; }
        if a.wrapping_sub(b) != load_u128(at + 160) { return 100 * i + 8; }
        let lt = load_u128(at + 176) == 1;
        if (a < b) != lt || (a >= b) == lt { return 100 * i + 9; }
        if a.min(b) != (if lt { a } else { b }) { return 100 * i + 10; }
        if a.max(b) != (if lt { b } else { a }) { return 100 * i + 11; }
        if (a <= b) != (lt || a == b) || (a > b) != !(lt || a == b) { return 100 * i + 12; }
        if a >= b && a - b != load_u128(at + 160) { return 100 * i + 13; }
        at += CASE;
        i += 1;
    }
    0
}
"#;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A value with a random number of significant bits, often near a
    /// word boundary, sometimes with long runs of ones.
    fn operand(&mut self) -> u128 {
        let wide = (self.next() as u128) << 64 | self.next() as u128;
        let bits = match self.next() % 4 {
            0 => 64 + self.next() % 3 - 1,
            1 => 128 - self.next() % 3,
            _ => self.next() % 129,
        };
        let v = if bits == 0 { 0 } else { wide >> (128 - bits) };
        if self.next() % 8 == 0 { v | (v >> 1) | (v >> 7) } else { v }
    }
}

fn case(a: u128, b: u128, s: u32) -> Vec<u8> {
    let fields = [
        a,
        b,
        a / b,
        a % b,
        a.wrapping_mul(b),
        a.checked_mul(b).is_some() as u128,
        s as u128,
        a << s,
        a >> s,
        a.wrapping_add(b),
        a.wrapping_sub(b),
        (a < b) as u128,
    ];
    fields.iter().flat_map(|f| f.to_le_bytes()).collect()
}

#[test]
fn u128_arithmetic_matches_rust() {
    let program = rattle_svm::compile(PROGRAM).unwrap();
    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_unique();
    svm.add_program(id, &program).unwrap();
    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), 100_000_000_000).unwrap();
    let cases: u64 = std::env::var("RATTLE_U128_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(6000);
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut done = 0;
    let mut batch = 0u64;
    while done < cases {
        let mut data = Vec::new();
        let mut inputs = Vec::new();
        for _ in 0..5 {
            let a = rng.operand();
            let b = rng.operand().max(1);
            let s = (rng.next() % 128) as u32;
            data.extend(case(a, b, s));
            inputs.push((a, b, s));
        }
        let ix = Instruction { program_id: id, accounts: vec![], data };
        let msg = Message::new(&[ix], Some(&payer.pubkey()));
        let tx = Transaction::new(&[&payer], msg, svm.latest_blockhash());
        if let Err(failed) = svm.send_transaction(tx) {
            let err = format!("{:?}", failed.err);
            if err.contains("AlreadyProcessed") {
                svm.expire_blockhash();
                continue;
            }
            panic!("batch {batch}: {err}\ninputs {inputs:#x?}\nlogs {:#?}", failed.meta.logs);
        }
        done += 5;
        batch += 1;
    }
    println!("{done} u128 cases agree");
}

#[test]
fn u128_overflow_and_division_by_zero_panic() {
    let go = |body: &str| {
        let src = format!("use sol::*;\nfn entrypoint() -> u64 {{\n{body}\n0\n}}");
        let program = rattle_svm::compile(&src).unwrap_or_else(|e| panic!("{e}"));
        let mut svm = LiteSVM::new().with_mainnet_features();
        let id = Address::new_unique();
        svm.add_program(id, &program).unwrap();
        let payer = Keypair::new();
        svm.airdrop(&payer.pubkey(), 1_000_000_000).unwrap();
        let ix = Instruction { program_id: id, accounts: vec![], data: vec![] };
        let msg = Message::new(&[ix], Some(&payer.pubkey()));
        let tx = Transaction::new(&[&payer], msg, svm.latest_blockhash());
        match svm.send_transaction(tx) {
            Ok(_) => String::from("ok"),
            Err(f) => f.meta.logs.iter().find(|l| l.contains("panicked")).cloned().unwrap_or_default(),
        }
    };
    let max = "340282366920938463463374607431768211455u128";
    assert!(go(&format!("let a = {max}; let b = a + 1;")).ends_with("attempt to add with overflow"));
    assert!(go("let a = 0u128; let b = a - 1;").ends_with("attempt to subtract with overflow"));
    assert!(go("let a = 1u128 << 64; let b = a * a;").ends_with("attempt to multiply with overflow"));
    assert!(go("let a = (1u128 << 64) - 1; let b = a * (a + 3);").ends_with("attempt to multiply with overflow"));
    assert!(go("let a = 1u128 << 70; let b = a / (a - a);").ends_with("attempt to divide by zero"));
    assert!(go("let a = 5u128; let b = a % 0;").ends_with("attempt to calculate the remainder with a divisor of zero"));
    assert!(go("let a = 5u128; let b = a << 128u32;").ends_with("attempt to shift left with overflow"));
    assert!(go("let a = 5u64; let b = a >> (1u128 << 64);").ends_with("attempt to shift right with overflow"));
    assert_eq!(go(&format!("let a = {max}; let b = a - a + (a >> 127) * 3; if b != 3 {{ abort(); }}")), "ok");
}
