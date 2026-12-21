//! Compiles the examples with rattlec and runs them in Solana's VM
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
    rattlec::compile_file(&path).unwrap_or_else(|e| panic!("{path}:{e}"))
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

/// The counter, written two ways, passes the same tests: with typed
/// accounts (`counter.rt`) and with raw offsets (`counter_raw.rt`).
macro_rules! counter_tests {
    ($module:ident, $name:expr) => {
        mod $module {
            use super::*;
            use litesvm::types::TransactionResult;
            use solana_account::Account;
            use solana_instruction::AccountMeta;

            struct Setup {
                svm: LiteSVM,
                id: Address,
                payer: Keypair,
                counter: Address,
            }

            fn setup(owner_is_program: bool, data: Vec<u8>) -> Setup {
                let mut svm = LiteSVM::new().with_mainnet_features();
                let id = Address::new_unique();
                svm.add_program(id, &example($name)).unwrap();
                let payer = Keypair::new();
                svm.airdrop(&payer.pubkey(), 1_000_000_000).unwrap();
                let counter = Address::new_unique();
                let owner = if owner_is_program { id } else { Address::new_unique() };
                let account = Account { lamports: 1_000_000_000, data, owner, executable: false, rent_epoch: 0 };
                svm.set_account(counter, account).unwrap();
                Setup { svm, id, payer, counter }
            }

            fn call(s: &mut Setup, writable: bool) -> TransactionResult {
                let meta = if writable { AccountMeta::new(s.counter, false) } else { AccountMeta::new_readonly(s.counter, false) };
                let ix = Instruction { program_id: s.id, accounts: vec![meta], data: vec![] };
                s.svm.expire_blockhash();
                let tx = Transaction::new(&[&s.payer], Message::new(&[ix], Some(&s.payer.pubkey())), s.svm.latest_blockhash());
                s.svm.send_transaction(tx)
            }

            fn count(s: &Setup) -> u64 {
                let data = s.svm.get_account(&s.counter).unwrap().data;
                u64::from_le_bytes(data[..8].try_into().unwrap())
            }

            #[test]
            fn counts_up() {
                let mut s = setup(true, vec![0; 8]);
                for n in 1..=5 {
                    let meta = call(&mut s, true).unwrap_or_else(|e| panic!("{:?} {:#?}", e.err, e.meta.logs));
                    assert_eq!(count(&s), n);
                    assert!(meta.logs.iter().any(|l| l.contains(&format!("{n:#x}"))), "{:#?}", meta.logs);
                }
            }

            #[test]
            fn keeps_the_rest_of_the_data() {
                let mut data = vec![7u8; 40];
                data[..8].copy_from_slice(&41u64.to_le_bytes());
                let mut s = setup(true, data);
                call(&mut s, true).unwrap();
                let after = s.svm.get_account(&s.counter).unwrap().data;
                assert_eq!(u64::from_le_bytes(after[..8].try_into().unwrap()), 42);
                assert!(after[8..].iter().all(|b| *b == 7));
            }

            #[test]
            fn refuses_an_account_it_does_not_own() {
                let mut s = setup(false, vec![0; 8]);
                let err = call(&mut s, true).unwrap_err();
                assert!(format!("{:?}", err.err).contains("Custom(3)"), "{:?}", err.err);
                assert_eq!(count(&s), 0);
            }

            #[test]
            fn refuses_a_read_only_account() {
                let mut s = setup(true, vec![0; 8]);
                let err = call(&mut s, false).unwrap_err();
                assert!(format!("{:?}", err.err).contains("Custom(2)"), "{:?}", err.err);
            }

            #[test]
            fn refuses_data_too_small() {
                let mut s = setup(true, vec![0; 7]);
                let err = call(&mut s, true).unwrap_err();
                assert!(format!("{:?}", err.err).contains("Custom(4)"), "{:?}", err.err);
            }

            #[test]
            fn aborts_on_overflow_and_writes_nothing() {
                let mut s = setup(true, u64::MAX.to_le_bytes().to_vec());
                let err = call(&mut s, true).unwrap_err();
                assert!(err.meta.logs.iter().any(|l| l.contains("attempt to add with overflow")), "{:#?}", err.meta.logs);
                assert_eq!(count(&s), u64::MAX);
            }
        }
    };
}

counter_tests!(counter, "counter");
counter_tests!(counter_raw, "counter_raw");

mod amm {
    use super::*;
    use solana_account::Account;
    use solana_instruction::AccountMeta;

    /// The reference: the same formula in 128-bit Rust.
    fn amount_out(amount_in: u64, reserve_in: u64, reserve_out: u64) -> u64 {
        let fee = amount_in / 1000 * 3 + (amount_in % 1000) * 3 / 1000;
        let dx = (amount_in - fee) as u128;
        (reserve_out as u128 * dx / (reserve_in as u128 + dx)) as u64
    }

    struct Pool {
        svm: LiteSVM,
        id: Address,
        payer: Keypair,
        pool: Address,
    }

    fn pool(owned: bool) -> Pool {
        let mut svm = LiteSVM::new().with_mainnet_features();
        let id = Address::new_unique();
        svm.add_program(id, &example("amm")).unwrap();
        let payer = Keypair::new();
        svm.airdrop(&payer.pubkey(), 10_000_000_000).unwrap();
        let pool = Address::new_unique();
        let owner = if owned { id } else { Address::new_unique() };
        svm.set_account(pool, Account { lamports: 1_000_000_000, data: vec![0; 24], owner, executable: false, rent_epoch: 0 }).unwrap();
        Pool { svm, id, payer, pool }
    }

    fn send(p: &mut Pool, tag: u64, a: u64, b: u64) -> Result<Vec<String>, (String, Vec<String>)> {
        let mut data = tag.to_le_bytes().to_vec();
        data.extend_from_slice(&a.to_le_bytes());
        data.extend_from_slice(&b.to_le_bytes());
        let ix = Instruction { program_id: p.id, accounts: vec![AccountMeta::new(p.pool, false)], data };
        p.svm.expire_blockhash();
        let tx = Transaction::new(&[&p.payer], Message::new(&[ix], Some(&p.payer.pubkey())), p.svm.latest_blockhash());
        p.svm.send_transaction(tx).map(|m| m.logs).map_err(|e| (format!("{:?}", e.err), e.meta.logs))
    }

    fn reserves(p: &Pool) -> (u64, u64) {
        let d = p.svm.get_account(&p.pool).unwrap().data;
        let word = |i: usize| u64::from_le_bytes(d[i..i + 8].try_into().unwrap());
        (word(8), word(16))
    }

    #[test]
    fn swaps_match_the_formula_and_k_never_falls() {
        let mut p = pool(true);
        let (mut x, mut y) = (1_000_000_000_000u64, 5_000_000_000_000u64);
        send(&mut p, 0, x, y).unwrap();
        assert_eq!(reserves(&p), (x, y));
        let mut s: u64 = 42;
        for i in 0..300 {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            let x_for_y = i % 2 == 0;
            let (rin, rout) = if x_for_y { (x, y) } else { (y, x) };
            let amount = 1 + s % (rin / 10);
            let want = amount_out(amount, rin, rout);
            let logs = send(&mut p, if x_for_y { 1 } else { 2 }, amount, want)
                .unwrap_or_else(|(e, l)| panic!("swap {i}: {e} {l:#?}"));
            assert!(logs.iter().any(|l| l.contains(&format!("{want:#x}"))));
            let k_before = x as u128 * y as u128;
            if x_for_y { x += amount; y -= want } else { y += amount; x -= want }
            assert_eq!(reserves(&p), (x, y), "swap {i}");
            assert!(x as u128 * y as u128 >= k_before, "k fell at swap {i}");
        }
    }

    #[test]
    fn mul_div_is_exact_at_the_edges() {
        // Huge reserves push a · b far past 64 bits.
        let mut p = pool(true);
        let (x, y) = (u64::MAX / 4, u64::MAX / 3);
        send(&mut p, 0, x, y).unwrap();
        let amount = u64::MAX / 8;
        let want = amount_out(amount, x, y);
        send(&mut p, 1, amount, want).unwrap();
        assert_eq!(reserves(&p), (x + amount, y - want));
    }

    #[test]
    fn slippage_protects_the_trader() {
        let mut p = pool(true);
        send(&mut p, 0, 1_000_000, 1_000_000).unwrap();
        let want = amount_out(1000, 1_000_000, 1_000_000);
        let (err, _) = send(&mut p, 1, 1000, want + 1).unwrap_err();
        assert!(err.contains("Custom(5)"), "{err}");
        assert_eq!(reserves(&p), (1_000_000, 1_000_000));
    }

    #[test]
    fn refuses_what_it_should() {
        let mut p = pool(true);
        assert!(send(&mut p, 1, 10, 0).unwrap_err().0.contains("Custom(4)"), "swap before init");
        assert!(send(&mut p, 0, 0, 5).unwrap_err().0.contains("Custom(6)"), "empty reserve");
        send(&mut p, 0, 1000, 1000).unwrap();
        assert!(send(&mut p, 0, 1, 1).unwrap_err().0.contains("Custom(3)"), "init twice");
        assert!(send(&mut p, 1, 0, 0).unwrap_err().0.contains("Custom(6)"), "zero swap");
        assert!(send(&mut p, 9, 1, 1).unwrap_err().0.contains("Custom(1)"), "unknown tag");
        let mut q = pool(false);
        assert!(send(&mut q, 0, 1, 1).unwrap_err().0.contains("Custom(2)"), "not owned");
    }
}

#[test]
fn reads_the_clock() {
    let program = example("clock");
    let mut svm = LiteSVM::new().with_mainnet_features();
    let mut clock = svm.get_sysvar::<solana_clock::Clock>();
    clock.slot = 123_456;
    svm.set_sysvar(&clock);
    let id = Address::new_unique();
    svm.add_program(id, &program).unwrap();
    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), 1_000_000_000).unwrap();
    let ix = Instruction { program_id: id, accounts: vec![], data: vec![] };
    let tx = Transaction::new(&[&payer], Message::new(&[ix], Some(&payer.pubkey())), svm.latest_blockhash());
    let logs = svm.send_transaction(tx).map(|m| m.logs).map_err(|e| e.meta.logs).unwrap();
    assert!(logs.iter().any(|l| l == "Program log: 0x1e240, 0x0, 0x0, 0x0, 0x0"), "{logs:#?}");
}

#[test]
fn struct_fields_hold_references() {
    let src = "use sol::*;
#[repr(C)]
struct Inner { a: u64, b: u8 }
#[repr(C)]
struct Outer { flag: u8, inner: &mut Inner, other: &Inner }
fn entrypoint() -> u64 {
    let i = Inner::at(0x3_0000_0100);
    i.a = 41;
    let o = Outer::at(0x3_0000_0000);
    o.inner = i;
    o.other = Inner::at(0x3_0000_0100);
    o.inner.a += 1;
    log_u64(o.inner.a, o.other.a, Outer::SIZE, 0, 0);
    o.other.a - 42
}";
    for optimize in [true, false] {
        let out = rattlec::compile_with(src, rattlec::Options { optimize }).unwrap();
        let r = run(&rattlec::elf::write(&out), &[]);
        assert!(r.ok, "{}", r.err);
        assert!(r.logs.iter().any(|l| l == "Program log: 0x2a, 0x2a, 0x18, 0x0, 0x0"), "{:?}", r.logs);
    }
}

/// `enum`, `#[error] enum` and `match` in the VM: values, ranges, guards,
/// bindings, `|`, enums in modules and struct fields.
#[test]
fn enums_and_match() {
    let src = r#"use sol::log_u64;

enum Side { Bid, Ask = 4, Both }

#[error]
enum E { TooBig, TooSmall = 6010, Odd }

mod shapes {
    pub enum Shape { Dot, Line, Square }
    pub fn corners(s: Shape) -> u64 {
        match s {
            Shape::Dot | Shape::Line => 0,
            Shape::Square => 4,
        }
    }
}

#[repr(C)]
struct Order { side: Side, qty: u64 }

fn classify(n: u64) -> u64 {
    match n {
        0 => 100,
        1 | 2 | 3 => 200,
        4..=9 => 300,
        10..20 => 400,
        x if x % 2 == 0 => x * 2,
        _ => 1,
    }
}

fn check(n: u64) -> u64 {
    match n {
        n if n > 1000 => E::TooBig,
        n if n < 10 => E::TooSmall,
        n if n % 2 == 1 => E::Odd,
        _ => 0,
    }
}

#[entrypoint]
fn entrypoint(input: u64) -> u64 {
    let o = Order::at(0x300000000);
    o.side = Side::Both;
    let s: Side = o.side;
    let w = match s { Side::Bid => 1, Side::Ask => 2, Side::Both => 3 };
    log_u64(Side::Bid, Side::Ask, Side::Both, w, shapes::corners(shapes::Shape::Square));
    log_u64(classify(0), classify(3), classify(7), classify(15), classify(44));
    log_u64(classify(45), check(5000), check(3), check(13), check(14));
    let b = match w > 2 { true => 7, false => 8 };
    match b {
        7 => { log_u64(b, 0, 0, 0, 0); }
        _ => {}
    }
    E::Odd
}
"#;
    for optimize in [true, false] {
        let out = rattlec::compile_with(src, rattlec::Options { optimize }).unwrap_or_else(|e| panic!("{e}"));
        let r = run(&rattlec::elf::write(&out), &[]);
        assert!(r.err.contains("Custom(6011)"), "{}", r.err);
        let logs: Vec<&str> = r.logs.iter().filter_map(|l| l.strip_prefix("Program log: ")).collect();
        assert_eq!(logs, ["0x0, 0x4, 0x5, 0x3, 0x4", "0x64, 0xc8, 0x12c, 0x190, 0x58", "0x1, 0x1770, 0x177a, 0x177b, 0x0", "0x7, 0x0, 0x0, 0x0, 0x0"], "optimize: {optimize}");
    }
}

/// `for` over ranges in the VM: a bare bound taking the other's type, an
/// inclusive range ending at `u8::MAX`, `continue`, `break`, `_`, empty and
/// one-value ranges, nesting.
#[test]
fn for_loops() {
    let src = r#"use sol::{log_u64, store_u8};

#[repr(C)]
struct Grid { cells: [u8; 16] }

fn entrypoint() -> u64 {
    // Sum, with a typed end and a bare start.
    let n: u32 = 10;
    let mut sum: u32 = 0;
    for i in 0..n {
        sum += i;
    }
    // An inclusive range to the type's largest value: no overflow.
    let mut count: u64 = 0;
    let mut last: u8 = 0;
    for b in 250u8..=255 {
        count += 1;
        last = b;
    }
    // continue and break, a `_` loop, an empty range, nested loops.
    let mut odd: u64 = 0;
    for i in 0..100 {
        if i % 2 == 0 { continue; }
        if i > 9 { break; }
        odd += i;
    }
    let mut times: u64 = 0;
    for _ in 5..5 { times += 100; }
    for _ in 7..=7 { times += 1; }
    let g = Grid::at(0x3_0000_0000);
    for r in 0..4 {
        for c in 0..4 {
            store_u8(0x3_0000_0000 + r * 4 + c, (r * 10 + c) as u8);
        }
    }
    log_u64(sum as u64, count, last as u64, odd, times);
    log_u64(g.cells[0] as u64, g.cells[5] as u64, g.cells[15] as u64, 0, 0);
    0
}
"#;
    for optimize in [true, false] {
        let out = rattlec::compile_with(src, rattlec::Options { optimize }).unwrap_or_else(|e| panic!("{e}"));
        let r = run(&rattlec::elf::write(&out), &[]);
        assert!(r.ok, "{}", r.err);
        let logs: Vec<&str> = r.logs.iter().filter_map(|l| l.strip_prefix("Program log: ")).collect();
        assert_eq!(logs, ["0x2d, 0x6, 0xff, 0x19, 0x1", "0x0, 0xb, 0x21, 0x0, 0x0"], "optimize: {optimize}");
    }
}

/// `[T; N]` struct fields of every integer type, `bool` and an enum: element
/// reads and writes, compound assignment, `len()`, layout, and the bounds
/// check.
#[test]
fn array_fields() {
    let src = r#"use sol::log_u64;

enum Level { Low, High }

#[repr(C)]
struct Book {
    count: u8,
    prices: [u64; 4],
    small: [u16; 3],
    flags: [bool; 2],
    big: [u128; 2],
    tag: [u8; 4],
    levels: [Level; 2],
}

fn total(b: &Book) -> u64 {
    let mut sum = 0;
    for i in 0..b.prices.len() {
        sum += b.prices[i];
    }
    sum
}

fn entrypoint() -> u64 {
    let b = Book::at(0x3_0000_0000);
    for i in 0..4 {
        b.prices[i] = (i as u64 + 1) * 100;
    }
    b.prices[2] += 5;
    b.small[1] = 65535;
    b.small[0] = 7;
    b.small[0] *= 3;
    b.flags[1] = true;
    b.big[1] = 1 << 100;
    b.big[0] = b.big[1] >> 99;
    b.tag[3] = 0xab;
    b.tag[0] += 1;
    b.levels[1] = Level::High;
    log_u64(total(b), b.small[0] as u64, b.small[1] as u64, b.flags[0] as u64, b.flags[1] as u64);
    log_u64(b.big[0] as u64, (b.big[1] >> 64) as u64, b.tag[3] as u64, b.tag[0] as u64, b.levels[1]);
    log_u64(Book::SIZE, b.small.len(), b.tag.len(), 0, 0);
    // Out of bounds aborts.
    let i = b.count as u64 + 4;
    b.prices[i]
}
"#;
    for optimize in [true, false] {
        let out = rattlec::compile_with(src, rattlec::Options { optimize }).unwrap_or_else(|e| panic!("{e}"));
        let r = run(&rattlec::elf::write(&out), &[]);
        assert!(!r.ok);
        let logs: Vec<&str> = r.logs.iter().filter_map(|l| l.strip_prefix("Program log: ")).collect();
        assert_eq!(logs[..3], ["0x3ed, 0x15, 0xffff, 0x0, 0x1", "0x2, 0x1000000000, 0xab, 0x1, 0x1", "0x68, 0x3, 0x4, 0x0, 0x0"], "optimize: {optimize}");
        assert!(logs[3].contains("index out of bounds"), "{logs:?}");
    }
}

/// Importing sideways through a parent directory must produce identical
/// ELF bytes on different build machines, including the panic locations.
#[test]
fn sibling_module_paths_are_portable() {
    let root = "#[path = \"../shared/mod.rt\"] mod shared;\nfn entrypoint() -> u64 { shared::run(sol::load_u64(0x3_0000_0000)) }";
    let module = "mod math; pub fn run(x: u64) -> u64 { math::divide(x) }";
    let math = "pub fn divide(x: u64) -> u64 {\n    10 / x\n}";
    for optimize in [true, false] {
        let mut previous = None;
        for (path, prefix) in [
            ("/build/checkout/src/main.rt", "/build/checkout/shared/"),
            ("/other/tree/./src/main.rt", "/other/tree/shared/"),
            ("./src/main.rt", "shared/"),
            ("main.rt", "../shared/"),
        ] {
            let mut read = |name: &str| match name.strip_prefix(prefix)? {
                "mod.rt" => Some(module.to_string()),
                "math.rt" => Some(math.to_string()),
                _ => None,
            };
            let out = rattlec::compile_files(path, root, &mut read, rattlec::Options { optimize }).unwrap();
            let so = rattlec::elf::write(&out);
            assert!(!so.windows(7).any(|w| w == b"/build/" || w == b"/other/"));
            if let Some(prev) = previous.replace(so.clone()) {
                assert!(so == prev, "bytes depend on the build directory for {path}");
            }
            let log = run(&so, &[]).logs.join("\n");
            assert!(log.contains("panicked at ../shared/math.rt:2:"), "{log}");
            let text = rattlec::annotate_files(path, root, &mut read, &log).unwrap();
            assert!(text.contains("shared::math::divide") && text.contains("|     10 / x"), "{text}");
        }
    }
}

/// A panic in a module's file names the file (relative to the root, never
/// a full path), and `annotate` turns the VM's log into source lines and
/// error names.
#[test]
fn annotate_explains_a_real_log() {
    let root = "use sol::*;\nmod lib;\n\n#[error]\nenum E { Broke }\n\nfn entrypoint() -> u64 {\n    let x = load_u64(0x3_0000_0000);\n    if x == 1 {\n        return E::Broke;\n    }\n    lib::halve(x)\n}\n";
    let lib = "pub fn halve(x: u64) -> u64 {\n    10 / x\n}\n";
    let mut read = |name: &str| (name == "/abs/dir/lib.rt").then(|| lib.to_string());
    for optimize in [true, false] {
        let out = rattlec::compile_files("/abs/dir/main.rt", root, &mut read, rattlec::Options { optimize }).unwrap();
        let so = rattlec::elf::write(&out);
        assert!(!so.windows(5).any(|w| w == b"/abs/"), "a full path in the program");
        let r = run(&so, &[]);
        let log = r.logs.join("\n") + "\n" + &r.err;
        assert!(log.contains("panicked at lib.rt:2:"), "{log}");
        let text = rattlec::annotate_files("/abs/dir/main.rt", root, &mut read, &log).unwrap();
        assert!(text.contains(", in `lib::halve`") && text.contains("|     10 / x"), "{text}");
    }
    let text = rattlec::annotate_files("/abs/dir/main.rt", root, &mut read, "Program X failed: custom program error: 0x1770\nProgram X failed: Access violation reading 8 bytes at address 0x400000010 (in input region)\n").unwrap();
    assert!(text.contains("error 6000: Broke"), "{text}");
    assert!(text.contains("is in the input"), "{text}");
}

/// `sol::rent_minimum(len)` reads the rent sysvar and gives what the
/// runtime's `minimum_balance` gives, for any length.
#[test]
fn rent_minimum_matches_the_runtime() {
    let lens = [0u64, 1, 24, 82, 165, 1000, 10_240, 10_000_000];
    let mut src = String::from("use sol::*;\nfn entrypoint() -> u64 {\n    log_u64(rent_lamports_per_byte_year(), rent_exemption_threshold_bits(), 0, 0, 0);\n");
    for l in lens {
        src += &format!("    log_u64({l}, rent_minimum({l}), 0, 0, 0);\n");
    }
    src += "    0\n}\n";
    let svm = LiteSVM::new().with_mainnet_features();
    for optimize in [true, false] {
        let out = rattlec::compile_with(&src, rattlec::Options { optimize }).unwrap_or_else(|e| panic!("{e}"));
        let r = run(&rattlec::elf::write(&out), &[]);
        assert!(r.ok, "{}", r.err);
        let logs: Vec<&str> = r.logs.iter().filter_map(|l| l.strip_prefix("Program log: ")).collect();
        println!("{}", logs[0]);
        for (i, l) in lens.iter().enumerate() {
            let want = svm.minimum_balance_for_rent_exemption(*l as usize);
            assert_eq!(logs[i + 1], format!("{l:#x}, {want:#x}, 0x0, 0x0, 0x0"), "len {l}");
        }
    }
}

/// `sol::sha256` hashes a `&str` or `&[u8]` with the runtime's
/// `sol_sha256`; the digests match an independent implementation.
#[test]
fn sha256_matches() {
    let src = r#"use sol::*;
#[repr(C)]
struct Buf { data: [u8; 100] }
fn entrypoint() -> u64 {
    sha256("abc", 0x3_0000_1000);
    let b = Buf::at(0x3_0000_0000);
    for i in 0..100 {
        b.data[i] = (i * 7) as u8;
    }
    sha256(b.data, 0x3_0000_1020);
    sha256("", 0x3_0000_1040);
    for k in 0..3 {
        let at = 0x3_0000_1000 + k * 32;
        log_u64(load_u64(at), load_u64(at + 8), load_u64(at + 16), load_u64(at + 24), k);
    }
    0
}"#;
    let data: Vec<u8> = (0..100u32).map(|i| (i * 7) as u8).collect();
    let want: Vec<String> = [b"abc".to_vec(), data, vec![]]
        .iter()
        .enumerate()
        .map(|(k, d)| {
            let h = rattlec::sha256::digest(d);
            let w = |i: usize| u64::from_le_bytes(h[8 * i..8 * i + 8].try_into().unwrap());
            format!("{:#x}, {:#x}, {:#x}, {:#x}, {k:#x}", w(0), w(1), w(2), w(3))
        })
        .collect();
    for optimize in [true, false] {
        let out = rattlec::compile_with(src, rattlec::Options { optimize }).unwrap_or_else(|e| panic!("{e}"));
        let r = run(&rattlec::elf::write(&out), &[]);
        assert!(r.ok, "{}", r.err);
        let logs: Vec<&str> = r.logs.iter().filter_map(|l| l.strip_prefix("Program log: ")).collect();
        assert_eq!(logs, want, "optimize: {optimize}");
    }
    let program = rattlec::parse_program(src).unwrap();
    let o = rattlec::interp::run(&program, rattlec::interp::Config::default());
    assert_eq!(o.logs, want);
}

/// `place op= value` runs as Rust runs it on integers: `value` first,
/// then the place's index, each once. The index here counts its calls in
/// memory, so evaluating it twice would write the wrong element.
#[test]
fn compound_assignment_evaluates_each_operand_once() {
    let src = r#"
use sol::*;

#[repr(C)]
struct Counts { calls: u64, cells: [u64; 4] }

fn bump(c: &mut Counts) -> u64 {
    let n = c.calls;
    c.calls = n + 1;
    log_u64(1, n, 0, 0, 0);
    n
}

fn ten() -> u64 {
    log_u64(2, 0, 0, 0, 0);
    10
}

fn entrypoint(input: u64) -> u64 {
    let c = Counts::at(0x3_0000_0000);
    let mut a = [0u64; 4];
    a[bump(c)] += 10;
    c.cells[bump(c)] += ten();
    Counts::at(0x3_0000_0000 + bump(c) * 0).calls += 5;
    log_u64(a[0], a[1], c.cells[1], c.cells[2], c.calls);
    0
}
"#;
    let elf = rattlec::compile(src).unwrap();
    let r = run(&elf, &[]);
    assert!(r.ok, "{}", r.err);
    let logs: Vec<&str> = r.logs.iter().map(|s| s.as_str()).filter(|l| l.starts_with("Program log: 0x")).collect();
    // bump (call 0) writes a[0]; ten before bump (call 1), which picks
    // cells[1]; bump (call 2) then the field read, so 3 + 5.
    assert_eq!(logs, ["Program log: 0x1, 0x0, 0x0, 0x0, 0x0", "Program log: 0x2, 0x0, 0x0, 0x0, 0x0", "Program log: 0x1, 0x1, 0x0, 0x0, 0x0", "Program log: 0x1, 0x2, 0x0, 0x0, 0x0", "Program log: 0xa, 0x0, 0xa, 0x0, 0x8"]);
}

/// 0.5.0's address-taken rule: a frame whose address goes out (a local
/// array indexed and filled by a loop, a call's arguments past the fifth
/// word, the rent and clock sysvars and `sha256` read into the frame) keeps
/// its other locals in registers and its known slots across calls. The
/// same results with the optimizer on and off.
#[test]
fn a_frame_with_pointers_into_it() {
    let src = r#"use sol::*;

fn mix(a: u64, b: u64, c: u64, d: u64, e: u64, f: u64, g: u64) -> u64 {
    a + 2 * b + 3 * c + 4 * d + 5 * e + 6 * f + 7 * g
}

fn entrypoint() -> u64 {
    let mut big = [7u64; 12];
    let mut wide = [1u128; 3];
    let mut n: u64 = 0;
    let mut k: u64 = 0;
    let fixed: u64 = 99;
    while k < 12 {
        big[k] = big[k] + k * k;
        n += big[(k * 5) % 12];
        k += 1;
    }
    wide[2] = wide[1] + (n as u128) * 1_000_000_000_000;
    let m = mix(n, k, big[3], big[11], fixed, n + 1, k + 1);
    let year = rent_lamports_per_byte_year();
    let s = slot();
    store_u64(0x3_0000_0000, 0);
    sha256(b"rattle", 0x3_0000_0100);
    let h = load_u64(0x3_0000_0100);
    let mut t: u64 = 0;
    for x in big { t += x; }
    log_u64(n, k, m, t, fixed);
    log_u64(big[0], big[11], (wide[2] >> 40) as u64, wide[0] as u64, year);
    log_u64(s, h, n + k + fixed, 0, 0);
    0
}
"#;
    let mut seen = Vec::new();
    for optimize in [true, false] {
        let out = rattlec::compile_with(src, rattlec::Options { optimize }).unwrap_or_else(|e| panic!("{e}"));
        let r = run(&rattlec::elf::write(&out), &[]);
        assert!(r.ok, "{}", r.err);
        let logs: Vec<String> = r.logs.iter().filter_map(|l| l.strip_prefix("Program log: ")).map(str::to_string).collect();
        seen.push(logs);
    }
    assert_eq!(seen[0], seen[1]);
    // n: the sum over k of big[5k mod 12] as it stands then.
    let mut big = [7u64; 12];
    let mut n = 0u64;
    for k in 0..12u64 {
        big[k as usize] += k * k;
        n += big[((k * 5) % 12) as usize];
    }
    let m = n + 2 * 12 + 3 * big[3] + 4 * big[11] + 5 * 99 + 6 * (n + 1) + 7 * 13;
    let t: u64 = big.iter().sum();
    assert_eq!(seen[0][0], format!("{:#x}, 0xc, {:#x}, {:#x}, 0x63", n, m, t));
    let w = (1u128 + n as u128 * 1_000_000_000_000) >> 40;
    assert!(seen[0][1].starts_with(&format!("0x7, {:#x}, {:#x}, 0x1, ", big[11], w as u64)), "{}", seen[0][1]);
}

/// Audit of 482d38e, R3: the bytes each syscall given a frame address
/// reaches (the code generator checks they fit the region it made) are
/// the runtime's own sizes.
#[test]
fn frame_syscalls_reach_what_their_regions_hold() {
    let size = |n: &str| rattlec::codegen::FRAME_SYSCALLS.iter().find(|s| s.0 == n).unwrap().1 as usize;
    assert_eq!(size("sol_get_clock_sysvar"), std::mem::size_of::<solana_clock::Clock>());
    assert_eq!(size("sol_get_rent_sysvar"), std::mem::size_of::<solana_rent::Rent>());
    // One slice for sol_sha256: a 64-bit address and a 64-bit length.
    assert_eq!(size("sol_sha256"), 16);
}
