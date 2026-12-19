//! Regression tests for compiler bugs, most found by the differential tests
//! in harness/tests/differential.rs. Each runs a small program in the
//! reference interpreter and checks it compiles; the harness checks that
//! the compiled program agrees with the interpreter in Solana's VM.

use rattlec::interp::{self, Config};

fn compile_and_interpret(src: &str) -> interp::Outcome {
    if let Err(e) = rattlec::compile(src) {
        panic!("doesn't compile: {e}\n{src}");
    }
    let program = rattlec::parse_program(src).unwrap();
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
    let e = rattlec::compile("const A: u64 = B + 1;\nconst B: u64 = A;\nfn entrypoint() -> u64 { A }").unwrap_err();
    assert!(e.to_string().contains("depends on itself: A -> B -> A"), "{e}");
    let e = rattlec::compile("const A: u64 = 1;\nconst A: u64 = 2;\nfn entrypoint() -> u64 { A }").unwrap_err();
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

fn compile_tree(root: &str, files: &[(&str, &str)]) -> Result<Vec<u8>, rattlec::Error> {
    let mut read = |name: &str| files.iter().find(|f| f.0 == name).map(|f| f.1.to_string());
    let src = files.iter().find(|f| f.0 == root).unwrap().1;
    rattlec::compile_files(root, src, &mut read, rattlec::Options::default()).map(|o| rattlec::elf::write(&o))
}

/// Modules: files found next to the declaring file or by `#[path]`, inline
/// modules, `use` (globs, lists, `super`, `crate`), qualified paths,
/// structs across modules, and locals that shadow items.
#[test]
fn modules_resolve_like_rust() {
    let o = compile_and_interpret(
        "use sol::*;\n\
         const K: u64 = 3;\n\
         mod a {\n\
             use super::*;\n\
             pub const TWICE: u64 = K * 2;\n\
             pub fn f(x: u64) -> u64 { x + TWICE + inner::g() }\n\
             mod inner { pub fn g() -> u64 { super::super::K } }\n\
             #[repr(C)] pub struct P { pub v: u32 }\n\
         }\n\
         mod b { pub fn f(x: u64) -> u64 { crate::a::f(x) * 10 } }\n\
         use a::{f, P};\n\
         fn entrypoint() -> u64 {\n\
             let p: &mut a::P = P::at(0x3_0000_0000);\n\
             p.v = 7;\n\
             let f = f(1) + b::f(0) + a::TWICE + P::SIZE;\n\
             if f == 1 + 6 + 3 + 90 + 6 + 4 && p.v == 7 { 0 } else { f }\n\
         }",
    );
    assert_eq!(o.result, Ok(0), "{:?}", o.logs);

    // Files: `mod name;` next to the declaring file, and `#[path]`.
    let files = [
        ("src/main.rt", "#[path = \"../lib/util.rt\"]\nmod util;\nmod deep;\nfn entrypoint() -> u64 { util::one() + deep::two() }\n"),
        ("lib/util.rt", "pub fn one() -> u64 { 1 }\n"),
        ("src/deep/mod.rt", "mod more;\npub fn two() -> u64 { more::two() }\n"),
        ("src/deep/more.rt", "pub fn two() -> u64 { 2 }\n"),
    ];
    compile_tree("src/main.rt", &files).unwrap();

    let err = |root: &str, files: &[(&str, &str)]| compile_tree(root, files).unwrap_err().to_string();
    let e = err("m.rt", &[("m.rt", "mod a { fn hidden() -> u64 { 1 } }\nfn entrypoint() -> u64 { a::hidden() }")]);
    assert!(e.contains("`hidden` is private to module `a`"), "{e}");
    let e = err("m.rt", &[("m.rt", "mod gone;\nfn entrypoint() -> u64 { 0 }")]);
    assert!(e.contains("can't find module `gone`: no file `gone.rt` or `gone/mod.rt`"), "{e}");
    let e = err("m.rt", &[("m.rt", "mod a;\nfn entrypoint() -> u64 { 0 }"), ("a.rt", "pub fn f() -> u64 {\n    log(\"x\");\n    0\n}")]);
    assert!(e.starts_with("a.rt:2:5: unknown name `log`"), "{e}");
    let e = err("m.rt", &[("m.rt", "mod a { #[entrypoint] pub fn go() -> u64 { 0 } }\nfn entrypoint() -> u64 { 0 }")]);
    assert!(e.contains("belongs in the root file"), "{e}");
    let e = err("m.rt", &[("m.rt", "mod a { pub fn f() -> u64 { 0 } }\nfn f() -> u64 { 1 }\nuse a::f;\nfn entrypoint() -> u64 { 0 }")]);
    assert!(e.contains("`f` is defined twice"), "{e}");
}

/// Errors show their line with a caret, and suggest a fix where they can.
#[test]
fn errors_show_the_line_and_suggest() {
    let render = |src: &str| rattlec::compile(src).unwrap_err().render();
    let e = render("fn entrypoint() -> u64 {\n    let amount: u64 = 5;\n    ammount + 1\n}");
    assert_eq!(e, "3:5: unknown name `ammount`\n  |\n3 |     ammount + 1\n  |     ^^^^^^^ did you mean `amount`?");
    let cases = [
        ("fn entrypoint() -> u64 {\n    log(\"hi\");\n    0\n}", "add `use sol::log;`"),
        ("use sol::*;\nfn entrypoint() -> u64 {\n    lgo(\"hi\");\n    0\n}", "did you mean `log`?"),
        ("fn entrypoint() -> u64 {\n    let x: u64 = 1;\n    x = 2;\n    x\n}", "let mut x"),
        ("fn entrypoint() -> u64 {\n    let x = -1;\n    0\n}", "give the literal a signed type: `-5i64`"),
        ("fn entrypoint() -> u64 {\n    let mut i: u64 = 0;\n    i++;\n    i\n}", "write `x += 1`"),
        ("fn f() -> u64 {\n    5;\n}\nfn entrypoint() -> u64 { f() }", "remove the `;`"),
        ("fn main() -> u64 { 0 }", "rename `main`"),
        ("fn entrypoint() -> u64 {\n    let a: u8 = 1;\n    if a = 1 { 0 } else { 1 }\n}", "write `==`"),
        ("fn entrypoint() -> u64 {\n    println!(\"hi\");\n    0\n}", "sol::log"),
        ("#[repr(C)] struct C { count: u64 }\nfn entrypoint() -> u64 {\n    C::at(0).cuont\n}", "did you mean `count`?"),
        ("mod m { pub fn helper() -> u64 { 1 } }\nfn entrypoint() -> u64 {\n    m::helpr()\n}", "did you mean `helper`?"),
        ("fn entrypoint() -> u64 {\n    retrn 0\n}", "did you mean `return`?"),
        ("fn entrypoint() -> u64 {\n    let mut i: u64 = 0;\n    whlie i < 3 { i += 1; }\n    i\n}", "did you mean `while`?"),
    ];
    for (src, want) in cases {
        let e = render(src);
        assert!(e.contains(want), "{src}\n---\n{e}");
        assert!(e.contains('^') || !e.contains(" | "), "{e}");
    }
}

/// Deep nesting gives an error, never a stack overflow (which would crash
/// the compiler, and the playground's browser tab with it).
#[test]
fn deep_nesting_is_an_error_not_a_crash() {
    // On a thread with the command-line tool's stack: test threads get only
    // 2 MiB, too little for 256 levels in a debug build.
    std::thread::Builder::new().stack_size(64 << 20).spawn(deep_nesting).unwrap().join().unwrap();
}

fn deep_nesting() {
    let rep = |s: &str, n: usize| s.repeat(n);
    let deep = [
        format!("fn entrypoint() -> u64 {{ {}1{} }}", rep("(", 100_000), rep(")", 100_000)),
        format!("fn entrypoint() -> u64 {{ {}1 }}", rep("1 + ", 100_000)),
        format!("fn entrypoint() -> u64 {{ {}1{} }}", rep("if true { ", 100_000), rep(" } else { 0 }", 100_000)),
        format!("fn entrypoint() -> u64 {{ {}true as u64 }}", rep("!", 100_000)),
        format!("{}{} fn entrypoint() -> u64 {{ 0 }}", rep("mod m { ", 100_000), rep("}", 100_000)),
    ];
    for src in &deep {
        let e = rattlec::compile(src).unwrap_err().to_string();
        assert!(e.contains("nested too deeply"), "{e}");
    }
    // Deep but within the limit still compiles.
    for src in [
        format!("fn entrypoint() -> u64 {{ {}1{} }}", rep("(", 200), rep(")", 200)),
        format!("fn entrypoint() -> u64 {{ {}1 }}", rep("1 + ", 200)),
        format!("fn entrypoint() -> u64 {{ {}1{} }}", rep("if true { ", 60), rep(" } else { 0 }", 60)),
    ] {
        rattlec::compile(&src).unwrap();
    }
}

/// A struct field can hold a reference to another struct: reading it gives
/// a typed reference, a `&mut` can be stored where a `&` is wanted, and
/// writing through a `&` field is refused.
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
    let o = compile_and_interpret(src);
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.logs, vec!["0x2a, 0x2a, 0x18, 0x0, 0x0".to_string()]);
    let e = rattlec::compile("struct I { a: u64 }\nstruct O { x: &I }\nfn entrypoint() -> u64 { let o = O::at(0x300000000); o.x.a = 1; 0 }").unwrap_err();
    assert!(e.to_string().contains("needs a `&mut I`"), "{e}");
    let e = rattlec::compile("struct O { x: &Nope }\nfn entrypoint() -> u64 { 0 }").unwrap_err();
    assert!(e.to_string().contains("unknown struct `Nope`"), "{e}");
}

/// `#[accounts]` and `#[instruction]`: the interpreter runs the code they
/// expand into (with no accounts and no data, the dispatcher says so), and
/// misuse gets a specific error.
#[test]
fn accounts_and_instructions() {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../examples/amm_accounts.rt")).unwrap();
    rattlec::compile(&src).unwrap();
    let program = rattlec::parse_program(&src).unwrap();
    let run = |input: Vec<u8>| interp::run(&program, Config { input, ..Config::default() });
    let id = [7u8; 32];
    // No accounts, no data.
    let mut empty = vec![0u8; 16];
    empty.extend_from_slice(&id);
    let o = run(empty);
    assert_eq!(o.result, Ok(101));
    assert_eq!(o.logs, vec!["no instruction: the data is empty".to_string()]);
    // init(1000, 2000) with a signing user and a signing pool the program owns, as
    // Solana lays out the input; then the same with the pool not writable.
    let init: Vec<u8> = [vec![0u8], 1000u64.to_le_bytes().to_vec(), 2000u64.to_le_bytes().to_vec()].concat();
    let o = run(input(&[([1; 32], true, true, [0; 32], 0), ([2; 32], true, true, id, 32)], &init, &id));
    assert_eq!(o.result, Ok(0), "{:?}", o.logs);
    assert_eq!(o.logs[1], "0x3e8, 0x7d0, 0x0, 0x0, 0x0");
    let o = run(input(&[([1; 32], true, true, [0; 32], 0), ([2; 32], true, false, id, 32)], &init, &id));
    assert_eq!(o.result, Ok(2003));
    assert_eq!(o.logs, vec!["account `pool` (1): must be writable".to_string()]);

    let pool = "#[repr(C)]\nstruct P { a: u64 }\n";
    let cases = [
        ("#[accounts]\nstruct A { #[sigher] u: Account }\nfn entrypoint() -> u64 { 0 }", "did you mean `signer`?"),
        ("#[accounts]\nstruct A { u: Signer }\nfn entrypoint() -> u64 { 0 }", "is an `Account` or an `Account<T>`"),
        ("#[accounts]\nstruct A { #[owner(me)] u: Account }\nfn entrypoint() -> u64 { 0 }", "takes `program` or a base58 address"),
        ("#[accounts]\nstruct A { #[address(\"0OIl\")] u: Account }\nfn entrypoint() -> u64 { 0 }", "isn't a base58 address"),
        ("#[accounts]\nstruct A { u: Account, u: Account }\nfn entrypoint() -> u64 { 0 }", "two accounts named `u`"),
        ("#[accounts]\nstruct A { u: Account }\n#[instruction(0)]\nfn f(x: u64) -> u64 { 0 }", "first parameter is its accounts"),
        ("#[accounts]\nstruct A { u: Account }\n#[instruction(0)]\nfn f(a: &A) { }", "returns a `u64`"),
        ("#[accounts]\nstruct A { u: Account }\n#[instruction(0)]\nfn f(a: &A, s: &[u64]) -> u64 { 0 }", "can't be a `&[u64]`"),
        ("#[accounts]\nstruct A { u: Account }\n#[instruction(3)]\nfn f(a: &A) -> u64 { 0 }\n#[instruction(3)]\nfn g(a: &A) -> u64 { 0 }", "are both instruction 3"),
        ("#[accounts]\nstruct A { u: Account }\n#[instruction(0)]\nfn f(a: &A) -> u64 { 0 }\nfn entrypoint() -> u64 { 0 }", "gets its entry point from them"),
        ("#[accounts]\nstruct A { u: Account }\n#[instruction(256)]\nfn f(a: &A) -> u64 { 0 }", "from 0 to 255"),
        ("#[accounts]\nstruct A { u: Account }\n#[instruction(0)]\nfn f(a: &A) -> u64 { a.u.lamports = 1; 0 }", "needs a `&mut AccountInfo`"),
        ("#[accounts]\nstruct A { p: Account<P> }\n#[instruction(0)]\nfn f(a: &A) -> u64 { a.p.a = 1; 0 }", "needs a `&mut P`"),
    ];
    for (src, want) in cases {
        let src = format!("{pool}{src}");
        let e = rattlec::compile(&src).map(|_| ()).expect_err(&src).render();
        assert!(e.contains(want), "{src}\n---\n{e}");
    }
}

/// Solana's serialized input: each account (key, signer, writable, owner,
/// data length) with zeroed data, then the instruction data and program id.
fn input(accounts: &[([u8; 32], bool, bool, [u8; 32], usize)], data: &[u8], program_id: &[u8; 32]) -> Vec<u8> {
    let mut v = (accounts.len() as u64).to_le_bytes().to_vec();
    for (key, signer, writable, owner, len) in accounts {
        v.extend_from_slice(&[0xff, *signer as u8, *writable as u8, 0]);
        v.extend_from_slice(&(*len as u32).to_le_bytes());
        v.extend_from_slice(key);
        v.extend_from_slice(owner);
        v.extend_from_slice(&1_000_000u64.to_le_bytes());
        v.extend_from_slice(&(*len as u64).to_le_bytes());
        v.extend(std::iter::repeat_n(0u8, len + 10240));
        while v.len() % 8 != 0 {
            v.push(0);
        }
        v.extend_from_slice(&0u64.to_le_bytes());
    }
    v.extend_from_slice(&(data.len() as u64).to_le_bytes());
    v.extend_from_slice(data);
    v.extend_from_slice(program_id);
    v
}

/// The IDL names every check and type as docs/IDL.md says.
#[test]
fn the_idl_describes_the_interface() {
    let src = r#"#[repr(C)]
struct Leaf { v: u8 }
#[repr(C)]
struct Vault { tag: u64, owner: [u8; 32], leaf: u64, open: bool }
#[accounts]
struct Use {
    #[address("11111111111111111111111111111111")]
    system: Account,
    #[owner("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA")]
    #[signer]
    token: Account,
    #[discriminator(7)]
    #[writable]
    vault: Account<Vault>,
}
#[instruction(5)]
fn go(a: &Use, x: u8, flag: bool, big: u128) -> u64 { 0 }
"#;
    let json = rattlec::idl_files("p.rt", src, &mut |_| None, "p").unwrap();
    for want in [
        r#""name": "p""#,
        r#""discriminator": 5"#,
        r#"{ "name": "system", "signer": false, "writable": false, "address": "11111111111111111111111111111111" }"#,
        r#"{ "name": "token", "signer": true, "writable": false, "owner": "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA" }"#,
        r#"{ "name": "vault", "signer": false, "writable": true, "owner": "program", "data": "Vault", "discriminator": 7 }"#,
        r#"{ "name": "x", "type": "u8" }"#,
        r#"{ "name": "flag", "type": "bool" }"#,
        r#"{ "name": "big", "type": "u128" }"#,
        r#"{ "name": "owner", "type": { "bytes": 32 }, "offset": 8 }"#,
        r#"{ "name": "leaf", "type": "u64", "offset": 40 }"#,
        r#"{ "name": "open", "type": "bool", "offset": 48 }"#,
        r#""size": 56"#,
        r#"{ "code": 2006, "name": "WrongAddress", "msg": "An account isn't the address it must be" }"#,
    ] {
        assert!(json.contains(want), "missing {want}\n{json}");
    }
}

/// `enum`, `#[error] enum` and `match`: the interpreter's values, and the
/// errors for a `match` that misses a value and for misuse.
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
    let o = compile_and_interpret(src);
    assert_eq!(o.result, Ok(6011));
    assert_eq!(o.logs, ["0x0, 0x4, 0x5, 0x3, 0x4", "0x64, 0xc8, 0x12c, 0x190, 0x58", "0x1, 0x1770, 0x177a, 0x177b, 0x0", "0x7, 0x0, 0x0, 0x0, 0x0"].map(String::from));

    let cases = [
        ("enum E { A, B, C }\nfn f(e: E) -> u64 { match e { E::A => 1, E::B => 2 } }", "add `E::C`, or a `_ =>` arm"),
        ("fn f(n: u64) -> u64 { match n { 0 => 1, 1 => 2 } }", "add a `_ =>` arm"),
        ("fn f(n: u64) -> u64 { match n { _ => 1, 0 => 2 } }", "this arm is never reached"),
        ("fn f(n: u64) -> u64 { match n { 0 | _ => 1 } }", "can't be joined with `|`"),
        ("fn f(n: u64) -> u64 { match n { 0 => 1, n if n > 2 => 2 } }", "add a `_ =>` arm"),
        ("enum E { A(u64), B }", "variants with data aren't supported yet"),
        ("enum E { A, A }", "two variants named `A`"),
        ("enum E { A = 3, B = 3 }", "are both 3"),
        ("enum E { }", "has no variants"),
        ("enum E { A = 18446744073709551615, B }", "past the largest `u64`"),
        ("#[error]\nenum E { A }\n#[error]\nenum F { B = 6000 }", "error code 6000 (`F::B`) is used twice"),
        ("fn f(n: u64) -> u64 { match n { Some(x) => 1, _ => 2 } }", "patterns with data"),
        ("fn f(n: u64) -> u64 { match n { 1 => 1 2 => 2, _ => 0 } }", "expected `,` or `}`"),
        ("fn f(n: u64) -> u64 { match n { } }", "at least one arm"),
    ];
    for (src, want) in cases {
        let src = format!("{src}\nfn entrypoint() -> u64 {{ 0 }}");
        let e = rattlec::compile(&src).map(|_| ()).expect_err(&src).render();
        assert!(e.contains(want), "{src}\n---\n{e}");
    }
}

/// `for` over ranges: the interpreter's values, and errors.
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
    let o = compile_and_interpret(src);
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.logs, ["0x2d, 0x6, 0xff, 0x19, 0x1", "0x0, 0xb, 0x21, 0x0, 0x0"].map(String::from));
    let cases = [
        ("fn entrypoint() -> u64 { for i in 10 { } 0 }", "`u64` has no `len`"),
        ("fn entrypoint() -> u64 { for i 0..3 { } 0 }", "expected `in`"),
        ("fn entrypoint() -> u64 { for i in 0u8..300 { } 0 }", "300"),
        ("fn entrypoint() -> u64 { let n: u32 = 3; for i in 0u8..n { } 0 }", "u32"),
        ("fn entrypoint() -> u64 { for i in 0..3 { i = 2; } 0 }", "`i`"),
    ];
    for (src, want) in cases {
        let e = rattlec::compile(src).unwrap_err().render();
        assert!(e.contains(want), "{src}\n---\n{e}");
    }
}

/// `[T; N]` struct fields: the interpreter's values, and errors.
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
    let o = compile_and_interpret(src);
    assert!(o.result.is_err());
    assert_eq!(o.logs[..3], ["0x3ed, 0x15, 0xffff, 0x0, 0x1", "0x2, 0x1000000000, 0xab, 0x1, 0x1", "0x68, 0x3, 0x4, 0x0, 0x0"].map(String::from));
    assert!(o.logs[3].contains("index out of bounds"), "{:?}", o.logs);
    let s = "#[repr(C)]\nstruct S { a: [u64; 4] }\n";
    let cases = [
        ("fn entrypoint() -> u64 { let s = S::at(0x300000000); let x = s.a; 0 }", "`a` is an array of 4 `u64`s"),
        ("fn entrypoint() -> u64 { let s = S::at(0x300000000); s.a[0] = true; 0 }", "holds `u64`s but is given a `bool`"),
        ("fn f(s: &S) -> u64 { s.a[0] = 1; 0 }\nfn entrypoint() -> u64 { 0 }", "needs a `&mut S`"),
        ("fn entrypoint() -> u64 { let s = S::at(0x300000000); let i: u32 = 1; s.a[i] }", "an index must be a `usize`"),
        ("fn entrypoint() -> u64 { let mut x = 1; x[0] = 2; 0 }", "element of a struct's array field"),
    ];
    for (src, want) in cases {
        let src = format!("{s}{src}");
        let e = rattlec::compile(&src).map(|_| ()).expect_err(&src).render();
        assert!(e.contains(want), "{src}\n---\n{e}");
    }
    for (src, want) in [
        ("#[repr(C)]\nstruct S { a: [S; 4] }\nfn entrypoint() -> u64 { 0 }", "`S` holds itself"),
        ("#[repr(C)]\nstruct S { a: [u64; 1281] }\nfn entrypoint() -> u64 { 0 }", "1 to 10,240 bytes"),
    ] {
        let e = rattlec::compile(src).unwrap_err().render();
        assert!(e.contains(want), "{src}\n---\n{e}");
    }
}

/// The IDL writes array fields as docs/IDL.md says.
#[test]
fn the_idl_writes_arrays() {
    let src = "#[repr(C)]\nstruct Book { prices: [u64; 4], tag: [u8; 3] }\n#[accounts]\nstruct A { #[writable] book: Account<Book> }\n#[instruction(0)]\nfn f(a: &A) -> u64 { a.book.prices[0] = 1; 0 }\n";
    let json = rattlec::idl_files("p.rt", src, &mut |_| None, "p").unwrap();
    assert!(json.contains(r#"{ "name": "prices", "type": { "array": ["u64", 4] }, "offset": 0 }"#), "{json}");
    assert!(json.contains(r#"{ "name": "tag", "type": { "bytes": 3 }, "offset": 32 }"#), "{json}");
    assert!(json.contains(r#""size": 40"#), "{json}");
}

/// Errors in separate items are all reported, in order, with a count;
/// within one function only the first, as going on there could mislead.
#[test]
fn several_errors_per_run() {
    let parse_errors = "fn c() -> u64 {\n    let y = (1 +;\n    y\n}\n\nfn entrypoint() -> u64 {\n    let z = 1\n    z\n}\n\nfn d() -> u64 {\n    )\n}\n";
    let e = rattlec::compile(parse_errors).unwrap_err();
    assert_eq!(e.more.len(), 2, "{}", e.render());
    assert_eq!((e.pos.line, e.more[0].pos.line, e.more[0].pos.col, e.more[1].pos.line), (2, 7, 14, 12));
    assert!(e.render().ends_with("3 errors"));

    let type_errors = "fn a(x: u64) -> u64 {\n    x + ammount\n}\n\nfn b(x: u64) -> u32 {\n    x\n}\n\nfn entrypoint() -> u64 {\n    let q: bool = 5;\n    nope(1)\n}\n";
    let e = rattlec::compile(type_errors).unwrap_err();
    let lines: Vec<u32> = std::iter::once(&e).chain(&e.more).map(|e| e.pos.line).collect();
    assert_eq!(lines, [2, 5, 10]);
    let text = e.render();
    assert!(text.contains("unknown name `ammount`") && text.contains("returns `u32`") && text.contains("`q` is `bool`"), "{text}");

    // At most ten.
    let many: String = (0..30).map(|i| format!("fn f{i}() -> u64 {{ true }}\n")).collect::<String>() + "fn entrypoint() -> u64 { 0 }\n";
    let e = rattlec::compile(&many).unwrap_err();
    assert_eq!(e.more.len() + 1, 10);
    // A missing `;` points after the line's last token.
    let e = rattlec::compile("fn entrypoint() -> u64 {\n    let y = \"ab\"\n    0\n}\n").unwrap_err();
    assert_eq!((e.pos.line, e.pos.col), (2, 17));
    assert!(e.render().contains("add a `;` here"));
}

/// Rust that Rattle doesn't have yet gets an error that says so, and what
/// to write instead.
#[test]
fn unsupported_rust_says_so() {
    let cases = [
        ("struct S { a: u64 }\nimpl S { fn f(&self) -> u64 { 0 } }", "`impl` blocks aren't supported yet"),
        ("trait T { }", "traits aren't supported yet"),
        ("fn g() -> u64 { let f = |x: u64| x + 1; 0 }", "closures aren't supported yet"),
        ("fn g() -> u64 { let x = 5; if let Ok(v) = x { 1 } else { 0 } }", "`if let` matches an `Option`"),
        ("fn g() -> u64 { while let Ok(v) = 1 { } 0 }", "`while let` matches an `Option`"),
        ("fn g() -> Result<u64, u64> { 0 }", "return a `u64`: 0 for success"),
        ("#[repr(C)]\nstruct S { t: (u64, u64) }", "a struct field can't be a tuple"),
        ("fn g(t: (u64, u64)) -> u64 { t.0 = 1; 0 }", "`t` is not `mut`"),
        ("fn g() -> u64 { let t = (1u64, 2u64); t.1 += 1; 0 }", "`t` is not `mut`"),
        ("fn h() -> (u64, u64) { (1, 2) }\nfn g() -> u64 { h().0 = 1; 0 }", "an element of a tuple variable"),
        ("fn g() -> u64 { let mut t = (1u64, 2u64); t.2 = 1; 0 }", "has no element 2"),
        ("fn g() -> (u128, u128, u64) { (0, 0, 0) }", "at most 4 words"),
        ("fn g() -> (u64, &str) { (0, \"a\") }", "a tuple holds integers"),
        ("fn g() -> u64 { let t = (1u64, 2u64); t.2 }", "has no element 2"),
        ("fn g() -> u64 { let a = [0u64; 4]; a }", "`a` is an array, `[u64; 4]`; use its elements"),
        ("fn g() -> u64 { let a = [0u64; 4]; a[0] = 1; 0 }", "`a` is not `mut`"),
        ("fn g() -> u64 { let a: [u64; 3] = [0; 4]; 0 }", "is declared with 3 elements but is given 4"),
        ("fn g(x: u64) -> u64 { x + [1u64, 2][0] }", "an array value can only start a `let`"),
        ("fn g() -> u64 { let a = [\"x\"; 2]; 0 }", "an array holds integers or `bool`s"),
        ("fn g() -> u64 { 'outer: loop { break; } 0 }", "loop labels aren't supported yet"),
        ("struct W<T> { a: u64 }", "generic structs aren't supported yet"),
        ("struct S { a: u64 }\nfn g() -> u64 { let s = S { a: 1 }; let t = (s, 1u64); 0 }", "a tuple holds"),
        ("type A = u64;", "type aliases aren't supported yet"),
        ("static X: u64 = 1;", "`static` items aren't supported"),
        ("fn g() -> u64 { let x = 1u64; let y = x?; 0 }", "the `?` operator isn't supported yet"),
        ("fn g() -> u64 { unsafe { } 0 }", "`unsafe` isn't needed"),
        ("fn g() -> u64 { let x: u8 = 1; -x }", "`u8` is unsigned and can't be negated"),
    ];
    for (src, want) in cases {
        let src = format!("{src}\nfn entrypoint() -> u64 {{ 0 }}\n");
        let e = rattlec::compile(&src).map(|_| ()).expect_err(&src).render();
        assert!(e.contains(want), "{src}\n---\n{e}");
    }
}

/// The interpreter's panic in a module's file reads as the compiled one's.
#[test]
fn panics_in_module_files_name_the_file() {
    let root = "mod lib;\nfn entrypoint() -> u64 {\n    lib::halve(0)\n}\n";
    let mut read = |name: &str| (name == "src/lib.rt").then(|| "pub fn halve(x: u64) -> u64 {\n    10 / x\n}\n".to_string());
    let (program, _) = rattlec::modules::load("src/main.rt", root, &mut read);
    let o = interp::run(&program.unwrap(), Config::default());
    assert_eq!(o.logs, ["panicked at lib.rt:2:8: attempt to divide by zero"]);
}

/// `rent_minimum` in the interpreter, for rent as configured: 2.0 and 1.0
/// thresholds, and one that isn't a power of two (rounded down).
#[test]
fn rent_minimum_in_the_interpreter() {
    let src = "use sol::*;\nfn entrypoint() -> u64 {\n    log_u64(rent_minimum(0), rent_minimum(165), rent_lamports_per_byte_year(), 0, 0);\n    0\n}\n";
    let program = rattlec::parse_program(src).unwrap();
    rattlec::compile(src).unwrap();
    for (rent, want) in [((3480, 2.0), (890_880u64, 2_039_280u64)), ((2575, 1.0), (329_600, 754_475)), ((1000, 1.5), (192_000, 439_500))] {
        let o = interp::run(&program, Config { rent, ..Config::default() });
        assert_eq!(o.logs, [format!("{:#x}, {:#x}, {:#x}, 0x0, 0x0", want.0, want.1, rent.0)]);
    }
}

/// A loop that only `return` leaves needs no value after it; one with its
/// own `break` still does, and a `break` of a nested loop doesn't count.
#[test]
fn loops_left_only_by_return_diverge() {
    let src = "fn f(n: u64) -> u64 {\n    let mut i = 0u64;\n    loop {\n        i += 1;\n        if i > n { return i; }\n        while i > 100 { break; }\n    }\n}\nfn g(n: u64) -> u64 {\n    if n == 0 { return 1; } else { loop { return 2; } }\n}\nfn entrypoint() -> u64 {\n    f(3) + g(0)\n}\n";
    assert_eq!(compile_and_interpret(src).result, Ok(5));
    let e = rattlec::compile("fn f(n: u64) -> u64 {\n    loop {\n        if n > 2 { break; }\n    }\n}\nfn entrypoint() -> u64 { f(3) }\n").unwrap_err();
    assert!(e.render().contains("`f` must return a `u64`"), "{}", e.render());
}

/// Audit L1: the last 4 KiB of the heap hold what the generated code
/// keeps (argument copies, events, the loaded struct, the walk table); a
/// program with instructions that stores at a constant address there is
/// warned.
#[test]
fn stores_into_the_generated_heap_are_warned() {
    let src = "use sol::*;\n#[accounts]\nstruct A {}\n#[instruction(0)]\nfn f(a: &A, x: u64) -> u64 {\n    store_u64(0x3_0000_7000, x);\n    memcpy(0x3_0000_7f00, 0x3_0000_0000, 8);\n    store_u64(0x3_0000_6ff8, x);\n    0\n}\n";
    let w = rattlec::warnings_files("p.rt", src, &mut |_| None);
    let lines: Vec<u32> = w.iter().map(|e| e.pos.line).collect();
    assert_eq!(lines, [6, 7], "{w:?}");
    assert!(w[0].render().contains("0x3_0000_7000 to 0x3_0000_8000"), "{}", w[0].render());
    // Without generated loading the heap is the program's own.
    let plain = "use sol::*;\nfn entrypoint() -> u64 {\n    store_u64(0x3_0000_7000, 1);\n    0\n}\n";
    assert!(rattlec::warnings_files("p.rt", plain, &mut |_| None).is_empty());
}

/// Audit L2: a vector or slice of a struct with no fields would have
/// u32::MAX elements in 4 bytes (and Borsh refuses such vectors).
#[test]
fn zero_size_elements_are_refused() {
    let arg = "#[repr(C, packed)]\nstruct Empty {}\n#[accounts]\nstruct A {}\n#[instruction(0)]\nfn f(a: &A, v: Vec<Empty>) -> u64 { 0 }\n";
    let e = rattlec::compile(arg).unwrap_err().render();
    assert!(e.contains("`Empty` has no fields"), "{e}");
    let slice = "#[repr(C)]\nstruct Empty {}\nfn entrypoint() -> u64 { Empty::slice_at(0x3_0000_0000, 5).len() }\n";
    let e = rattlec::compile(slice).unwrap_err().render();
    assert!(e.contains("`Empty` has no fields"), "{e}");
}

/// Audit I3: the arguments listed for seeds are the first 16 that can be
/// seeds, which can reach past the 16th argument; `check` uses the same
/// list as the dispatcher.
#[test]
fn seed_arguments_are_counted_as_the_dispatcher_lists_them() {
    let skipped: String = (0..16).map(|i| format!("o{i}: &P, ")).collect();
    let src = format!("#[repr(C)]\nstruct P {{ x: u64 }}\n#[accounts]\nstruct A {{ #[seeds(\"p\", args.key)] p: Account<P> }}\n#[instruction(0)]\nfn f(a: &A, {skipped}key: u64) -> u64 {{ 0 }}\n");
    rattlec::compile(&src).unwrap_or_else(|e| panic!("{}", e.render()));
    let many: String = (0..16).map(|i| format!("n{i}: u8, ")).collect();
    let src = src.replace(&skipped, &many);
    let e = rattlec::compile(&src).unwrap_err().render();
    assert!(e.contains("only the first 16 arguments that can be seeds"), "{e}");
}

/// The type of a block's value sees the block's own `let`s: `if let`
/// binds its value in one, and a compound assignment types its right side
/// before it runs.
#[test]
fn a_block_value_is_typed_with_its_lets() {
    let src = r#"
#[repr(C)]
struct P { v: [u32; 2] }
#[repr(C)]
struct S { a: u32 }
fn entrypoint() -> u64 {
    let s = S::at(0x300000000);
    let p = P::at(0x300000010);
    p.v[1] = 70000;
    s.a += { let q = p; q.v[1] };
    let o: Option<u32> = Some(5);
    s.a += if let Some(x) = o { x } else { 1 };
    s.a as u64
}
"#;
    let o = compile_and_interpret(src);
    assert_eq!(o.result, Ok(70005), "{:?}", o.logs);
}

/// `for x in s` over a slice, a local array, an array of structs, a `List`
/// and a `[u8; N]`: each element in order, a struct one by reference.
#[test]
fn for_goes_over_slices_arrays_and_lists() {
    let src = r#"
use sol::*;
#[repr(C)]
struct O { p: u64 }
#[repr(C)]
struct M { xs: [O; 3], ys: List<u32, 4>, b: [u8; 3] }
fn sum(os: &[O]) -> u64 { let mut s = 0; for o in os { s += o.p; } s }
fn entrypoint() -> u64 {
    let m = M::at(0x300000000);
    m.xs[0].p = 1;
    m.xs[2].p = 5;
    m.ys.push(7);
    m.ys.push(8);
    m.b[1] = 4;
    let a = [3u64, 4, 5];
    let mut t = 0;
    for x in a { t += x; }
    let mut l = 0;
    for y in m.ys { if y == 7 { continue; } l += y as u64; }
    let mut c = 0;
    for _ in m.b { c += 1; }
    let mut bb = 0;
    for v in m.b { bb += v as u64; }
    for o in m.xs { o.p += 1; }
    log_u64(sum(m.xs), t, l, c, bb);
    0
}
"#;
    let o = compile_and_interpret(src);
    assert_eq!(o.result, Ok(0), "{:?}", o.logs);
    assert_eq!(o.logs, ["0x9, 0xc, 0x8, 0x3, 0x4"]);
}

/// Audit of e53de27, LOW: the builtins only the compiler's own Rattle uses
/// (`sol::__addr`, `sol::__assert`) can't be called from a program, in an
/// inline module either, and bad arguments to them are errors, not a crash.
#[test]
fn internal_builtins_are_refused_everywhere() {
    for src in [
        "mod m { pub fn g() -> u64 { sol::__addr(1) } }\nfn entrypoint() -> u64 { m::g() }",
        "mod m { pub fn g() { sol::__assert(true); } }\nfn entrypoint() -> u64 { m::g(); 0 }",
        "mod m { pub fn g() { sol::__assert(true, 7); } }\nfn entrypoint() -> u64 { m::g(); 0 }",
        "mod m { mod n { pub fn g() -> u64 { sol::__addr() } } }\nfn entrypoint() -> u64 { 0 }",
        "fn entrypoint() -> u64 { sol::__assert(1 == 1); 0 }",
    ] {
        let r = std::panic::catch_unwind(|| rattlec::compile(src).map(|_| ()));
        let Ok(r) = r else { panic!("the compiler panicked on\n{src}") };
        let e = r.expect_err(src).render();
        assert!(e.contains("`sol` has no `__"), "{src}\n---\n{e}");
    }
}

/// Audit of e53de27, LOW: a list method's own names can't capture a
/// program's (`__a0`, `__l` were bound over the arguments), and `l[i] = v`
/// evaluates the value before the index, as Rust does.
#[test]
fn list_methods_capture_no_names() {
    let src = r#"
use sol::*;
#[repr(C)]
struct B { prices: List<u64, 4> }
fn tick(k: u64, v: u64) -> u64 { log_u64(k, 0, 0, 0, 0); v }
fn entrypoint() -> u64 {
    let b = B::at(0x300000000);
    let l: u64 = 5;
    b.prices.push(l);
    let a0: u64 = 42;
    b.prices.set(0, a0);
    let a1: u64 = 0;
    b.prices.push(a1 + 9);
    b.prices[tick(1, 1)] = tick(2, 7);
    log_u64(b.prices[0], b.prices[1], b.prices.len(), 0, 0);
    0
}
"#;
    let o = compile_and_interpret(src);
    assert_eq!(o.result, Ok(0), "{:?}", o.logs);
    assert_eq!(o.logs, ["0x2, 0x0, 0x0, 0x0, 0x0", "0x1, 0x0, 0x0, 0x0, 0x0", "0x2a, 0x7, 0x2, 0x0, 0x0"]);
}

/// Audit of e53de27, LOW: a `&[S; N]` parameter holds N elements: given a
/// slice of another length, the function stops before its body runs. And
/// a `&[S]` where a `&mut [S]` is needed says which is which.
#[test]
fn an_array_parameter_has_its_length() {
    let src = r#"
use sol::*;
#[repr(C)]
struct O { p: u64 }
#[repr(C)]
struct M { two: [O; 2], three: [O; 3] }
fn last(xs: &[O; 3]) -> u64 { log_u64(1, 0, 0, 0, 0); xs[2].p }
fn entrypoint() -> u64 {
    let m = M::at(0x300000000);
    m.three[2].p = 9;
    log_u64(last(m.three), 0, 0, 0, 0);
    last(m.two)
}
"#;
    let o = compile_and_interpret(src);
    assert_eq!(o.logs[..2], ["0x1, 0x0, 0x0, 0x0, 0x0", "0x9, 0x0, 0x0, 0x0, 0x0"].map(String::from), "{:?}", o.logs);
    assert_eq!(o.logs.len(), 3, "{:?}", o.logs);
    assert!(o.logs[2].contains("`xs` is a `&[O; 3]` but has another length"), "{:?}", o.logs);
    let bad = "#[repr(C)]\nstruct O { p: u64 }\nfn f(xs: &mut [O]) { xs[0].p = 1; }\nfn g(xs: &[O]) { f(xs); }\nfn entrypoint() -> u64 { 0 }";
    let e = rattlec::compile(bad).unwrap_err().render();
    assert!(e.contains("&mut [O]"), "{e}");
}

/// Audit of e53de27, LOW: a struct with no fields can't be held in place
/// (in a field, an array or a `List`): its elements would have no size.
#[test]
fn a_struct_without_fields_is_not_held() {
    for field in ["e: E", "es: [E; 2]", "es: List<E, 2>"] {
        let src = format!("#[repr(C)]\nstruct E {{}}\n#[repr(C)]\nstruct B {{ x: u64, {field} }}\nfn entrypoint() -> u64 {{ B::SIZE }}");
        let e = rattlec::compile(&src).map(|_| ()).expect_err(&src).render();
        assert!(e.contains("`E` has no fields, so `B` can't hold it"), "{src}\n---\n{e}");
    }
}

/// Audit of e53de27, INFO: sizes of structs held in place can't overflow:
/// a `List` of structs holds at most 10,240 bytes, as any `List` does, and
/// a struct is at most 10 MiB, the most an account can hold.
#[test]
fn held_struct_sizes_are_bounded() {
    let big = "#[repr(C)]\nstruct A { x: [u64; 1280] }\n";
    for (decl, want) in [
        ("#[repr(C)]\nstruct B { l: List<A, 2> }", "a `List` holds at most 10,240 bytes"),
        ("#[repr(C)]\nstruct B { a: [A; 1100] }", "`B` is more than 10 MiB"),
        ("#[repr(C)]\nstruct B { a: [A; 1000] }\n#[repr(C)]\nstruct C { b: [B; 10000] }\n#[repr(C)]\nstruct D { c: [C; 10000] }\n#[repr(C)]\nstruct E { d: [D; 10000] }", "is more than 10 MiB"),
    ] {
        let src = format!("{big}{decl}\nfn entrypoint() -> u64 {{ 0 }}");
        let r = std::panic::catch_unwind(|| rattlec::compile(&src).map(|_| ()));
        let Ok(r) = r else { panic!("the compiler panicked on\n{src}") };
        let e = r.expect_err(&src).render();
        assert!(e.contains(want), "{src}\n---\n{e}");
    }
}

/// Audit of 68f5dd0/daf1d80, LOW: names starting with `__` belong to the
/// compiler's own code (a `for` loop's index, `if let`'s value, a list
/// method's), so a program can't use one: `__each0 = 0` in a `for` body
/// reset the loop.
#[test]
fn names_starting_with_two_underscores_are_reserved() {
    for src in [
        "fn entrypoint() -> u64 { let a = [1u64, 2, 3]; let mut n = 0; for x in a { n += x; if n > 100 { break; } __each0 = 0; } n }",
        "fn entrypoint() -> u64 { let a = [1u64, 2]; let mut n = 0; for x in a { n += __each0; } n }",
        "fn entrypoint() -> u64 { for i in 0..3 { __for0 = 0; } 0 }",
        "fn entrypoint() -> u64 { let __opt1_2: u64 = 1; __opt1_2 }",
        "fn __helper() -> u64 { 1 }\nfn entrypoint() -> u64 { __helper() }",
        "#[repr(C)]\nstruct S { __x: u64 }\nfn entrypoint() -> u64 { 0 }",
    ] {
        let e = rattlec::compile(src).map(|_| ()).expect_err(src).render();
        assert!(e.contains("names starting with `__` are the compiler's own"), "{src}\n---\n{e}");
    }
}

/// 0.5.0, the optimizer's address-taken rule: a function that takes the
/// address of a local array (to index it) used to
/// keep every slot in memory. Now only the array's own slots are left
/// alone, and its other locals can still live in r6..r9.
#[test]
fn a_local_array_leaves_the_other_slots_to_the_optimizer() {
    let src = "
fn entrypoint() -> u64 {
    let mut a = [0u64; 4];
    let mut n: u64 = 0;
    let mut k: u64 = 0;
    while k < 4 { a[k] = k * 3; n += k; k += 1; }
    let mut s: u64 = 0;
    for x in a { s += x; }
    if s + n == 24 { 0 } else { 1 }
}";
    let out = rattlec::compile_to_output(src).unwrap();
    let start = out.functions.iter().find(|(n, _)| n == "entrypoint").unwrap().1;
    let end = out.functions.iter().map(|f| f.1).filter(|&p| p > start).min().unwrap_or(out.text.len());
    let saved = out.text[start..end].iter().filter(|i| (6..=9).contains(&i.dst) || (6..=9).contains(&i.src)).count();
    assert!(saved > 0, "no local of `entrypoint` was kept in r6..r9");
}

/// Audit of 482d38e, R1: the stack is the compiler's own, and more
/// functions now keep slots in registers or forget stores to them, so a
/// constant address in the stack region, given to a builtin that reads or
/// writes memory or to `S::at`, is an error.
#[test]
fn a_constant_stack_address_is_refused() {
    for src in [
        "use sol::*;\nfn entrypoint() -> u64 { store_u64(0x2_0000_0ff8, 1); 0 }",
        "use sol::*;\nfn entrypoint() -> u64 { load_u64(0x2_0000_0000 + 8) }",
        "use sol::*;\nconst FRAME: u64 = 0x2_0000_1000;\nfn entrypoint() -> u64 { memcpy(0x3_0000_0000, FRAME - 8, 8); 0 }",
        "#[repr(C)]\nstruct S { a: u64 }\nfn entrypoint() -> u64 { let s = S::at(0x2_0000_0f00); s.a }",
        "use sol::*;\nfn entrypoint() -> u64 { let x = u64::slice_at(0x2_0000_0f00 as u64, 2); x[0] }",
        // Audit of 76af404..17ae5b5, bug 1: memcmp writes its result at its
        // fourth argument.
        "use sol::*;\nfn entrypoint() -> u64 { memcmp(0x3_0000_0000, 0x3_0000_0000, 8, 0x2_0000_0ff8); 0 }",
        "use sol::*;\nfn entrypoint() -> u64 { try_find_program_address(0x3_0000_0000, 1, 0x3_0000_0100, 0x3_0000_0200, 0x2_0000_0ff8); 0 }",
    ] {
        let e = rattlec::compile(src).map(|_| ()).expect_err(src).render();
        assert!(e.contains("is in the stack"), "{src}\n---\n{e}");
    }
    // The heap and the input are fine, and so is an address past the
    // stack's frames, where nothing is mapped (it faults when run).
    rattlec::compile("use sol::*;\nfn entrypoint() -> u64 { store_u64(0x3_0000_0000, 1); load_u64(0x4_0000_0000) }").unwrap();
    rattlec::compile("use sol::*;\nfn entrypoint() -> u64 { store_u128(0x2_a737_ea27, 1); 0 }").unwrap();
    // Only addresses are checked: a value, a byte or a length that happens
    // to be in the stack's range is just a number.
    for src in [
        "use sol::*;\nfn entrypoint() -> u64 { store_u64(0x3_0000_0000 + 24, 8589934592u64); 0 }",
        "use sol::*;\nfn entrypoint() -> u64 { store_u128(0x3_0000_0000, 0x2_0000_0010); 0 }",
        "use sol::*;\nfn entrypoint() -> u64 { memcpy(0x3_0000_0000, 0x3_0000_0100, 0x2_0000_0000); 0 }",
        "use sol::*;\nfn entrypoint() -> u64 { let x = u64::slice_at(0x3_0000_0000, 0x2_0000_0000); x.len() }",
    ] {
        rattlec::compile(src).unwrap_or_else(|e| panic!("{src}\n---\n{}", e.render()));
    }
}

/// 0.5.0's struct values: what is refused, and with what message.
#[test]
fn struct_value_misuse_is_refused() {
    let types = "use sol::*;\n#[repr(C)]\nstruct P { x: u64, y: u64 }\n#[repr(C)]\nstruct Huge { a: [u8; 300] }\n#[repr(C)]\nstruct WithArray { n: u64, a: [u64; 4] }\n#[repr(C)]\nstruct Empty {}\n";
    for (body, want) in [
        ("fn entrypoint() -> u64 { let p = P { x: 1 }; p.x }", "doesn't give `y`"),
        ("fn entrypoint() -> u64 { let p = P { x: 1, y: 2, z: 3 }; p.x }", "has no field `z`"),
        ("fn entrypoint() -> u64 { let p = P { x: 1, x: 2, y: 3 }; p.x }", "`x` is given twice"),
        ("fn entrypoint() -> u64 { let p = P { x: 1, y: 2 }; p.x = 5; p.x }", "can't change"),
        ("fn f(p: &mut P) {}\nfn entrypoint() -> u64 { let p = P { x: 1, y: 2 }; f(&mut p); 0 }", "is not `mut`"),
        ("fn entrypoint() -> u64 { let p = P { x: 1, y: 2 }; p = P { x: 3, y: 4 }; 0 }", "is not `mut`"),
        ("fn entrypoint() -> u64 { let h = Huge::zeroed(); 0 }", "a struct value is at most 256"),
        ("fn entrypoint() -> u64 { let w = WithArray { n: 1, a: 0 }; 0 }", "start from `WithArray::zeroed()`"),
        ("fn entrypoint() -> u64 { let e = Empty::zeroed(); 0 }", "has no fields"),
        ("fn entrypoint() -> u64 { let p = P { x: 1, y: 2 }; let t = (p, 1u64); 0 }", "a tuple holds"),
        ("fn entrypoint() -> u64 { let p = P { x: 1, y: 2 }; let o = Some(p); 0 }", "is not supported"),
        ("fn entrypoint() -> u64 { let p = P { x: 1, y: 2 }; let q = P { x: 1, y: 2 }; if p == q { 1 } else { 0 } }", "compare"),
        ("fn entrypoint() -> u64 { let r = P::at(0x3_0000_0000); let v: P = r; v.x }", "read the value it points at with `*`"),
        ("fn entrypoint() -> u64 { let q = Q { x: 1 }; 0 }", "unknown type `Q`"),
        ("fn f(p: Q) {}\nfn entrypoint() -> u64 { 0 }", "unknown type `Q`"),
        ("fn entrypoint() -> u64 { let p = P { x: 1, y: 2 }; log_u64(p, 0, 0, 0, 0); 0 }", "can't go here"),
        ("fn entrypoint() -> P { P { x: 1, y: 2 } }", "the entry point must be"),
        ("fn entrypoint() -> u64 { let p = P { x: 1, y: 2 }; let n = *p; 0 }", "`*` reads a struct through a reference"),
        ("fn entrypoint() -> u64 { let mut p = P { x: 1, y: 2 }; p += P { x: 1, y: 1 }; 0 }", "only be assigned with `=`"),
    ] {
        let src = format!("{types}{body}");
        let e = rattlec::compile(&src).map(|_| ()).expect_err(body).render();
        assert!(e.contains(want), "{body}\n---\n{e}");
    }
}

/// Every builtin says which of its arguments are addresses, so the check of
/// constant stack addresses can't miss one.
#[test]
fn every_builtin_lists_its_addresses() {
    for name in rattlec::codegen::BUILTIN_NAMES {
        assert!(rattlec::codegen::address_args(name).is_some(), "`{name}` has no entry in `address_args`");
    }
}

/// Audit of 76af404..17ae5b5, bug 2: a reference into a struct value in a
/// frame can't outlive it (Rust's E0515), however it travels.
#[test]
fn a_reference_into_a_frame_cant_outlive_it() {
    let types = "use sol::*;\n#[repr(C)]\nstruct P { x: u64, y: u64 }\n#[repr(C)]\nstruct O { inner: P, n: u64 }\n#[repr(C)]\nstruct H { r: &mut P }\n";
    for (body, want) in [
        ("fn f() -> &mut P { let mut p = P { x: 1, y: 2 }; &mut p }\nfn entrypoint() -> u64 { f().x }", "returns a reference into `p`"),
        ("fn f() -> &mut P { let mut p = P { x: 1, y: 2 }; let r = &mut p; r }\nfn entrypoint() -> u64 { f().x }", "returns a reference into `p`"),
        ("fn f() -> &mut P { let mut p = P { x: 1, y: 2 }; return &mut p; }\nfn entrypoint() -> u64 { f().x }", "returns a reference into `p`"),
        ("fn f() -> (&mut P, u64) { let mut p = P { x: 1, y: 2 }; (&mut p, 1) }\nfn entrypoint() -> u64 { f().1 }", "returns a reference into `p`"),
        ("fn f() -> &mut P { let mut o = O { inner: P { x: 1, y: 2 }, n: 0 }; o.inner }\nfn entrypoint() -> u64 { f().x }", "returns a reference into `o`"),
        ("fn f(mut p: P) -> &mut P { &mut p }\nfn entrypoint() -> u64 { 0 }", "returns a reference into `p`"),
        ("fn entrypoint() -> u64 { let r = { let mut p = P { x: 1, y: 2 }; &mut p }; r.x }", "doesn't live past this block"),
        ("fn entrypoint() -> u64 { let mut r = P::at(0x3_0000_0000); { let mut p = P { x: 1, y: 2 }; r = &mut p; } r.x }", "`r` outlives `p`"),
        ("fn entrypoint() -> u64 { let mut p = P { x: 1, y: 2 }; H::at(0x3_0000_0000).r = &mut p; 0 }", "in memory, where it would outlive it"),
        ("fn keep(h: &mut H, p: &mut P) { h.r = p; }\nfn entrypoint() -> u64 { let mut p = P { x: 1, y: 2 }; keep(H::at(0x3_0000_0000), &mut p); 0 }", "`keep` can keep this reference in memory"),
        ("fn keep(h: &mut H, p: &mut P) { h.r = p; }\nfn pass(p: &mut P) { keep(H::at(0x3_0000_0000), p); }\nfn entrypoint() -> u64 { let mut p = P { x: 1, y: 2 }; pass(&mut p); 0 }", "`pass` can keep this reference in memory"),
        // Re-check of 72508da, bypass A: a block's value naming a local
        // declared in it.
        ("fn f() -> &mut P { let mut p = P { x: 1, y: 2 }; { let r = &mut p; r } }\nfn entrypoint() -> u64 { f().x }", "returns a reference into `p`"),
        ("fn f() -> &mut P { let mut p = P { x: 1, y: 2 }; let x = { let r = &mut p; r }; x }\nfn entrypoint() -> u64 { f().x }", "returns a reference into `p`"),
        ("fn f() -> &mut P { let mut p = P { x: 1, y: 2 }; return { let r = &mut p; r }; }\nfn entrypoint() -> u64 { f().x }", "returns a reference into `p`"),
        ("fn f(c: bool) -> &mut P { let mut p = P { x: 1, y: 2 }; if c { let r = &mut p; r } else { P::at(0x3_0000_0000) } }\nfn entrypoint() -> u64 { f(true).x }", "returns a reference into `p`"),
        ("fn f(c: u64) -> &mut P { let mut p = P { x: 1, y: 2 }; match c { 0 => { let r = &mut p; r } _ => P::at(0x3_0000_0000) } }\nfn entrypoint() -> u64 { f(0).x }", "returns a reference into `p`"),
        ("fn g(q: &mut P) -> &mut P { q }\nfn f() -> &mut P { let mut p = P { x: 1, y: 2 }; g({ let s = &mut p; s }) }\nfn entrypoint() -> u64 { f().x }", "returns a reference into `p`"),
        ("fn entrypoint() -> u64 { let mut p = P { x: 1, y: 2 }; H::at(0x3_0000_0000).r = { let r = &mut p; r }; 0 }", "in memory, where it would outlive it"),
        ("fn entrypoint() -> u64 { let mut r = P::at(0x3_0000_0000); { let mut b = P { x: 1, y: 2 }; r = { let s = &mut b; s }; } r.x }", "`r` outlives `b`"),
        ("fn keep(h: &mut H, p: &mut P) { h.r = { let q = p; q }; }\nfn entrypoint() -> u64 { let mut p = P { x: 1, y: 2 }; keep(H::at(0x3_0000_0000), &mut p); 0 }", "`keep` can keep this reference in memory"),
        // Re-check of c6e39d2, bypass C: a loop reading a variable before
        // the assignment that, on the pass before, gave it the frame.
        ("fn f() -> &mut P { let mut p = P { x: 1, y: 2 }; let mut r = P::at(0x3_0000_0000); let mut s = P::at(0x3_0000_0000); let mut i = 0u64; while i < 2 { s = r; r = &mut p; i += 1; } s }\nfn entrypoint() -> u64 { f().x }", "returns a reference into `p`"),
        ("fn entrypoint() -> u64 { let mut p = P { x: 1, y: 2 }; let h = H::at(0x3_0000_0100); let mut r = P::at(0x3_0000_0000); let mut i = 0u64; while i < 2 { h.r = r; r = &mut p; i += 1; } p.x }", "in memory, where it would outlive it"),
        ("fn keep(h: &mut H, a: &mut P, b: &mut P) { let mut r = a; let mut i = 0u64; while i < 2 { h.r = r; r = b; i += 1; } }\nfn entrypoint() -> u64 { let mut p = P { x: 1, y: 2 }; keep(H::at(0x3_0000_0100), P::at(0x3_0000_0000), &mut p); p.x }", "`keep` can keep this reference in memory"),
        ("fn f() -> &mut P { let mut p = P { x: 1, y: 2 }; let mut r = P::at(0x3_0000_0000); let mut s = P::at(0x3_0000_0000); let mut t = P::at(0x3_0000_0000); loop { s = t; t = r; r = &mut p; if s.x == 1 { break; } } s }\nfn entrypoint() -> u64 { f().x }", "returns a reference into `p`"),
        ("fn f() -> &mut P { let mut p = P { x: 1, y: 2 }; let mut r = P::at(0x3_0000_0000); let mut s = P::at(0x3_0000_0000); let mut i = 0u64; while i < 2 { let mut j = 0u64; while j < 2 { s = r; j += 1; } r = &mut p; i += 1; } s }\nfn entrypoint() -> u64 { f().x }", "returns a reference into `p`"),
        ("fn f() -> (&mut P, u64) { let mut p = P { x: 1, y: 2 }; let mut t = (P::at(0x3_0000_0000), 0u64); let mut r = P::at(0x3_0000_0000); let mut i = 0u64; while i < 2 { t.0 = r; r = &mut p; i += 1; } t }\nfn entrypoint() -> u64 { f().1 }", "returns a reference into `p`"),
        // Bypass B: `if let` as an expression.
        ("fn f() -> &mut P { let mut p = P { x: 1, y: 2 }; if let Some(r) = Some(&mut p) { r } else { P::at(0x3_0000_0000) } }\nfn entrypoint() -> u64 { f().x }", "returns a reference into `p`"),
        ("fn f() -> &mut P { let mut p = P { x: 1, y: 2 }; let x = if let Some(r) = Some(&mut p) { r } else { P::at(0x3_0000_0000) }; x }\nfn entrypoint() -> u64 { f().x }", "returns a reference into `p`"),
        ("fn f() -> &mut P { let mut p = P { x: 1, y: 2 }; return if let Some(r) = Some(&mut p) { r } else { P::at(0x3_0000_0000) }; }\nfn entrypoint() -> u64 { f().x }", "returns a reference into `p`"),
        ("fn entrypoint() -> u64 { let mut p = P { x: 1, y: 2 }; H::at(0x3_0000_0000).r = if let Some(r) = Some(&mut p) { r } else { P::at(0x3_0000_0000) }; 0 }", "in memory, where it would outlive it"),
        ("fn keep(h: &mut H, p: &mut P) { h.r = if let Some(r) = Some(p) { r } else { P::at(0x3_0000_0000) }; }\nfn entrypoint() -> u64 { let mut p = P { x: 1, y: 2 }; keep(H::at(0x3_0000_0000), &mut p); 0 }", "`keep` can keep this reference in memory"),
    ] {
        let src = format!("{types}{body}");
        let e = rattlec::compile(&src).map(|_| ()).expect_err(body).render();
        assert!(e.contains(want), "{body}\n---\n{e}");
    }
    // What stays in the frame, or points elsewhere, is fine.
    for body in [
        "fn nudge(p: &mut P) { p.x += 1; }\nfn entrypoint() -> u64 { let mut p = P { x: 1, y: 2 }; nudge(&mut p); let r = &mut p; r.y = 3; p.x + p.y }",
        "fn id(p: &mut P) -> &mut P { p }\nfn entrypoint() -> u64 { let mut p = P { x: 1, y: 2 }; let r = id(&mut p); r.x }",
        "fn first(h: &mut H) -> &mut P { h.r }\nfn entrypoint() -> u64 { let h = H::at(0x3_0000_0000); h.r = P::at(0x3_0000_0100); first(h).x }",
        "fn keep(h: &mut H, p: &mut P) { h.r = p; }\nfn entrypoint() -> u64 { keep(H::at(0x3_0000_0000), P::at(0x3_0000_0100)); 0 }",
        "fn entrypoint() -> u64 { let mut p = P { x: 1, y: 2 }; let mut r = P::at(0x3_0000_0000); r = &mut p; { let s = &mut p; s.x = 4; } r.x }",
    ] {
        let src = format!("{types}{body}");
        rattlec::compile(&src).unwrap_or_else(|e| panic!("{body}\n---\n{}", e.render()));
    }
}

/// Audit nit: an instruction whose padded arguments fill the dispatcher's
/// frame says which, and how to keep them out of it.
#[test]
fn padded_arguments_that_fill_the_frame_are_named() {
    let args: Vec<String> = (0..16).map(|i| format!("p{i}: &Big")).collect();
    let src = format!(
        "use sol::*;\n#[accounts]\nstruct Nothing {{}}\n#[repr(C)]\nstruct Big {{ a: u8, b: [u64; 30] }}\n#[instruction(1)]\nfn many(a: &Nothing, {}) -> u64 {{ p0.b[0] }}\n",
        args.join(", ")
    );
    let e = rattlec::compile(&src).map(|_| ()).expect_err("16 copies of 248 bytes").render();
    assert!(e.contains("`p0` (a `Big`, 248 bytes), `p1` (a `Big`"), "{e}");
    assert!(e.contains("mark `Big` `#[repr(C, packed)]`"), "{e}");
    // 13 fit, as before.
    let src = src.replace(&format!(", {}", args[13..].join(", ")), "");
    rattlec::compile(&src).unwrap_or_else(|e| panic!("{}", e.render()));
}

/// Re-check of 72508da: references into a frame wrapped in random nests of
/// blocks, `if`s, `if let`s, `match`es, tuples and calls, at each place one
/// could escape, are all refused; the same nests around a reference to
/// memory all compile.
#[test]
fn wrapped_frame_references_are_refused() {
    let types = "use sol::*;\n#[repr(C)]\nstruct P { x: u64, y: u64 }\n#[repr(C)]\nstruct H { r: &mut P }\nfn id(q: &mut P) -> &mut P { q }\n";
    let mut seed: u64 = 0x5eed;
    let mut next = |n: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    let elsewhere = "P::at(0x3_0000_0200)";
    for case in 0..600 {
        let mut shape = Vec::new();
        for _ in 0..1 + next(3) {
            shape.push(next(7));
        }
        let sink = next(6);
        let wrap = |x: &str| -> String {
            let mut w = x.to_string();
            for (k, s) in shape.iter().enumerate() {
                w = match s {
                    0 => format!("{{ let r{k} = {w}; r{k} }}"),
                    1 => format!("if load_u8(0x3_0000_0000) == 1 {{ {w} }} else {{ {elsewhere} }}"),
                    2 => format!("if let Some(r{k}) = Some({w}) {{ r{k} }} else {{ {elsewhere} }}"),
                    3 => format!("match load_u64(0x3_0000_0008) {{ 0 => {{ {w} }} _ => {elsewhere} }}"),
                    4 => format!("id({w})"),
                    5 => format!("{{ let t{k} = ({w}, 1u64); t{k}.0 }}"),
                    _ => format!("if load_u8(0x3_0000_0001) == 0 {{ {elsewhere} }} else {{ let s{k} = {w}; s{k} }}"),
                };
            }
            w
        };
        let program = |x: &str, frame: bool| -> String {
            let w = wrap(x);
            let body = match sink {
                0 => format!("fn f() -> &mut P {{ let mut p = P {{ x: 1, y: 2 }}; {w} }}\nfn entrypoint() -> u64 {{ f().x }}"),
                1 => format!("fn f() -> &mut P {{ let mut p = P {{ x: 1, y: 2 }}; return {w}; }}\nfn entrypoint() -> u64 {{ f().x }}"),
                2 => format!("fn f() -> &mut P {{ let mut p = P {{ x: 1, y: 2 }}; let z = {w}; z }}\nfn entrypoint() -> u64 {{ f().x }}"),
                3 => format!("fn entrypoint() -> u64 {{ let mut p = P {{ x: 1, y: 2 }}; H::at(0x3_0000_0100).r = {w}; p.x }}"),
                4 => format!("fn entrypoint() -> u64 {{ let mut r = P::at(0x3_0000_0300); {{ let mut p = P {{ x: 1, y: 2 }}; r = {w}; p.y = 0; }} r.x }}"),
                // The parameter, stored: refused when given the frame.
                _ => format!(
                    "fn keep(h: &mut H, p: &mut P) {{ h.r = {}; }}\nfn entrypoint() -> u64 {{ let mut p = P {{ x: 1, y: 2 }}; keep(H::at(0x3_0000_0100), {}); p.x }}",
                    wrap("p"),
                    if frame { "&mut p" } else { elsewhere }
                ),
            };
            format!("{types}{body}")
        };
        let bad = program("&mut p", true);
        let e = rattlec::compile(&bad).map(|_| ()).expect_err(&format!("case {case}: compiles\n{bad}")).render();
        let why = ["returns a reference into `p`", "outlives `p`", "where it would outlive it", "`keep` can keep this reference"];
        assert!(why.iter().any(|w| e.contains(w)), "case {case}: refused for another reason\n{bad}\n---\n{e}");
        let good = program(elsewhere, false);
        if let Err(e) = rattlec::compile(&good) {
            panic!("case {case}: refused\n{good}\n---\n{}", e.render());
        }
    }
}

/// Re-check of c6e39d2, bypass C: a reference into the frame handed along
/// a chain of variables in a loop, assigned in any order (so it reaches
/// the end only passes later), in loops in loops, is refused wherever it
/// escapes; the same chain from memory compiles.
#[test]
fn loop_carried_frame_references_are_refused() {
    let types = "use sol::*;\n#[repr(C)]\nstruct P { x: u64, y: u64 }\n#[repr(C)]\nstruct H { r: &mut P }\n";
    let mut seed: u64 = 0xc0ffee;
    let mut next = |n: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    let elsewhere = "P::at(0x3_0000_0200)";
    for case in 0..400 {
        let k = 2 + next(4) as usize;
        // `v{i+1} = v{i}` for each link, and the source into `v0`, in a
        // random order; some in a loop of their own.
        let mut steps: Vec<String> = (0..k - 1).map(|i| format!("v{} = v{i};", i + 1)).collect();
        steps.push("v0 = @SRC;".to_string());
        for i in (1..steps.len()).rev() {
            let j = next(i as u64 + 1) as usize;
            steps.swap(i, j);
        }
        let body: Vec<String> = steps
            .into_iter()
            .map(|s| if next(4) == 0 { format!("let mut j = 0u64; while j < 2 {{ {s} j += 1; }}") } else { s })
            .collect();
        let (open, close) = match next(3) {
            0 => ("let mut i = 0u64; while i < 3 { ", " i += 1; }"),
            1 => ("let mut i = 0u64; loop { ", " i += 1; if i == 3 { break; } }"),
            _ => ("let mut i = 0u64; while i < 3 { let mut m = 0u64; while m < 1 { ", " m += 1; } i += 1; }"),
        };
        let lets: String = (0..k).map(|i| format!("let mut v{i} = P::at(0x3_0000_0000); ")).collect();
        let lp = format!("{lets}{open}{}{close}", body.join(" "));
        let last = format!("v{}", k - 1);
        let sink = next(3);
        let program = |src: &str, frame: bool| -> String {
            let lp = lp.replace("@SRC", src);
            let body = match sink {
                0 => format!("fn f() -> &mut P {{ let mut p = P {{ x: 1, y: 2 }}; {lp} {last} }}\nfn entrypoint() -> u64 {{ f().x }}"),
                1 => format!("fn entrypoint() -> u64 {{ let mut p = P {{ x: 1, y: 2 }}; {lp} H::at(0x3_0000_0100).r = {last}; p.x }}"),
                _ => format!(
                    "fn keep(h: &mut H, q: &mut P) {{ {} h.r = {last}; }}\nfn entrypoint() -> u64 {{ let mut p = P {{ x: 1, y: 2 }}; keep(H::at(0x3_0000_0100), {}); p.x }}",
                    lp.replace("&mut p", "q"),
                    if frame { "&mut p" } else { elsewhere }
                ),
            };
            format!("{types}{body}")
        };
        let bad = program("&mut p", true);
        let e = rattlec::compile(&bad).map(|_| ()).expect_err(&format!("case {case}: compiles\n{bad}")).render();
        let why = ["returns a reference into `p`", "where it would outlive it", "`keep` can keep this reference"];
        assert!(why.iter().any(|w| e.contains(w)), "case {case}: refused for another reason\n{bad}\n---\n{e}");
        let good = program(elsewhere, false);
        if let Err(e) = rattlec::compile(&good) {
            panic!("case {case}: refused\n{good}\n---\n{}", e.render());
        }
    }
}

/// Re-check of 2d9599d, gap D: a chain of any length in a loop, its links
/// in reverse, so each pass carries the reference one link further: no
/// number of passes is too many. And a large function that is fine
/// compiles quickly.
#[test]
fn long_loop_carried_chains_are_refused() {
    let types = "use sol::*;\n#[repr(C)]\nstruct P { x: u64, y: u64 }\n";
    let chain = |n: usize, src: &str| -> String {
        let lets: String = (0..=n).map(|i| format!("let mut a{i} = P::at(0x3_0000_0000); ")).collect();
        let links: String = (0..n).map(|i| format!("a{i} = a{}; ", i + 1)).collect();
        format!("{types}fn f() -> &mut P {{ let mut p = P {{ x: 1, y: 2 }}; {lets}let mut i = 0u64; while i < 2 {{ {links}a{n} = {src}; i += 1; }} a0 }}\nfn entrypoint() -> u64 {{ f().x }}")
    };
    for n in [63, 64, 65, 66, 70, 200] {
        let e = rattlec::compile(&chain(n, "&mut p")).map(|_| ()).expect_err(&format!("{n} links compile")).render();
        assert!(e.contains("returns a reference into `p`"), "{n} links: {e}");
    }
    // The same 200 links from memory: fine, and quick.
    let start = std::time::Instant::now();
    rattlec::compile(&chain(200, "P::at(0x3_0000_0100)")).unwrap_or_else(|e| panic!("{}", e.render()));
    let took = start.elapsed();
    assert!(took < std::time::Duration::from_secs(5), "200 links took {took:?}");
}

/// A variable declared inside a loop and then assigned settles: what it
/// points into is kept between the looks at the loop, not started again.
#[test]
fn loop_local_assignments_settle() {
    let types = "use sol::*;\n#[repr(C)]\nstruct P { x: u64, y: u64 }\nfn same(a: P) -> P { a }\n";
    let within = |src: &str| -> Result<(), String> {
        let src = src.to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(rattlec::compile(&src).map(|_| ()).map_err(|e| e.render()));
        });
        rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap_or_else(|_| panic!("still compiling after 10s"))
    };
    let fine = [
        "fn entrypoint() -> u64 { let mut i = 0u64; loop { if i >= 2 { break; } i += 1; let mut w = P { x: 1, y: 2 }; w = same(w); } i }",
        "fn entrypoint() -> u64 { let mut p = P { x: 1, y: 2 }; let mut q = P { x: 3, y: 4 }; let mut s = 0u64; for k in 0..2 { let mut r = &mut p; r = &mut q; s += r.x + k; } s }",
        "fn entrypoint() -> u64 { let mut s = 0u64; while s < 9 { let mut r = P::at(0x3_0000_0000); for k in 0..3 { let mut w = P { x: k, y: 0 }; w = same(w); r = P::at(0x3_0000_0010); s += w.x + r.y; } s += 1; } s }",
    ];
    for src in fine {
        within(&format!("{types}{src}")).unwrap_or_else(|e| panic!("{src}: {e}"));
    }
    // `r` starts again each time round, so `o` never holds `&mut p`.
    let fresh = "fn f() -> &mut P { let mut p = P { x: 1, y: 2 }; let mut o = P::at(0x3_0000_0000); let mut i = 0u64; while i < 2 { let mut r = P::at(0x3_0000_0000); o = r; r = &mut p; r.x = i; i += 1; } o }\nfn entrypoint() -> u64 { f().x }";
    within(&format!("{types}{fresh}")).unwrap_or_else(|e| panic!("{e}"));
    // Round an inner loop it doesn't start again: then it does.
    let inner = "fn f() -> &mut P { let mut p = P { x: 1, y: 2 }; let mut o = P::at(0x3_0000_0000); let mut i = 0u64; while i < 2 { let mut r = P::at(0x3_0000_0000); let mut j = 0u64; while j < 2 { o = r; r = &mut p; j += 1; } i += 1; } o }\nfn entrypoint() -> u64 { f().x }";
    let e = within(&format!("{types}{inner}")).expect_err("compiles");
    assert!(e.contains("returns a reference into `p`"), "{e}");
    // And one more loop out, through two of them.
    let deeper = "fn f() -> &mut P { let mut p = P { x: 1, y: 2 }; let mut o = P::at(0x3_0000_0000); for a in 0..2 { let mut r = P::at(0x3_0000_0000); for b in 0..2 { let mut q = P::at(0x3_0000_0000); for c in 0..2 { o = r; r = q; q = &mut p; } } } o }\nfn entrypoint() -> u64 { f().x }";
    let e = within(&format!("{types}{deeper}")).expect_err("compiles");
    assert!(e.contains("returns a reference into `p`"), "{e}");
}

/// Generic functions: what a body does with `T` is checked in each
/// instance; what can't be told, or would make too many, is refused.
#[test]
fn generic_misuse_is_refused() {
    let types = "use sol::*;\n#[repr(C)]\nstruct Pt { x: u64, y: u64 }\n";
    let mut cases: Vec<(String, &str)> = [
        ("fn big<T>(a: T, b: T) -> T { if a > b { a } else { b } }\nfn entrypoint() -> u64 { let p = Pt { x: 1, y: 2 }; let q: Pt = big(p, p); q.x }", "in `big<Pt>`, the instance of `big`"),
        ("fn none<T>() -> u64 { 0 }\nfn entrypoint() -> u64 { none() }", "can't tell what `T` is in this call of `none`"),
        ("fn b<T: Ord>(a: T) -> T { a }\nfn entrypoint() -> u64 { 0 }", "`T` has a bound, and there are no traits"),
        ("#[instruction(1)]\nfn ix<T>(a: T) -> u64 { 0 }\nfn entrypoint() -> u64 { 0 }", "a `#[instruction]` function can't be generic"),
        ("fn id<T>(a: T) -> T { a }\nfn entrypoint() -> u64 { id::<u64, u8>(1) }", "`id` takes 1 generic argument, given 2"),
        ("fn n<const N: usize>() -> u64 { N }\nfn entrypoint() -> u64 { n::<u64>() }", "`N` is a `const` parameter, given the type `u64`"),
        ("fn id<T>(a: T) -> T { a }\nfn entrypoint() -> u64 { id::<4>(1) }", "`T` is a type parameter, given a number"),
        ("fn plain(a: u64) -> u64 { a }\nfn entrypoint() -> u64 { plain::<u64>(1) }", "`plain` isn't a generic function"),
        ("fn r<T>(a: &T) -> u64 { 0 }\nfn entrypoint() -> u64 { r::<u64>(1) }", "`&T` with `T` a `u64`"),
        ("fn two<T>(a: T, b: T) -> T { a }\nfn entrypoint() -> u64 { two(1u8, 2u16) as u64 }", "`T` is `u16` here, but `u8` before"),
        ("fn n<const N: usize>() -> u64 { n::<{ N + 1 }>() }\nfn entrypoint() -> u64 { n::<0>() }", "generic functions can make each other 8 deep"),
        ("fn n<const N: usize>() -> u64 { N }\nfn entrypoint() -> u64 { n::<{ 1 - 2 }>() }", "`N` must be a number known when compiling"),
        ("fn x<T>(a: T) -> (T, T, T, T, T) { (a, a, a, a, a) }\nfn entrypoint() -> u64 { x(1u64).0 }", "a tuple holds"),
    ]
    .into_iter()
    .map(|(a, b)| (a.to_string(), b))
    .collect();
    let calls: Vec<String> = (0..65).map(|i| format!("n::<{i}>()")).collect();
    cases.push((format!("fn n<const N: usize>() -> u64 {{ N }}\nfn entrypoint() -> u64 {{ {} }}", calls.join(" + ")), "`n` is used with more than 64 sets of generic arguments"));
    for (body, want) in &cases {
        let src = format!("{types}{body}");
        let e = rattlec::compile(&src).map(|_| ()).expect_err(body).render();
        assert!(e.contains(want), "{body}\n---\n{e}");
    }
    // 64 is fine, as are `const`s and arithmetic for a const parameter.
    let calls: Vec<String> = (0..64).map(|i| format!("n::<{i}>()")).collect();
    for body in [
        format!("fn n<const N: usize>() -> u64 {{ N }}\nfn entrypoint() -> u64 {{ {} }}", calls.join(" + ")),
        "fn n<const N: usize>() -> u64 { N * 2 }\nconst K: u64 = 21;\nfn entrypoint() -> u64 { n::<K>() + n::<{ K + 3 }>() }".to_string(),
    ] {
        let src = format!("{types}{body}");
        rattlec::compile(&src).unwrap_or_else(|e| panic!("{body}\n---\n{}", e.render()));
    }
}
