# rattlec

Compile [Rattle](https://github.com/anthropics/rattle) directly to
**Solana sBPF v3**. The compiler emits a deployable ELF program, an
instruction listing and a JSON interface for clients. It has no external
Rust crate dependencies and generates sBPF without invoking LLVM.

[Language reference](docs/LANGUAGE.md) · [Examples](examples/) ·
[Source proofs](docs/PROOFS.md) · [Benchmarks](benchmarks/) ·
[Releases](https://github.com/RattleSolana/rattlec/releases)

## Compile a program

From a checkout with Rust installed, compile a program with typed accounts
and generate its IDL.

```sh
cargo run --locked -- build examples/amm_accounts.rt --strict -o amm.so --idl amm.json
```

Add `--emit-asm` to inspect the generated instructions. The compiler
generates the dispatcher and executable account checks from the same
declarations it uses for the [IDL](docs/IDL.md).
[Prebuilt releases](https://github.com/RattleSolana/rattlec/releases)
are available for Linux, macOS and Windows. The following proof workflow
uses the current source checkout.

## Catch a one-unit rounding error

The [fee example](examples/fees.rt) quotes a fee in basis points.
It multiplies in `u128`, rounds up, and checks that the result fits
in `u64`. Three postconditions specify what a correct quote means.

```rust
fn fee(amount: u64, rate: u64) -> u64
    requires valid_rate { rate <= SCALE }
    ensures bounded { result <= amount }
    ensures covers { result * SCALE >= amount * rate }
    ensures minimal { (result - 1) * SCALE < amount * rate }
```

With [Z3](https://github.com/Z3Prover/z3) on your path, build the program
and run the VM test.

```sh
cargo run --locked -- build examples/fees.rt --require-proofs -o fees.so
(cd harness && cargo test --release --locked --test accounts fee_quote)
```

Change `remainder > 0` to `remainder > 1` in a copy. The compiler refuses
to write the program because `covers` fails. One possible counterexample
is `amount = 1, rate = 1`. The fee should round up to one unit. The
changed code charges zero.

| Command | Behavior |
|---|---|
| `build` | Warn at each unchecked specification and emit executable code. |
| `build --strict` | Reject all warnings, including unchecked specifications. |
| `build --require-proofs` | Check every annotated function, reject empty scope and other warnings, then emit the program. |
| `prove` | Check source properties separately. Select a helper with `--function` or export the queries with `--emit-smt2`. |

The solver checks a [source model](docs/PROOFS.md) of pure `u64`, `u128`
and `bool` functions. Callers outside the model must establish the
preconditions. In this example the handler rejects excessive rates and
the dispatcher checks the viewer's signature. The VM tests exercise
those checks and the compiled arithmetic. A source proof does not verify
the emitted bytecode or deployment.

## Write programs

| Task | Start here |
|---|---|
| Declare accounts, instruction arguments, errors and events | [Account checks](docs/DECLARATIONS.md) and [typed AMM](examples/amm_accounts.rt) |
| Work with structs, tuples, slices, lists and checked integers | [Language reference](docs/LANGUAGE.md) |
| Make cross-program calls and use program-derived addresses | [CPI helpers](lib/cpi.rt) and [SPL token example](examples/token.rt) |
| Prove a call meets its callee's preconditions | [Capacity example](examples/capacity.rt) |
| Inspect past deployments and their program bytes | [Devnet examples](docs/DEVNET.md) |

[Rattler](https://github.com/RattleSolana/Rattler) packages the compiler
with project templates, a standard library, generated TypeScript clients,
VM tests and deployment tools.

```sh
cargo install --locked --git https://github.com/RattleSolana/Rattler rattle-cli
rattle new my-counter --template counter
cd my-counter
rattle test
```

## Runs in your browser

The [playground](playground/) runs a WebAssembly build of the compiler.
Edit a single-file example, inspect the listing and download its `.so`.
Compilation runs locally. Comparing deployed bytes requires a devnet RPC
connection. Source proofs use the native compiler and Z3.

```sh
python3 -m http.server 8080
```

Open [the fee example](http://localhost:8080/playground/?example=fees).
The [playground tests](playground/test.mjs) compare the WebAssembly output
with native builds for every example.

## Benchmarks

The [benchmark suite](benchmarks/) compares four implementations of the
same three programs. It checks their behavior across 113 calls before
measuring size and compute units. These figures come from the
[recorded run](benchmarks/results.json) and include logging.

| Measurement | Rattle | Rust (pinocchio) | Rust (solana-program) | Anchor |
|---|---:|---:|---:|---:|
| Hello, bytes | 736 | 3,456 | 10,552 | 50,088 |
| Counter, bytes | 2,256 | 4,832 | 11,000 | 83,568 |
| Counter, compute units | 254 | 256 | 607 | 1,510 |
| AMM, bytes | 7,480 | 12,104 | 19,344 | 102,616 |
| AMM swap, compute units | 512 | 743 | 1,111 | 2,100 |

See [method and caveats](benchmarks/#method) for the toolchain versions,
account layouts and the effect of logging on each result.

## How it works

The [lexer](compiler/src/lexer.rs) and [parser](compiler/src/parser.rs)
produce a syntax tree. The [resolver](compiler/src/modules.rs) loads
modules and resolves names. The [code generator](compiler/src/codegen.rs)
and [optimizer](compiler/src/optimize.rs) produce sBPF instructions.
The [ELF writer](compiler/src/elf.rs) packages them with read-only data.

```sh
cargo test --locked
cargo test --locked --test prove -- --ignored --test-threads=1
(cd harness && cargo test --release --locked)
node playground/test.mjs
```

The [differential tests](harness/tests/differential.rs) run generated
programs in both the [reference interpreter](compiler/src/interp.rs)
and the Solana VM. See the [roadmap](ROADMAP.md) for open work, including
how to relate a proved source expression to its generated instructions.

## License

[Apache-2.0](LICENSE)
