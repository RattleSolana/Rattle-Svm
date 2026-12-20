# Roadmap

rattlec compiles a subset of Rattle to Solana sBPF v3. This is the order
of work from here. Each step lands with tests, in small commits.

## Now

1. **Process.** This roadmap, a changelog, and CI that runs the compiler
   tests, the programs in Solana's VM, and the WebAssembly build's
   byte-for-byte check on every push.
2. **Language reference.** Done: [`docs/LANGUAGE.md`](docs/LANGUAGE.md)
   says exactly which part of Rattle rattlec compiles, with an example of
   each feature; the tests compile every example.
3. **Differential testing.** Done: a reference interpreter for the syntax
   tree (`compiler/src/interp.rs`), and generated programs that must log the
   same lines and end the same way in the interpreter and in Solana's VM
   (`harness/tests/differential.rs`). CI runs 500 cases on every push; over
   300,000 have run locally. It found two compiler bugs, both fixed.
4. **`u128`.** Done: checked 128-bit arithmetic, with multiplication from
   32-bit partial products and Knuth's long division on 32-bit digits. The
   AMM and bonding curve use it; an AMM swap went from 7,056 to 987 compute
   units.
5. **Optimizer, first pass.** Done: the most-used stack slots in r6..r9,
   copy and constant propagation, constant folding, store-to-load
   forwarding, dead code and dead stores, removal of redundant jumps, and two peepholes.
   Each step checked with 100,000 differential cases. AMM swap 987 to 697
   units, counter 480 to 327; every program smaller.

## Next

6. **Structs and typed accounts.** Done: `#[repr(C)]` structs over account
   data, read and written by field name (`S::at`, `S::SIZE`);
   `examples/counter.rt` uses them.
7. **Modules.** Done: `mod name;`, `#[path]`, inline modules and `use`
   with Rust's paths and visibility; `lib/cpi.rt` is a library the examples
   import; the playground's compiler takes several files.
8. **Better errors.** Done: the source line with a caret under the column,
   suggestions for misspellings and common mistakes; the same text from the
   command line, the WebAssembly build and the playground.
9. **Releases.** Done: pushing a tag `v<version>` builds rattlec for
   Linux, macOS and Windows, and the WebAssembly compiler, and publishes a
   GitHub Release with that version's changelog as notes; 0.1.0 is the
   first.

## Later

10. **Launchpad.** Token metadata, graduation into an AMM pool through
    cross-program calls, and an audit-preparation document of every
    invariant and the test that checks it.
11. **Proofs.** Keep [specifications](docs/DECLARATIONS.md) separate from
    executable rules. A future proof command should report which obligations
    it proved, left open or could not translate. Before making any claim
    about deployed code, establish how the proof covers sBPF arithmetic,
    account memory and calls to the runtime.

12. **0.5.0: generics, and structs and tuples by value.** Monomorphized
    generic functions and structs (`T::SIZE`, const parameters), and
    values in the stack frame, passed in registers up to 4 words; the
    design is in [`docs/DESIGN-0.5.md`](docs/DESIGN-0.5.md).

## Not planned

- Mainnet deployments of the examples or the launchpad before an
  independent audit.
