//! `#[instruction]` arguments beyond integers, in Borsh's layout: the
//! Rust side encodes them with the `borsh` crate, and the program, in
//! Solana's VM and in the reference interpreter alike, logs what it read.
//! Then data that is short, long or malformed, which must be refused
//! with 101 before any account is looked at.

mod common;
use borsh::BorshSerialize;
use common::{run, Ending};

const PROGRAM: &str = r#"
use sol::*;

#[accounts]
struct Nothing {}

#[repr(C)]
struct Params {
    fee: u16,
    amount: u64,
    open: bool,
    tag: [u8; 3],
}

#[repr(C, packed)]
struct Leg {
    price: u64,
    side: bool,
}

#[repr(C)]
struct Pair {
    a: u32,
    b: u32,
}

#[instruction(1)]
fn keys(a: &Nothing, owner: Pubkey, seed: [u8; 4], memo: &[u8], name: &str) -> u64 {
    log_u64(owner[0] as u64, owner[31] as u64, seed[3] as u64, memo.len(), name.len());
    log(name);
    log(memo);
    0
}

#[instruction(2)]
fn options(a: &Nothing, x: Option<u64>, k: Option<Pubkey>, s: Option<&str>, b: Option<bool>) -> u64 {
    log_u64(x.unwrap_or(77), k.is_some() as u64, b.is_some() as u64, b.unwrap_or(false) as u64, 0);
    if let Some(key) = k {
        log_u64(key[0] as u64, key.len(), 0, 0, 0);
    }
    log(s.unwrap_or("no name"));
    0
}

#[instruction(3)]
fn structs(a: &Nothing, p: &Params, pair: &Pair, maybe: Option<&Params>) -> u64 {
    log_u64(p.fee as u64, p.amount, p.open as u64, p.tag[2] as u64, Params::SIZE);
    log_u64(pair.a as u64, pair.b as u64, 0, 0, 0);
    if let Some(q) = maybe {
        log_u64(q.fee as u64, q.amount, 0, 0, 0);
    }
    0
}

#[instruction(4)]
fn vecs(a: &Nothing, xs: Vec<u64>, legs: Vec<Leg>, keys: Vec<Pubkey>, flags: Vec<bool>, raw: Vec<u8>, last: i32) -> u64 {
    let mut sum = 0u64;
    let mut i = 0;
    while i < xs.len() {
        sum += xs[i];
        i += 1;
    }
    let mut buys = 0u64;
    i = 0;
    while i < legs.len() {
        if legs[i].side { buys += legs[i].price; }
        i += 1;
    }
    log_u64(xs.len(), sum, legs.len(), buys, keys.len());
    if !keys.is_empty() {
        log_u64(keys[keys.len() - 1][0] as u64, flags.len(), raw.len(), last as u64, 0);
    }
    0
}
"#;

#[derive(BorshSerialize)]
struct Params {
    fee: u16,
    amount: u64,
    open: bool,
    tag: [u8; 3],
}

#[derive(BorshSerialize)]
struct Leg {
    price: u64,
    side: bool,
}

fn data(tag: u8, args: impl BorshSerialize) -> Vec<u8> {
    let mut v = vec![tag];
    args.serialize(&mut v).unwrap();
    v
}

fn logs(d: &[u8]) -> Vec<String> {
    let (logs, end) = run(PROGRAM, d);
    assert!(matches!(end, Ending::Success), "{end:?} {logs:?}");
    logs
}

fn refused(d: &[u8], why: &str) {
    let (logs, end) = run(PROGRAM, d);
    assert!(matches!(end, Ending::Code(101)), "{end:?} {logs:?}");
    assert!(logs.iter().any(|l| l.contains(why)), "wanted {why}: {logs:?}");
}

#[test]
fn bytes_and_strings() {
    let mut owner = [0u8; 32];
    owner[0] = 9;
    owner[31] = 200;
    let d = data(1, (owner, [1u8, 2, 3, 4], vec![104u8, 105], "héllo".to_string()));
    assert_eq!(logs(&d), ["0x9, 0xc8, 0x4, 0x2, 0x6", "héllo", "hi"]);
}

#[test]
fn options() {
    let d = data(2, (Some(5u64), Some([3u8; 32]), Some("ann".to_string()), Some(true)));
    assert_eq!(logs(&d), ["0x5, 0x1, 0x1, 0x1, 0x0", "0x3, 0x20, 0x0, 0x0, 0x0", "ann"]);
    let d = data(2, (None::<u64>, None::<[u8; 32]>, None::<String>, None::<bool>));
    assert_eq!(logs(&d), ["0x4d, 0x0, 0x0, 0x0, 0x0", "no name"]);
}

#[test]
fn structs() {
    let p = Params { fee: 30, amount: 1 << 40, open: true, tag: [7, 8, 9] };
    let q = Params { fee: 5, amount: 6, open: false, tag: [0; 3] };
    let d = data(3, (p, (11u32, 12u32), Some(q)));
    assert_eq!(logs(&d), ["0x1e, 0x10000000000, 0x1, 0x9, 0x18", "0xb, 0xc, 0x0, 0x0, 0x0", "0x5, 0x6, 0x0, 0x0, 0x0"]);
}

#[test]
fn vectors() {
    let legs = vec![Leg { price: 10, side: true }, Leg { price: 20, side: false }, Leg { price: 5, side: true }];
    let d = data(4, (vec![1u64, 2, 3], legs, vec![[4u8; 32], [6u8; 32]], vec![true, false], vec![1u8; 300], -2i32));
    assert_eq!(logs(&d), ["0x3, 0x6, 0x3, 0xf, 0x2", "0x6, 0x2, 0x12c, 0xfffffffffffffffe, 0x0"]);
    let d = data(4, (Vec::<u64>::new(), Vec::<Leg>::new(), Vec::<[u8; 32]>::new(), Vec::<bool>::new(), Vec::<u8>::new(), 0i32));
    assert_eq!(logs(&d), ["0x0, 0x0, 0x0, 0x0, 0x0"]);
}

/// Every prefix of valid data is too short; any byte more is too long.
#[test]
fn short_and_long_data() {
    let p = Params { fee: 1, amount: 2, open: false, tag: [1, 2, 3] };
    let legs = vec![Leg { price: 1, side: true }];
    let all = [
        data(1, ([1u8; 32], [0u8; 4], vec![1u8, 2], "ab".to_string())),
        data(2, (Some(1u64), Some([1u8; 32]), Some("x".to_string()), Some(false))),
        data(3, (p, (1u32, 2u32), None::<u8>)),
        data(4, (vec![1u64], legs, vec![[1u8; 32]], vec![true], vec![9u8], 1i32)),
    ];
    for d in &all {
        logs(d);
        for cut in 1..d.len() {
            refused(&d[..cut], "the instruction data is too short");
        }
        let mut longer = d.clone();
        longer.push(0);
        refused(&longer, "the instruction data is longer than its arguments");
    }
}

#[test]
fn malformed_data() {
    // A bool that is neither 0 nor 1, at the top level, in a struct, in a
    // packed struct in a Vec, and in a Vec<bool>.
    refused(&data(2, (None::<u64>, None::<[u8; 32]>, None::<String>, Some(2u8))), "a `bool` must be 0 or 1");
    let mut d = data(3, (Params { fee: 1, amount: 2, open: false, tag: [0; 3] }, (1u32, 2u32), None::<u8>));
    d[1 + 2 + 8] = 7;
    refused(&d, "`open` must be 0 or 1");
    let legs = vec![Leg { price: 1, side: true }, Leg { price: 1, side: true }];
    let mut d = data(4, (Vec::<u64>::new(), legs, Vec::<[u8; 32]>::new(), Vec::<bool>::new(), Vec::<u8>::new(), 0i32));
    d[1 + 4 + 4 + 9 + 8] = 2;
    refused(&d, "`side` must be 0 or 1");
    let mut d = data(4, (Vec::<u64>::new(), Vec::<Leg>::new(), Vec::<[u8; 32]>::new(), vec![true, false, true], Vec::<u8>::new(), 0i32));
    d[1 + 4 + 4 + 4 + 4 + 1] = 255;
    refused(&d, "a `bool` must be 0 or 1");
    // An Option tag past 1.
    let mut d = data(2, (Some(1u64), None::<[u8; 32]>, None::<String>, None::<bool>));
    d[1] = 2;
    refused(&d, "an `Option` must start with 0 or 1");
    // Lengths past the data, up to u32::MAX, for bytes, strings and Vecs
    // of every element size: never an overflow, always too short.
    for len in [3u32, 1000, 0x7fff_ffff, u32::MAX] {
        let mut d = data(1, ([1u8; 32], [0u8; 4], vec![1u8, 2], "ab".to_string()));
        d[1 + 32 + 4..1 + 32 + 4 + 4].copy_from_slice(&len.to_le_bytes());
        refused(&d, "the instruction data is too short");
        let mut d = data(4, (vec![1u64], Vec::<Leg>::new(), Vec::<[u8; 32]>::new(), Vec::<bool>::new(), Vec::<u8>::new(), 0i32));
        d[1..5].copy_from_slice(&len.to_le_bytes());
        refused(&d, "the instruction data is too short");
        let mut d = data(4, (Vec::<u64>::new(), vec![Leg { price: 1, side: true }], Vec::<[u8; 32]>::new(), Vec::<bool>::new(), Vec::<u8>::new(), 0i32));
        d[5..9].copy_from_slice(&len.to_le_bytes());
        refused(&d, "the instruction data is too short");
    }
    // Strings that aren't UTF-8 the way Rust defines it.
    for bad in [&[0xffu8][..], &[0xc0, 0x80], &[0xe0, 0x80, 0x80], &[0xed, 0xa0, 0x80], &[0xf4, 0x90, 0x80, 0x80], &[0xe2, 0x82], &[0x80], &[0xf8, 0x88, 0x80, 0x80, 0x80]] {
        let mut d = data(1, ([1u8; 32], [0u8; 4], vec![1u8]));
        d.extend_from_slice(&(bad.len() as u32).to_le_bytes());
        d.extend_from_slice(bad);
        refused(&d, "a string must be UTF-8");
    }
    // And ones that are, of every length of character.
    for good in ["a", "é", "€", "𝄞", "aé€𝄞z", "\u{10ffff}", "\u{d7ff}\u{e000}"] {
        let d = data(1, ([1u8; 32], [0u8; 4], vec![1u8], good.to_string()));
        logs(&d);
    }
    refused(&[], "no instruction");
    let (logs, end) = run(PROGRAM, &[9]);
    assert!(matches!(end, Ending::Code(100)), "{end:?} {logs:?}");
}

/// The bytes of `everything` in compiler/tests/programs/anchor_args.rt, as
/// the `borsh` crate encodes them. scripts/anchor-idl-check encodes the
/// same values with Anchor's TypeScript coder, from the Anchor IDL, and
/// must get these same bytes.
pub const EVERYTHING_HEX: &str = include_str!("../../scripts/anchor-idl-check/everything.hex");

#[test]
fn borsh_and_the_idl_agree() {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../compiler/tests/programs/anchor_args.rt")).unwrap();
    let p = Params { fee: 30, amount: 1 << 40, open: true, tag: [7, 8, 9] };
    let legs = vec![Leg { price: 10, side: true }, Leg { price: 20, side: false }];
    let d = data(5, ([1u8; 32], [1u8, 2, 3, 4], vec![104u8, 105], "héllo".to_string(), Some(5u64), p, legs, vec![[4u8; 32]], None::<bool>));
    let hex: String = d.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex, EVERYTHING_HEX.trim());
    let (logs, end) = run(&src, &d);
    assert!(matches!(end, Ending::Success), "{end:?} {logs:?}");
    assert_eq!(logs, ["0x1, 0x4, 0x2, 0x6, 0x5", "0x1e, 0x10000000000, 0x1, 0x2, 0x14", "0x4, 0x1, 0x9, 0x0, 0x0", "héllo"]);
    // The IDL, both formats, describes them.
    let own = rattlec::idl_files("p.rt", &src, &mut |_| None, "p").unwrap();
    for t in [r#""type": "pubkey""#, r#"{ "bytes": 4 }"#, r#""type": "bytes""#, r#""type": "string""#, r#"{ "option": "u64" }"#, r#"{ "defined": "Params" }"#, r#"{ "vec": { "defined": "Leg" } }"#, r#"{ "vec": "pubkey" }"#] {
        assert!(own.contains(t), "{t}: {own}");
    }
    assert!(own.contains(r#"{ "name": "Params", "fields": [{ "name": "fee", "type": "u16" }"#), "{own}");
}

#[test]
fn a_padded_argument_is_the_instructions_own() {
    // Audit L1: a struct argument with padding was copied to the heap at a
    // fixed address, where a store changed it after its checks. It is now
    // a value in the dispatcher's frame, which no address names.
    let src = format!(
        "use sol::*;

#[accounts]
struct Nothing {{}}

#[repr(C)]
struct Params {{
    fee: u16,
    amount: u64,
    open: bool,
    tag: [u8; 3],
}}

#[instruction(1)]
fn overwrite(a: &Nothing, p: &Params, maybe: Option<&Params>) -> u64 {{
    let mut i: u64 = 0;
    while i < 64 {{
        store_u64({:#x} + i * 8, 0xdddddddddddddddd);
        i += 1;
    }}
    log_u64(p.fee as u64, p.amount, p.open as u64, p.tag[2] as u64, 0);
    if let Some(q) = maybe {{
        log_u64(q.fee as u64, q.amount, q.open as u64, q.tag[0] as u64, 0);
    }}
    0
}}
",
        rattlec::accounts::ARG_COPY
    );
    let p = Params { fee: 30, amount: 1 << 40, open: true, tag: [7, 8, 9] };
    let q = Params { fee: 5, amount: 6, open: false, tag: [4, 0, 0] };
    let (got, end) = run(&src, &data(1, (p, Some(q))));
    assert!(matches!(end, Ending::Success), "{end:?} {got:?}");
    assert_eq!(got, ["0x1e, 0x10000000000, 0x1, 0x9, 0x0", "0x5, 0x6, 0x0, 0x4, 0x0"]);
}
