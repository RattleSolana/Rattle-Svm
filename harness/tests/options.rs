//! `Option<T>`, `if let`, `while let` and slices (`&[T]`, `T::slice_at`),
//! in Solana's VM and in the reference interpreter alike.

mod common;
use common::{both, Ending};

#[test]
fn options_and_slices() {
    let src = r#"
use sol::*;

#[repr(C)]
struct P { a: u16, b: u8 }

fn half(x: u64) -> Option<u64> {
    if x % 2 == 0 { Some(x / 2) } else { None }
}

fn name(n: u64) -> Option<&str> {
    if n == 1 { Some("one") } else { None }
}

fn first(xs: &[u64]) -> Option<u64> {
    if xs.is_empty() { None } else { Some(xs[0]) }
}

fn entrypoint() -> u64 {
    let a = half(10);
    let b = half(7);
    if let Some(v) = a {
        log_u64(v, 1, 0, 0, 0);
    }
    if let Some(v) = b { log_u64(v, 2, 0, 0, 0); } else { log("b none"); }
    if let None = b { log("b is none"); }
    log_u64(a.unwrap(), b.unwrap_or(99), a.is_some() as u64, b.is_none() as u64, 0);
    let mut o: Option<u128> = None;
    log_u64(o.is_some() as u64, 0, 0, 0, 0);
    o = Some(1u128 << 100);
    log_u64((o.unwrap() >> 64) as u64, 0, 0, 0, 0);
    if let Some(s) = name(1) { log(s); }
    log(name(2).unwrap_or("none"));
    store_u64(0x3_0000_0000, 7);
    store_u64(0x3_0000_0008, 9);
    let xs = u64::slice_at(0x3_0000_0000, 2);
    log_u64(xs[0], xs[1], xs.len(), xs.is_empty() as u64, first(xs).unwrap());
    let none: Option<u64> = first(u64::slice_at(0x3_0000_0000, 0));
    log_u64(none.is_none() as u64, 0, 0, 0, 0);
    store_u16(0x3_0000_0010, 300);
    store_u8(0x3_0000_0012, 4);
    let ps = P::slice_at(0x3_0000_0010, 1);
    log_u64(ps[0].a as u64, ps[0].b as u64, P::SIZE, 0, 0);
    let bs = bool::slice_at(0x3_0000_0012, 1);
    let is = i16::slice_at(0x3_0000_0010, 1);
    log_u64(bs[0] as u64, is[0] as u64, 0, 0, 0);
    let mut n = 0u64;
    while let Some(h) = half(n + 4) {
        n += 2;
        if h > 6 { break; }
    }
    log_u64(n, 0, 0, 0, 0);
    let k: Option<&P> = Some(P::at(0x3_0000_0010));
    log_u64(k.unwrap().a as u64, 0, 0, 0, 0);
    0
}
"#;
    assert!(matches!(both(src, &[]), Ending::Success));
}

#[test]
fn checked_failures() {
    let cases = [
        ("let x: Option<u64> = None; x.unwrap()", "called `Option::unwrap()` on a `None` value"),
        ("let x: Option<u64> = None; x.expect(\"no value\")", "no value"),
        ("let xs = u64::slice_at(0x3_0000_0000, 2); xs[2]", "index out of bounds"),
        ("let xs = u64::slice_at(0x3_0000_0000, 0x2000_0000_0000_0000); xs.len()", "slice too long"),
        ("let xs = u8::slice_at(0xffff_ffff_ffff_fff0, 0x20); xs.len() as u64", "slice too long"),
    ];
    for (body, want) in cases {
        let src = format!("use sol::*;\nfn entrypoint() -> u64 {{\n    {body}\n}}\n");
        match both(&src, &[]) {
            Ending::Panic(msg) => assert!(msg.contains(want), "{body}: {msg}"),
            other => panic!("{body}: {other:?}"),
        }
    }
}
