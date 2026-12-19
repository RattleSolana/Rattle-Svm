//! Regression tests for compiler bugs, most found by the differential tests
//! in harness/tests/differential.rs. Each runs a small program in the
//! reference interpreter and checks it compiles; the harness checks that
//! the compiled program agrees with the interpreter in Solana's VM.

use rattle_svm::interp::{self, Config};

fn compile_and_interpret(src: &str) -> interp::Outcome {
    if let Err(e) = rattle_svm::compile(src) {
        panic!("doesn't compile: {e}\n{src}");
    }
    let program = rattle_svm::parser::parse(rattle_svm::lexer::lex(src).unwrap()).unwrap();
    interp::run(&program, Config::default())
}

/// The `else` branch took its type from the context (here the `u32` a shift
/// amount defaults to) instead of from the `then` branch.
#[test]
fn else_takes_the_type_of_then() {
    let o = compile_and_interpret(
        "fn entrypoint() -> u64 {\n    let a: u64 = 1 << (if false { 5u8 } else { 3 });\n    if a == 8 { 0 } else { 1 }\n}",
    );
    assert_eq!(o.result, Ok(0));
    let o = compile_and_interpret("fn entrypoint() -> u64 { let b: u64 = if true { 200u8 } else { 0 } as u64; b - 200 }");
    assert_eq!(o.result, Ok(0));
}

/// A cast in a constant didn't truncate: `0x1ff as u8` was 511, so
/// `(0x1ff as u8) as u64` was wrong and `0x1ff as u8` alone was refused.
#[test]
fn casts_in_constants_keep_the_low_bits() {
    let o = compile_and_interpret(
        "const A: u64 = (0x1ff as u8) as u64;\nconst B: u16 = (0x3363c89f as u16);\n\
         fn entrypoint() -> u64 { if A == 255 && B == 0xc89f { 0 } else { 1 } }",
    );
    assert_eq!(o.result, Ok(0));
}

/// A constant couldn't use one defined later in the file
/// (`const AT: u64 = HEAP + 2048;` above `const HEAP`).
#[test]
fn constants_may_use_later_constants() {
    let o = compile_and_interpret(
        "const AT: u64 = HEAP + 2048;\nconst HEAP: u64 = BASE << 32;\nconst BASE: u64 = 3;\n\
         fn entrypoint() -> u64 { if AT == 0x3_0000_0800 { 0 } else { 1 } }",
    );
    assert_eq!(o.result, Ok(0));
    let e = rattle_svm::compile("const A: u64 = B + 1;\nconst B: u64 = A;\nfn entrypoint() -> u64 { A }").unwrap_err();
    assert!(e.to_string().contains("depends on itself: A -> B -> A"), "{e}");
    let e = rattle_svm::compile("const A: u64 = 1;\nconst A: u64 = 2;\nfn entrypoint() -> u64 { A }").unwrap_err();
    assert!(e.to_string().contains("defined twice"), "{e}");
}

/// u128 values: literals beyond 64 bits, constants, casts both ways, and
/// a function taking and returning one.
#[test]
fn u128_values() {
    let o = compile_and_interpret(
        "const BIG: u128 = 1 << 100;\n\
         fn mul_div(a: u64, b: u64, c: u64) -> u64 { ((a as u128) * (b as u128) / (c as u128)) as u64 }\n\
         fn twice(x: u128) -> u128 { x + x }\n\
         fn entrypoint() -> u64 {\n\
             let x = twice(BIG) >> 101;\n\
             let y = mul_div(u64::MAX, u64::MAX, u64::MAX);\n\
             let z: u128 = 340282366920938463463374607431768211455;\n\
             if x == 1 && y == 18446744073709551615 && (z as u8) == 255 && !z == 0 { 0 } else { 1 }\n\
         }",
    );
    assert_eq!(o.result, Ok(0));
}

/// Struct layout as `#[repr(C)]` on sBPF, and packed: the offsets of every
/// field, checked by reading them back raw.
#[test]
fn struct_layouts() {
    let o = compile_and_interpret(
        "use sol::*;\n\
         #[repr(C)] struct A { a: u8, b: u16, c: u32, d: u8, e: u128, f: bool, g: [u8; 3], h: u64 }\n\
         #[repr(C, packed)] struct P { a: u8, b: u64, c: u16 }\n\
         const H: u64 = 0x3_0000_0000;\n\
         fn entrypoint() -> u64 {\n\
             let x = A::at(H);\n\
             x.a = 1; x.b = 2; x.c = 3; x.d = 4; x.e = 5; x.f = true; x.h = 6;\n\
             store_u8(x.g.as_ptr() + 2, 7);\n\
             let p: &P = P::at(H + 256);\n\
             let q = P::at(H + 256);\n\
             q.b = 9; q.c = 10;\n\
             let ok = load_u8(H) == 1 && load_u16(H + 2) == 2 && load_u32(H + 4) == 3\n\
                 && load_u8(H + 8) == 4 && load_u128(H + 16) == 5 && load_u8(H + 32) == 1\n\
                 && load_u8(H + 35) == 7 && x.g[2] == 7 && load_u64(H + 40) == 6\n\
                 && A::SIZE == 48 && P::SIZE == 11 && load_u64(H + 257) == 9 && p.c == 10\n\
                 && x as u64 == H;\n\
             if ok { 0 } else { 1 }\n\
         }",
    );
    assert_eq!(o.result, Ok(0), "{:?}", o.logs);
}
