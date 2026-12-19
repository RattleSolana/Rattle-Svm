# Roadmap

rattle-svm compiles a subset of Rattle to Solana sBPF v3. This is the order
of work from here. Each step lands with tests, in small commits.

## Now

1. **Process.** This roadmap, a changelog, and CI that runs the compiler
   tests, the programs in Solana's VM, and the WebAssembly build's
   byte-for-byte check on every push.
2. **Language reference.** [`docs/LANGUAGE.md`](docs/LANGUAGE.md): exactly
   which part of Rattle rattle-svm compiles, with an example of each feature.
3. **Differential testing.** A reference interpreter for the syntax tree,
   and generated programs that must give the same results in the
   interpreter and in Solana's VM.

## Next

4. **`u128`.** Native 128-bit arithmetic, checked like the rest, so swap
   maths no longer divides one bit at a time.
5. **Optimizer, first pass.** Locals in registers instead of stack slots,
   constant folding, and removal of redundant jumps; the benchmarks rerun
   before and after.
6. **Structs and typed accounts.** Fixed-layout `struct`s, so programs read
   account fields by name instead of by offset.
7. **Modules.** `mod` and `use` across files, so shared code such as the
   cross-program-call helpers becomes a library.
8. **Better errors.** The offending source line with the error underlined,
   and suggestions; the same in the playground.
9. **Releases.** Tagged versions with notes and prebuilt binaries.

## Later

10. **Launchpad.** Token metadata, graduation into an AMM pool through
    cross-program calls, and an audit-preparation document of every
    invariant and the test that checks it.
11. **Proofs.** Run Rattle's prover on the contracts in our programs, so
    their `ensures` clauses are checked, not just written.

## Not planned

- Mainnet deployments of the examples or the launchpad before an
  independent audit.
