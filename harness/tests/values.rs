//! Struct values (0.5.0): literals, copies, fields, nesting, `zeroed`,
//! passing and returning them, copies in and out of memory through `*`,
//! and that a copy never aliases its source. Each program runs in the VM
//! and the interpreter (which must agree), with the optimizer on, then in
//! the VM with it off, which must log the same.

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

const TYPES: &str = "use sol::*;

#[repr(C)]
struct Point { x: u64, y: u64 }

#[repr(C)]
struct Mixed { a: u8, b: u32, c: u16, d: u128, e: bool, f: i8 }

#[repr(C)]
struct Line { from: Point, to: Point, tag: u16 }

#[repr(C)]
struct Big { key: [u8; 32], n: u64, l: Line, m: Mixed }
";

#[test]
fn literals_copies_and_fields() {
    let src = format!("{TYPES}
fn entrypoint() -> u64 {{
    let p = Point {{ x: 1, y: 2 }};
    let mut q = p;
    q.x = 10;
    q.y += p.y * 5;
    let m = Mixed {{ a: 200, b: 70000, c: 65535, d: 1u128 << 100, e: true, f: -3 }};
    let mut n = m;
    n.f -= 1;
    n.d += 7;
    log_u64(p.x, p.y, q.x, q.y, 0);
    log_u64(m.a as u64, m.b as u64, m.c as u64, (m.d >> 64) as u64, m.e as u64);
    log_u64((n.f + 10) as u64, (n.d & 0xff) as u64, (n.d >> 100) as u64, m.f as u64 & 0xff, 0);
    0
}}");
    assert_eq!(logs(&src), [
        "0x1, 0x2, 0xa, 0xc, 0x0",
        "0xc8, 0x11170, 0xffff, 0x1000000000, 0x1",
        "0x6, 0x7, 0x1, 0xfd, 0x0",
    ]);
}

#[test]
fn nested_zeroed_and_bytes() {
    let src = format!("{TYPES}
fn entrypoint() -> u64 {{
    let a = Point {{ x: 3, y: 4 }};
    let mut l = Line {{ from: a, to: Point {{ x: 5, y: 6 }}, tag: 9 }};
    l.to.y = 60;
    let mut b = Big::zeroed();
    log_u64(b.n, b.l.tag as u64, b.key[31] as u64, b.m.d as u64, 0);
    b.l = l;
    *b.l.from = Point {{ x: 30, y: 40 }};
    b.n = l.from.x + l.to.y;
    let k = Big {{ key: b\"abcdefghijklmnopqrstuvwxyz012345\", n: 1, l: b.l, m: Mixed::zeroed() }};
    log_u64(b.l.from.x, b.l.from.y, b.l.to.y, b.n, l.from.y);
    log_u64(k.key[0] as u64, k.key[31] as u64, k.l.from.x, k.l.tag as u64, k.m.b as u64);
    0
}}");
    assert_eq!(logs(&src), [
        "0x0, 0x0, 0x0, 0x0, 0x0",
        "0x1e, 0x28, 0x3c, 0x3f, 0x4",
        "0x61, 0x35, 0x1e, 0x9, 0x0",
    ]);
}

#[test]
fn passed_and_returned() {
    let src = format!("{TYPES}
fn mid(a: Point, b: Point) -> Point {{
    Point {{ x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 }}
}}

fn bump(mut p: Point) -> u64 {{
    p.x += 100;
    p.x
}}

fn swap(l: &Line) -> Line {{
    let mut out = *l;
    out.from = *l.to;
    out.to = *l.from;
    if out.tag > 5 {{
        return out;
    }}
    out.tag = 99;
    out
}}

fn stretch(l: &mut Line, by: u64) {{
    l.to.x += by;
}}

fn entrypoint() -> u64 {{
    let a = Point {{ x: 2, y: 10 }};
    let m = mid(a, Point {{ x: 8, y: 20 }});
    let after = bump(a);
    let mut l = Line {{ from: a, to: m, tag: 3 }};
    let s = swap(&l);
    stretch(&mut l, 1000);
    l = swap(&l);
    log_u64(m.x, m.y, after, a.x, 0);
    log_u64(s.from.x, s.to.x, s.tag as u64, l.from.x, l.tag as u64);
    0
}}");
    assert_eq!(logs(&src), ["0x5, 0xf, 0x66, 0x2, 0x0", "0x5, 0x2, 0x63, 0x3ed, 0x63"]);
}

#[test]
fn through_memory() {
    // A value copied out of the heap and back; the copy and the bytes it
    // came from don't alias. A `Big` (over 64 bytes) goes through memcpy.
    let src = format!("{TYPES}
fn entrypoint() -> u64 {{
    let r = Point::at(0x3_0000_0000);
    r.x = 7;
    r.y = 8;
    let mut v = *r;
    r.x = 70;
    v.y = 80;
    let w = Point {{ x: v.x + r.x, y: r.y + v.y }};
    *Point::at(0x3_0000_0010) = w;
    let big = Big::at(0x3_0000_0100);
    big.n = 5;
    big.l.to.y = 6;
    let mut copy = *big;
    copy.n = 50;
    *Big::at(0x3_0000_0200) = copy;
    log_u64(v.x, v.y, r.x, r.y, load_u64(0x3_0000_0010));
    log_u64(load_u64(0x3_0000_0018), big.n, Big::at(0x3_0000_0200).n, Big::at(0x3_0000_0200).l.to.y, Big::SIZE);
    0
}}");
    assert_eq!(logs(&src), ["0x7, 0x50, 0x46, 0x8, 0x4d", "0x58, 0x5, 0x32, 0x6, 0x78"]);
}

#[test]
fn a_value_replaces_itself() {
    // `p = Point { x: p.y, y: p.x }` reads p before writing it.
    let src = format!("{TYPES}
fn entrypoint() -> u64 {{
    let mut p = Point {{ x: 1, y: 2 }};
    p = Point {{ x: p.y, y: p.x }};
    let mut l = Line {{ from: p, to: Point {{ x: 3, y: 4 }}, tag: 0 }};
    l = Line {{ from: *l.to, to: *l.from, tag: 1 }};
    let mut k: u64 = 0;
    while k < 3 {{
        let t = Point {{ x: p.x + k, y: k }};
        p = t;
        k += 1;
    }}
    log_u64(p.x, p.y, l.from.x, l.to.x, l.tag as u64);
    0
}}");
    assert_eq!(logs(&src), ["0x5, 0x2, 0x3, 0x2, 0x1"]);
}

#[test]
fn bytes_of_the_wrong_length_panic() {
    let src = format!("{TYPES}
fn entrypoint(input: u64) -> u64 {{
    let data = u8::slice_at(input + 16, load_u64(input + 8));
    let b = Big {{ key: data, n: 0, l: Line {{ from: Point::zeroed(), to: Point::zeroed(), tag: 0 }}, m: Mixed::zeroed() }};
    log_u64(b.key[0] as u64, b.key[31] as u64, 0, 0, 0);
    0
}}");
    let data: Vec<u8> = (1..=32).collect();
    let (logs, ending) = run(&src, &data);
    assert!(matches!(ending, Ending::Success), "{ending:?}");
    assert_eq!(logs, ["0x1, 0x20, 0x0, 0x0, 0x0"]);
    assert_eq!(unoptimized(&src, &data), logs);
    let (_, ending) = run(&src, &data[..31]);
    assert!(matches!(&ending, Ending::Panic(m) if m.contains("a field of bytes is given another length")), "{ending:?}");
}

#[test]
fn a_literal_has_zero_padding() {
    // A frame holds what an earlier call left there; a literal's padding
    // must not carry that into memory (account data, in a real program).
    let src = "use sol::*;

#[repr(C)]
struct Pad { a: u8, b: u64, c: u16 }

fn dirty() -> u64 {
    let a: [u64; 16] = [0x0707070707070707; 16];
    a[3] + a[15]
}

fn make() {
    *Pad::at(0x3_0000_0000) = Pad { a: 1, b: 2, c: 3 };
}

fn entrypoint() -> u64 {
    let d = dirty();
    make();
    log_u64(load_u64(0x3_0000_0000), load_u64(0x3_0000_0008), load_u64(0x3_0000_0010), Pad::SIZE, d & 0);
    0
}";
    assert_eq!(logs(src), ["0x1, 0x2, 0x3, 0x18, 0x0"]);
}

#[test]
fn values_across_modules() {
    // A struct declared in a module, made there and named from outside,
    // and the shorthand `P { x, y }`.
    let src = "use sol::*;

mod geo {
    #[repr(C)]
    pub struct P { pub x: u64, pub y: u64 }

    pub fn make(x: u64) -> P {
        let y = x * 3;
        P { x, y }
    }
}

use geo::P;

fn entrypoint() -> u64 {
    let a = geo::make(5);
    let b: geo::P = geo::P::zeroed();
    let mut c: P = a;
    c.y += b.x + 1;
    *P::at(0x3_0000_0000) = c;
    log_u64(a.x, a.y, c.y, load_u64(0x3_0000_0008), P::SIZE);
    0
}";
    assert_eq!(logs(src), ["0x5, 0xf, 0x10, 0x10, 0x10"]);
}

/// Audit of 76af404..17ae5b5: a `mut` value parameter's lists change, in
/// the interpreter too (it refused list methods on one).
#[test]
fn lists_in_a_mut_parameter() {
    let src = "use sol::*;
#[repr(C)]
struct Bag { n: u64, items: List<u64, 4> }
fn fill(mut b: Bag, k: u64) -> u64 {
    b.items.push(k);
    b.items.push(k + 1);
    let top = b.items.pop().unwrap_or(0);
    b.items.len() * 100 + top
}
fn entrypoint() -> u64 {
    let mut b: Bag = Bag::zeroed();
    b.items.push(9);
    log_u64(fill(b, 5), b.items.len(), b.items[0], 0, 0);
    0
}
";
    assert_eq!(logs(src), ["0xce, 0x1, 0x9, 0x0, 0x0"]);
}
