//! Runs hello, counter and an AMM, each written four ways (Rattle, Anchor,
//! native Rust with solana-program, minimal Rust with pinocchio), in Solana's
//! VM; checks that all four behave the same; and measures size, compute units
//! and deploy cost. Writes `results.json` and prints a Markdown table.
//!
//!   cargo run --release -- <path to benchmarks/>

use litesvm::LiteSVM;
use sha2::{Digest, Sha256};
use solana_account::Account;
use solana_address::Address;
use solana_instruction::{AccountMeta, Instruction};
use solana_keypair::Keypair;
use solana_message::Message;
use solana_signer::Signer;
use solana_transaction::Transaction;
use std::str::FromStr;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Rattle,
    Anchor,
    Native,
    Minimal,
}

impl Kind {
    const ALL: [Kind; 4] = [Kind::Rattle, Kind::Anchor, Kind::Native, Kind::Minimal];
    fn name(self) -> &'static str {
        match self {
            Kind::Rattle => "Rattle (rattle-svm)",
            Kind::Anchor => "Anchor",
            Kind::Native => "Rust (solana-program)",
            Kind::Minimal => "Rust (pinocchio, no_std)",
        }
    }
    fn key(self) -> &'static str {
        match self {
            Kind::Rattle => "rattle",
            Kind::Anchor => "anchor",
            Kind::Native => "native",
            Kind::Minimal => "pinocchio",
        }
    }
}

/// Anchor's 8-byte discriminators.
fn disc(preimage: &str) -> [u8; 8] {
    Sha256::digest(preimage.as_bytes())[..8].try_into().unwrap()
}

fn anchor_id(program: &str) -> Address {
    Address::from_str(match program {
        "hello" => "HU4TqtabuFnyDD9bED7PVfESboBwaDXf99SeYV5wY6Yf",
        "counter" => "F3rPRrqDWob4jYzJMKCeJCm9qK8zQSRbMHctKKGijXSm",
        _ => "FCuEXpfr8X3b4RukatCvYejbzgVGbKxFzwvV3rkRfAXy",
    })
    .unwrap()
}

fn load(root: &str, kind: Kind, program: &str) -> Vec<u8> {
    match kind {
        Kind::Rattle => {
            let src = std::fs::read_to_string(format!("{root}/../examples/{program}.rt")).unwrap();
            rattle_svm::compile(&src).unwrap()
        }
        _ => std::fs::read(format!("{root}/programs/target/deploy/{}_{program}.so", kind.key())).unwrap_or_else(|e| {
            panic!("{}_{program}.so: {e}; build the Rust programs first (run.sh does)", kind.key())
        }),
    }
}

struct Vm {
    svm: LiteSVM,
    id: Address,
    payer: Keypair,
    kind: Kind,
}

/// One call's outcome: success with its compute units and the program's
/// numeric log line, or failure with the program's error code (if custom).
#[derive(Debug, Clone)]
struct Outcome {
    ok: bool,
    cu: u64,
    /// What the call's log syscalls cost, from its log: each
    /// `Program log: ` line is one `sol_log_` (the larger of 100 units and
    /// the message's length) or `sol_log_64_` (100 units, its line five
    /// hex numbers).
    log_cu: u64,
    numbers: Option<String>,
    code: Option<u32>,
}

impl Vm {
    fn new(root: &str, kind: Kind, program: &str) -> Vm {
        let mut svm = LiteSVM::new().with_mainnet_features();
        let id = if kind == Kind::Anchor { anchor_id(program) } else { Address::new_unique() };
        svm.add_program(id, &load(root, kind, program)).unwrap();
        let payer = Keypair::new();
        svm.airdrop(&payer.pubkey(), 100_000_000_000).unwrap();
        Vm { svm, id, payer, kind }
    }

    fn call(&mut self, data: Vec<u8>, accounts: Vec<AccountMeta>) -> Outcome {
        let ix = Instruction { program_id: self.id, accounts, data };
        self.svm.expire_blockhash();
        let tx = Transaction::new(&[&self.payer], Message::new(&[ix], Some(&self.payer.pubkey())), self.svm.latest_blockhash());
        let numbers = |logs: &[String]| logs.iter().find(|l| l.starts_with("Program log: 0x")).cloned();
        let log_cu = |logs: &[String]| -> u64 {
            logs.iter()
                .filter_map(|l| l.strip_prefix("Program log: "))
                .map(|m| if m.starts_with("0x") { 100 } else { (m.len() as u64).max(100) })
                .sum()
        };
        match self.svm.send_transaction(tx) {
            Ok(m) => Outcome { ok: true, cu: m.compute_units_consumed, log_cu: log_cu(&m.logs), numbers: numbers(&m.logs), code: None },
            Err(e) => {
                let text = format!("{:?}", e.err);
                let code = text.find("Custom(").map(|at| text[at + 7..].split(')').next().unwrap().parse().unwrap());
                Outcome { ok: false, cu: e.meta.compute_units_consumed, log_cu: log_cu(&e.meta.logs), numbers: numbers(&e.meta.logs), code }
            }
        }
    }

    fn account(&mut self, data: Vec<u8>, owned: bool) -> Address {
        let key = Address::new_unique();
        let owner = if owned { self.id } else { Address::new_unique() };
        let lamports = self.svm.minimum_balance_for_rent_exemption(data.len());
        self.svm.set_account(key, Account { lamports, data, owner, executable: false, rent_epoch: 0 }).unwrap();
        key
    }

    fn data(&self, key: &Address) -> Vec<u8> {
        self.svm.get_account(key).unwrap().data
    }
}

// ------------------------------------------------------------- programs

fn hello(vm: &mut Vm) -> Outcome {
    let data = if vm.kind == Kind::Anchor { disc("global:hello").to_vec() } else { vec![] };
    vm.call(data, vec![])
}

/// A counter account holding `count`, in each implementation's layout.
fn counter_account(vm: &mut Vm, count: u64, owned: bool) -> Address {
    let mut data = Vec::new();
    if vm.kind == Kind::Anchor {
        data.extend_from_slice(&disc("account:Counter"));
    }
    data.extend_from_slice(&count.to_le_bytes());
    vm.account(data, owned)
}

fn increment(vm: &mut Vm, counter: Address, writable: bool) -> Outcome {
    let data = if vm.kind == Kind::Anchor { disc("global:increment").to_vec() } else { vec![] };
    let meta = if writable { AccountMeta::new(counter, false) } else { AccountMeta::new_readonly(counter, false) };
    vm.call(data, vec![meta])
}

fn count(vm: &Vm, counter: &Address) -> u64 {
    let d = vm.data(counter);
    let at = if vm.kind == Kind::Anchor { 8 } else { 0 };
    u64::from_le_bytes(d[at..at + 8].try_into().unwrap())
}

fn pool_account(vm: &mut Vm) -> Address {
    vm.account(vec![0; 24], true)
}

/// tag 0 init(a, b); 1 swap X for Y (a in, b min out); 2 swap Y for X.
fn amm(vm: &mut Vm, pool: Address, tag: u64, a: u64, b: u64) -> Outcome {
    let mut data = Vec::new();
    if vm.kind == Kind::Anchor {
        data.extend_from_slice(&disc(match tag {
            0 => "global:init",
            1 => "global:swap_x_for_y",
            _ => "global:swap_y_for_x",
        }));
        data.extend_from_slice(&a.to_le_bytes());
        data.extend_from_slice(&b.to_le_bytes());
    } else {
        for w in [tag, a, b] {
            data.extend_from_slice(&w.to_le_bytes());
        }
    }
    vm.call(data, vec![AccountMeta::new(pool, false)])
}

fn reserves(vm: &Vm, pool: &Address) -> (u64, u64) {
    let d = vm.data(pool);
    let w = |i: usize| u64::from_le_bytes(d[i..i + 8].try_into().unwrap());
    (w(8), w(16)) // the same offsets in all four layouts
}

// ---------------------------------------------------------- scenarios

/// Everything one implementation does; compared across implementations.
#[derive(Default)]
struct Run {
    hello_cu: u64,
    counter_cu: Vec<u64>,
    swap_cu: Vec<u64>,
    /// The same calls' log syscall units.
    hello_log: u64,
    counter_log: Vec<u64>,
    swap_log: Vec<u64>,
    init_cu: u64,
    /// (scenario, ok, custom code, numeric log, resulting state).
    behaviour: Vec<(String, bool, Option<u32>, Option<String>, String)>,
}

fn record(run: &mut Run, scenario: &str, o: &Outcome, state: String) {
    run.behaviour.push((scenario.to_string(), o.ok, o.code, o.numbers.clone(), state));
}

fn run_all(root: &str, kind: Kind) -> Run {
    let mut run = Run::default();

    let mut vm = Vm::new(root, kind, "hello");
    let o = hello(&mut vm);
    assert!(o.ok, "{kind:?} hello failed");
    run.hello_cu = o.cu;
    run.hello_log = o.log_cu;

    let mut vm = Vm::new(root, kind, "counter");
    let c = counter_account(&mut vm, 0, true);
    for i in 1..=5 {
        let o = increment(&mut vm, c, true);
        record(&mut run, &format!("increment {i}"), &o, count(&vm, &c).to_string());
        run.counter_cu.push(o.cu);
        run.counter_log.push(o.log_cu);
    }
    let c = counter_account(&mut vm, 0, false);
    let o = increment(&mut vm, c, true);
    record(&mut run, "counter not owned", &o, String::new());
    let c = counter_account(&mut vm, 0, true);
    let o = increment(&mut vm, c, false);
    record(&mut run, "counter read-only", &o, String::new());
    let c = counter_account(&mut vm, u64::MAX, true);
    let o = increment(&mut vm, c, true);
    record(&mut run, "counter overflow", &o, count(&vm, &c).to_string());

    let mut vm = Vm::new(root, kind, "amm");
    let p = pool_account(&mut vm);
    let o = amm(&mut vm, p, 1, 10, 0);
    record(&mut run, "swap before init", &o, String::new());
    let o = amm(&mut vm, p, 0, 1_000_000_000_000, 5_000_000_000_000);
    run.init_cu = o.cu;
    record(&mut run, "init", &o, format!("{:?}", reserves(&vm, &p)));
    let o = amm(&mut vm, p, 0, 1, 1);
    record(&mut run, "init twice", &o, format!("{:?}", reserves(&vm, &p)));
    let o = amm(&mut vm, p, 1, 0, 0);
    record(&mut run, "zero swap", &o, format!("{:?}", reserves(&vm, &p)));
    let o = amm(&mut vm, p, 1, 1_000_000, u64::MAX);
    record(&mut run, "slippage", &o, format!("{:?}", reserves(&vm, &p)));
    let mut s: u64 = 42;
    for i in 0..100 {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        let (x, y) = reserves(&vm, &p);
        let tag = 1 + (i % 2);
        let rin = if tag == 1 { x } else { y };
        let o = amm(&mut vm, p, tag, 1 + s % (rin / 10), 0);
        record(&mut run, &format!("swap {i}"), &o, format!("{:?}", reserves(&vm, &p)));
        assert!(o.ok, "{kind:?} swap {i} failed");
        run.swap_cu.push(o.cu);
        run.swap_log.push(o.log_cu);
    }
    run
}

fn mean(v: &[u64]) -> f64 {
    v.iter().sum::<u64>() as f64 / v.len() as f64
}

fn main() {
    let root = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    let rent = LiteSVM::new().with_mainnet_features();
    let runs: Vec<(Kind, Run)> = Kind::ALL.iter().map(|k| (*k, run_all(&root, *k))).collect();

    // Same behaviour: success, the program's numbers, and the resulting
    // state match everywhere; custom error codes match among the three
    // implementations that share one interface (Anchor has its own errors).
    let (_, reference) = &runs[0];
    for (kind, run) in &runs[1..] {
        assert_eq!(run.behaviour.len(), reference.behaviour.len());
        for (a, b) in reference.behaviour.iter().zip(&run.behaviour) {
            assert_eq!((a.1, &a.3, &a.4), (b.1, &b.3, &b.4), "{kind:?} differs from Rattle at {}", a.0);
            if *kind != Kind::Anchor {
                assert_eq!(a.2, b.2, "{kind:?} returns a different error from Rattle at {}", a.0);
            }
        }
    }
    let checked = reference.behaviour.len();
    eprintln!("behaviour: all four implementations agree on {checked} calls");

    let mut json = String::from("{\n  \"programs\": [\n");
    println!("| Program | Implementation | Size (bytes) | Compute units | Deploy rent (SOL) |");
    println!("|---|---|---:|---:|---:|");
    let mut first = true;
    for program in ["hello", "counter", "amm"] {
        for (kind, run) in &runs {
            let size = load(&root, *kind, program).len();
            let cu = match program {
                "hello" => run.hello_cu as f64,
                "counter" => mean(&run.counter_cu),
                _ => mean(&run.swap_cu),
            }
            .round();
            let log_cu = match program {
                "hello" => run.hello_log as f64,
                "counter" => mean(&run.counter_log),
                _ => mean(&run.swap_log),
            }
            .round();
            // ProgramData = 45-byte loader header + the program; the CLI
            // reserves twice the program's length by default.
            let deploy = rent.minimum_balance_for_rent_exemption(45 + size);
            let deploy_2x = rent.minimum_balance_for_rent_exemption(45 + 2 * size);
            let label = match program {
                "counter" => "counter (increment)",
                "amm" => "AMM (swap, mean of 100)",
                _ => "hello",
            };
            println!("| {label} | {} | {size} | {cu:.0} | {:.5} |", kind.name(), deploy as f64 / 1e9);
            if !first {
                json.push_str(",\n");
            }
            first = false;
            json.push_str(&format!(
                "    {{\"program\": \"{program}\", \"implementation\": \"{}\", \"key\": \"{}\", \"size\": {size}, \"cu\": {cu}, \"deploy_lamports\": {deploy}, \"deploy_lamports_cli_2x\": {deploy_2x}, \"log_syscall_cu\": {log_cu}, \"cu_without_log_syscalls\": {}{}}}",
                kind.name(),
                kind.key(),
                cu - log_cu,
                if program == "amm" {
                    format!(", \"init_cu\": {}, \"swap_cu_min\": {}, \"swap_cu_max\": {}", run.init_cu, run.swap_cu.iter().min().unwrap(), run.swap_cu.iter().max().unwrap())
                } else {
                    String::new()
                }
            ));
        }
    }
    json.push_str(&format!("\n  ],\n  \"calls_compared\": {checked}\n}}\n"));
    std::fs::write(format!("{root}/results.json"), json).unwrap();
}
