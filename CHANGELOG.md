# Changelog

All notable changes to rattle-svm. Versions follow semantic versioning once
the first release is tagged.

## Unreleased

### Compiler
- Lexer, recursive-descent parser and code generator for a subset of
  Rattle; contracts, `ghost` code and `prove!` blocks are accepted and set
  aside.
- sBPF v3 ELF output, with a symbol table; `--emit-asm` listings.
- `u8`, `u16`, `u32`, `u64`, `bool`, `&str` and `&[u8]`; functions,
  constants, `if`, `while`, `loop`, `break`, `continue`, `return`.
- Checked arithmetic: overflow, division by zero, oversized shifts and
  out-of-bounds indexing abort with the source position.
- Builtins in `sol::`: logging, memory loads and stores, the clock's slot,
  heap scratch memory, `memcpy`/`memcmp`, cross-program invocation and
  program addresses.
- Builds to WebAssembly with no dependencies (about 194 KB).

### Fixed
- An `else` branch takes its type from the `then` branch, as in Rust, not
  from the context: `1 << (if c { 5u8 } else { 0 })` was refused.
- A cast in a constant keeps the low bits: `(0x1ff as u8) as u64` was 511,
  not 255, and `0x3363c89f as u16` was refused.

### Testing
- [`docs/LANGUAGE.md`](docs/LANGUAGE.md), the language reference; every
  example in it is compiled by the tests, and every counterexample must fail
  with the error it names.
- A reference interpreter for the syntax tree, with Rattle's checked
  arithmetic and panic messages, and a heap and input memory model.
- Differential testing: a seeded generator of well-typed programs over every
  integer width, run in the interpreter and, compiled, in Solana's VM; the
  logs and outcomes must match. 500 cases in CI, any number with
  `RATTLE_DIFF_CASES`.

### Programs, in Solana's VM and on devnet
- hello, unlock, counter, a constant-product AMM, a bonding curve, SPL
  token minting through cross-program calls.

### Tools
- A deploy tool for sBPF v3 programs, which older Solana CLIs can't read.
- A browser playground: compile, deploy with a wallet, and verify a
  deployed program against its source.
- Benchmarks against Anchor and Rust.
