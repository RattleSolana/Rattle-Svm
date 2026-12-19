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

### Programs, in Solana's VM and on devnet
- hello, unlock, counter, a constant-product AMM, a bonding curve, SPL
  token minting through cross-program calls.

### Tools
- A deploy tool for sBPF v3 programs, which older Solana CLIs can't read.
- A browser playground: compile, deploy with a wallet, and verify a
  deployed program against its source.
- Benchmarks against Anchor and Rust.
