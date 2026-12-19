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
