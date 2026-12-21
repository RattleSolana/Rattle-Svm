//! Generic functions (0.5.0): type and const parameters, inferred from
//! the arguments or written (`f::<u64>`), `T::SIZE` and `T::MAX`, structs
//! and integers for `T`, and generic functions across modules. Each
//! program runs in the VM and the interpreter (which must agree), with the
//! optimizer on, then in the VM with it off, which must log the same.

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
    assert_eq!(unoptimized(src, &[]), logs, "with the optimizer off");
    logs
}

/// The program's logs in the VM, compiled without the optimizer.
fn unoptimized(src: &str, data: &[u8]) -> Vec<String> {
    let out = rattlec::compile_with(src, rattlec::Options { optimize: false }).unwrap_or_else(|e| panic!("{e}"));
    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_from_array(PROGRAM_ID);
    svm.add_program(id, &rattlec::elf::write(&out)).expect("the VM accepts the program");
    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), 1_000_000_000).unwrap();
    let ix = Instruction { program_id: id, accounts: vec![], data: data.to_vec() };
    let tx = Transaction::new(&[&payer], Message::new(&[ix], Some(&payer.pubkey())), svm.latest_blockhash());
    let logs = match svm.send_transaction(tx) {
        Ok(meta) => meta.logs,
        Err(failed) => failed.meta.logs,
    };
    logs.iter().filter_map(|l| l.strip_prefix("Program log: ").map(str::to_string)).collect()
}

#[test]
fn account_discriminators_are_const_arguments() {
    let src = r#"
#[repr(C)]
struct Position { value: u64 }
const TAG: u64 = Position::DISCRIMINATOR;
fn pass<const V: usize>() -> u64 { V }
fn entrypoint() -> u64 {
    sol::log_u64(pass::<TAG>(), TAG, Position::DISCRIMINATOR, 0, 0);
    0
}
"#;
    let tag = rattlec::accounts::discriminator("Position");
    let expected = format!("{tag:#x}, {tag:#x}, {tag:#x}, 0x0, 0x0");
    let actual = logs(src);
    assert!(actual.iter().any(|line| line.ends_with(&expected)), "{actual:?}");
}

#[test]
fn inferred_and_written() {
    let src = "use sol::*;
#[repr(C)]
struct Pt { x: u64, y: u64 }
fn largest<T>(xs: &[T]) -> T {
    let mut best = xs[0];
    let mut i = 1;
    while i < xs.len() {
        if xs[i] > best {
            best = xs[i];
        }
        i += 1;
    }
    best
}
fn total<const N: usize>(xs: &[u64; N]) -> u64 {
    let mut s = 0;
    let mut i = 0;
    while i < N {
        s += xs[i];
        i += 1;
    }
    s
}
fn swap<T, U>(a: T, b: U) -> (U, T) {
    (b, a)
}
fn size<T>() -> u64 {
    T::SIZE
}
fn top<T>() -> T {
    T::MAX
}
fn pick<T>(c: bool, a: T, b: T) -> T {
    if c { a } else { b }
}
fn spread<T>(p: &T) -> u64 {
    p.y - p.x
}
fn entrypoint() -> u64 {
    store_u64(0x3_0000_0000, 3);
    store_u64(0x3_0000_0008, 9);
    store_u64(0x3_0000_0010, 4);
    store_u8(0x3_0000_0100, 7);
    store_u8(0x3_0000_0101, 2);
    store_u8(0x3_0000_0102, 200);
    let a = u64::slice_at(0x3_0000_0000, 3);
    let b = u8::slice_at(0x3_0000_0100, 3);
    log_u64(largest(a), largest(b) as u64, total::<3>(a), size::<Pt>(), size::<u32>());
    let t = swap(5u8, 6u64);
    let p = Pt { x: 4, y: 10 };
    let q: Pt = pick(false, p, Pt { x: 1, y: 2 });
    log_u64(top::<u16>() as u64, pick(false, 1u32, 2u32) as u64, spread(&p), q.y, t.0 * 10 + t.1 as u64);
    log_u64(largest::<u64>(a), total::<3>(a), pick(true, 7, 8), size::<bool>(), top::<i8>() as u64);
    0
}
";
    assert_eq!(logs(src), ["0x9, 0xc8, 0x10, 0x10, 0x4", "0xffff, 0x2, 0x6, 0x2, 0x41", "0x9, 0x10, 0x7, 0x1, 0x7f"]);
}

/// `T` told from a block: its tail, with the block's own `let`s known.
#[test]
fn told_through_blocks() {
    let src = "use sol::*;
fn big<T>(a: T, b: T) -> T {
    if a > b { a } else { b }
}
fn entrypoint() -> u64 {
    let m = big({ let g: i32 = -1; g }, { let g: i32 = -5; g });
    let n = big({ let x = 250u8; let y = x; y }, 3);
    log_u64((m + 10) as u64, n as u64, big({ let s: i64 = -7; s }, -9) as u64, 0, 0);
    0
}
";
    assert_eq!(logs(src), ["0x9, 0xfa, 0xfffffffffffffff9, 0x0, 0x0"]);
}

#[test]
fn generic_functions_in_modules() {
    let src = "use sol::*;
mod util {
    pub fn first<T>(xs: &[T]) -> T {
        xs[0]
    }
    pub fn twice<T>(x: T) -> T {
        x + x
    }
    pub fn both<T>(xs: &[T]) -> T {
        twice(first(xs))
    }
}
fn entrypoint() -> u64 {
    store_u64(0x3_0000_0000, 21);
    store_u8(0x3_0000_0100, 100);
    let a = u64::slice_at(0x3_0000_0000, 2);
    let b = u8::slice_at(0x3_0000_0100, 2);
    log_u64(util::first(a), util::both(a), util::both(b) as u64, util::twice::<u32>(4) as u64, 0);
    0
}
";
    assert_eq!(logs(src), ["0x15, 0x2a, 0xc8, 0x8, 0x0"]);
}

/// `&[T; N]` with `N` a const parameter: the slice's length is checked to
/// be N when the instance starts.
#[test]
fn a_const_length_is_checked() {
    let src = "use sol::*;
fn sum<T, const N: usize>(xs: &[T; N]) -> T {
    let mut s = xs[0];
    let mut i = 1;
    while i < N {
        s += xs[i];
        i += 1;
    }
    s
}
fn entrypoint() -> u64 {
    store_u32(0x3_0000_0000, 5);
    store_u32(0x3_0000_0004, 6);
    store_u32(0x3_0000_0008, 7);
    let a = u32::slice_at(0x3_0000_0000, 3);
    log_u64(sum::<u32, 3>(a) as u64, 0, 0, 0, 0);
    log_u64(sum::<u32, 2>(a) as u64, 0, 0, 0, 0);
    0
}
";
    let (logs, ending) = run(src, &[]);
    assert_eq!(logs[0], "0x12, 0x0, 0x0, 0x0, 0x0");
    assert!(matches!(&ending, Ending::Panic(m) if m.contains("`xs` is a `&[T; N]` but has another length")), "{ending:?}");
}
