# rattlec

> **Renamed.** This project was called *rattle-svm* (repository `Rattle-Svm`). It is a
> compiler, not a virtual machine, so it is now **rattlec**: the crate, the binary
> and the release archives. Releases up to v0.3.0 ship the binary as `rattle-svm`;
> from v0.4.0 it is `rattlec`, and v0.4.0 still ships a `rattle-svm` that says so on
> standard error and otherwise works the same. The old repository URLs redirect here.

A compiler from [Rattle](https://github.com/anthropics/rattle) straight to
**Solana sBPF v3**: the program format Solana mainnet deploys today. No rustc,
no LLVM, and no dependencies: `.rt` source in, a deployable `.so` out.

Prebuilt binaries for Linux, macOS and Windows, and the WebAssembly
compiler, are on the [releases page](https://github.com/RattleSolana/rattlec/releases).

```console
$ cargo run -- build examples/amm_accounts.rt --strict -o amm_accounts.so
```

**A successful build does not prove a contract.** A normal build warns at
each unchecked annotation, including in imported modules. Add `--strict`
to reject all warnings before writing output. See the
[declaration guide](docs/DECLARATIONS.md) for the checks that run in the VM.
Use [`rattlec prove`](docs/PROOFS.md) to check pure source contracts
separately with Z3.

## Live on devnet

The examples as compiled by rattlec 0.1.0, deployed on Solana devnet,
each matching its source byte for byte (see [Verify by address](#a-bonding-curve-launchpad-in-rattle-on-devnet)):

| Example | Program |
|---|---|
| [`unlock.rt`](examples/unlock.rt) | [`AFTvzSSvefzUSKLEouedr2RBiitVyoeoAx5h16n6JnkC`](https://explorer.solana.com/address/AFTvzSSvefzUSKLEouedr2RBiitVyoeoAx5h16n6JnkC?cluster=devnet) |
| [`counter.rt`](examples/counter.rt) | [`2Nxj6HWnyw6cjD7UMoTQgEgKguBGyoc2o4RMksbqmJPS`](https://explorer.solana.com/address/2Nxj6HWnyw6cjD7UMoTQgEgKguBGyoc2o4RMksbqmJPS?cluster=devnet) |
| [`amm.rt`](examples/amm.rt) | [`BJVFp5v9PL6UNFA9y3cWFicgdS76M1dU7QtN3FMxEPsq`](https://explorer.solana.com/address/BJVFp5v9PL6UNFA9y3cWFicgdS76M1dU7QtN3FMxEPsq?cluster=devnet) |
| [`bonding_curve.rt`](examples/bonding_curve.rt) | [`9omF6fdqVGj82BwMiZXsLF4191y3AVqG5ZDFUtsR6QQS`](https://explorer.solana.com/address/9omF6fdqVGj82BwMiZXsLF4191y3AVqG5ZDFUtsR6QQS?cluster=devnet) |

The first deployments, below, were compiled by an earlier version of
rattlec, before `u128`, the optimizer and structs; they still run, and
their transactions show the programs at work, but their bytes no longer
match today's compiler output.

The unlock program, compiled by an earlier version, on devnet:

* Program: [`7cRrQcR4si2sNAsxYuvgzV5FTvnUCaJX5CiYq1d6LQJ8`](https://explorer.solana.com/address/7cRrQcR4si2sNAsxYuvgzV5FTvnUCaJX5CiYq1d6LQJ8?cluster=devnet)
* Right code, `unlocked`: [`3Rc7y67d…`](https://explorer.solana.com/tx/3Rc7y67dhttn5SFD5oeCfSLKGY2nzoZPexTcPbHL9HaoSM8JaTeqXkSEbZMYhdxXd313Gk2qseNQfMti7bukXRo?cluster=devnet)
* Wrong code, error 1: [`2fhw8RwX…`](https://explorer.solana.com/tx/2fhw8RwXf2HRCAJ6b4BSKt6Byx4sqrb2e3tYFapNQc2Vc29QWsqfFB2fyeWUsHEwPoS1sxfoeLEhc9XTtQp3zdwR?cluster=devnet)

```text
Program 7cRrQcR4si2sNAsxYuvgzV5FTvnUCaJX5CiYq1d6LQJ8 invoke [1]
Program log: unlocked
Program 7cRrQcR4si2sNAsxYuvgzV5FTvnUCaJX5CiYq1d6LQJ8 consumed 164 of 200000 compute units
Program 7cRrQcR4si2sNAsxYuvgzV5FTvnUCaJX5CiYq1d6LQJ8 success
```

The counter program, compiled by an earlier version, counting in an 8-byte
account it owns:

* Program: [`5kbvAcXT4Mr9jKdvx5MBMuSC6HCGFb2JvaFtHWKzhHW7`](https://explorer.solana.com/address/5kbvAcXT4Mr9jKdvx5MBMuSC6HCGFb2JvaFtHWKzhHW7?cluster=devnet)
* Counter account: [`C7jwQWQ3tCWLpqBrPnwKGaMrsKa183JemgZcVf417KE6`](https://explorer.solana.com/address/C7jwQWQ3tCWLpqBrPnwKGaMrsKa183JemgZcVf417KE6?cluster=devnet)
* Count 1, 2, 3: [`3Lt9P6K7…`](https://explorer.solana.com/tx/3Lt9P6K7hDGWLWFTPtRVheonK8eMUXskoKVNXLQBzmGuwmgNatWe8kBhKnSmcTxEMGiFWXkmUAkXftp12spvvt9N?cluster=devnet), [`4tvAKjhx…`](https://explorer.solana.com/tx/4tvAKjhxDhgjJ1aX8uuu9hoZEGCAxMwLax7MFnR2ZqR3wTBJ1fSskQg8pR1o9Y28BK7D1LN7Znr6EvFCTAdGTWKY?cluster=devnet), [`2b6N9BjN…`](https://explorer.solana.com/tx/2b6N9BjNCgdtgMwfytVCX1RgJSitADCScidMJzeeWFx9HRMAHZVpHodi9S3hA2mcf3e43tLFQew93rFaTF5r3SEz?cluster=devnet)

## A bonding-curve launchpad, in Rattle, on devnet

[`examples/bonding_curve.rt`](examples/bonding_curve.rt) launches tokens on a
bonding curve: x · y = k over virtual reserves of 30 SOL and 1.073B tokens,
793.1M tokens for sale, and a 1% fee for the token's creator. Real SOL moves:
buyers pay into the curve, and sellers are paid out of it. [`launchpad/`](launchpad)
is a web page to launch tokens and trade them with a browser wallet.

* Program (compiled by an earlier version; the launchpad page uses it; 0.1.0 build: [`9omF6fdq…`](https://explorer.solana.com/address/9omF6fdqVGj82BwMiZXsLF4191y3AVqG5ZDFUtsR6QQS?cluster=devnet)): [`DBKYSX2aKV9EXcuYaGiW6xnzzpAiuGwQcyT8dUF4hRre`](https://explorer.solana.com/address/DBKYSX2aKV9EXcuYaGiW6xnzzpAiuGwQcyT8dUF4hRre?cluster=devnet)
* Launch "Rattle": [`5q1b4aBD…`](https://explorer.solana.com/tx/5q1b4aBDTysANJGQ6pfXvWM47DcjGbD2ivt6rHcjkbzTntiFNAZ4sbs3ieD6tSZvvQTJ3JJ3gpf2cVcJogXTUmGX?cluster=devnet),
  buy for 0.5 SOL: [`43Ej6wCz…`](https://explorer.solana.com/tx/43Ej6wCzsbEtKjjGkf2iXJoecAYh7ziifHUwU1fdc8gmnWukv9aRZp4ME28XxmJgPWVXxtWnCAvF9NSTUyCfpqYd?cluster=devnet),
  sell half: [`21YqLEYv…`](https://explorer.solana.com/tx/21YqLEYvUGVcWRp5PXDC1L56DooTh3DYgC5FhydP8xg64kxV38RTUgLUnR92Dbv27MxJqV5AvBLrseg2rz9nVWm6?cluster=devnet),
  claim fees: [`5jATp8MJ…`](https://explorer.solana.com/tx/5jATp8MJ4PKa6TEAHfQh6q76KvcnxvrAHvi6gBaZhSH2GLL4DBvZKkpubG8GWur9pu4DfFFPbDgc3nYbYYc3Thqu?cluster=devnet)

What [`harness/tests/bonding_curve.rs`](harness/tests/bonding_curve.rs) checks in Solana's VM:

* **It matches a model.** Over 150 random buys and sells by three traders,
  every token amount, every lamport paid and received, and the curve's state
  match a reference model to the unit.
* **The books balance.** After every trade, the curve's lamports are exactly
  its rent plus its SOL reserves plus unclaimed fees, and tokens held equal
  tokens sold.
* **No free money.** k never falls, a round trip never profits, and selling
  out refunds the excess exactly.
* **Attacks are refused, and change nothing:** selling someone else's
  tokens; selling without the owner's signature; a position from another
  curve; a fake curve with the same layout; a curve passed as a position;
  the same account twice; re-initializing a curve or a position;
  initializing an account without its signature; buying without paying;
  selling tokens not held or `u64::MAX`; selling while SOL sits in the
  curve; stealing the creator's fees; bad instruction data.

These tests are not an audit, and the contracts in the source haven't been
run through Rattle's prover. Treat it as devnet software.

## A constant-product AMM, in Rattle, on devnet

[`examples/amm.rt`](examples/amm.rt) is an x · y = k pool with a 0.3% fee,
slippage protection, and a 128-bit `mul_div` written in Rattle itself
(64 × 64 → 128-bit multiply, then long division), so swaps stay exact far past
`u64`. Prices round down, so `k` never falls. Reserves are virtual in this
version: it moves no tokens yet.

```rust
/// What a swap pays out: the constant-product price, after the fee, rounded
/// down, so that the product of the reserves never falls.
#[total]
fn amount_out(amount_in: u64, reserve_in: u64, reserve_out: u64) -> u64
    requires { reserve_in > 0 ∧ reserve_out > 0 }
    ensures k_never_falls { (reserve_in + amount_in) * (reserve_out - result) ≥ reserve_in * reserve_out }
{
    let fee = amount_in / 1000 * FEE_PER_THOUSAND + (amount_in % 1000) * FEE_PER_THOUSAND / 1000;
    let in_after_fee = amount_in - fee;
    mul_div(reserve_out, in_after_fee, reserve_in + in_after_fee)
}
```

Live on devnet, with its pool (compiled by an earlier version, before
`u128`; the 0.1.0 build is [`BJVFp5v9…`](https://explorer.solana.com/address/BJVFp5v9PL6UNFA9y3cWFicgdS76M1dU7QtN3FMxEPsq?cluster=devnet)):

* Program: [`9DfNnunAT3s8DGVSPeCqSXyQgEiFgSpXMnKUaqP3WWn7`](https://explorer.solana.com/address/9DfNnunAT3s8DGVSPeCqSXyQgEiFgSpXMnKUaqP3WWn7?cluster=devnet)
* Pool: [`4FxXAbfjARRoGobaKrnbX5RhVrKDYmiL4V95P1Qh2thY`](https://explorer.solana.com/address/4FxXAbfjARRoGobaKrnbX5RhVrKDYmiL4V95P1Qh2thY?cluster=devnet)
* Init, 1,000,000 X and 5,000,000 Y: [`5RGAGLkF…`](https://explorer.solana.com/tx/5RGAGLkF4Bx2KRRa9P1C9sNDg4novSmWFvGzhHFwvpDS8G5GzjF9dwCRg4qTCW1tWEHKg3ia7ZS468aycUYoCDYU?cluster=devnet)
* Swap 10,000 X for 49,357 Y (5,000,000 · 9,970 / 1,009,970, rounded down; 6,853 compute units): [`4ag2Ce7M…`](https://explorer.solana.com/tx/4ag2Ce7MRMqGkTy6H1XQESmYuAtAGzZ5EUaW5zH9eA4xehi8g6BCeCNSdKgFCXqonFr9s3dwFwT4P4Ct9iiTTTNB?cluster=devnet)
* Swap 50,000 Y for 10,068 X: [`5AA6xXDf…`](https://explorer.solana.com/tx/5AA6xXDfQg2EAmDScmqZ2AD3hb3iFBXtsHzCUu2qPqUKXN16W6KBSz2MfTeHnBuQzM21x1oapwWWuSUy6dYQsHS4?cluster=devnet)

In Solana's VM, 300 random swaps match a 128-bit Rust reference to the unit,
`k` never falls, and swaps with reserves near `u64::MAX` stay exact.

## Runs in your browser

rattlec has no dependencies, so the compiler itself builds to
WebAssembly. [`playground/`](playground) is a web page that runs it: write
Rattle, compile it to an sBPF program for Solana, read the listing, download
the `.so`, and deploy it to devnet with your wallet. Nothing is sent to a
server, and there's nothing to install.

To be clear about what runs where: the *compiler* runs in the browser as
WebAssembly. The *programs* it compiles are still sBPF, for Solana.

**Verify by address.** Paste a program's address and the page fetches its
bytes from devnet, compiles the source in the editor, and compares the two.
A match means the program on chain is exactly that source. rattlec is
deterministic and has no toolchain to pin, so anyone can do this check in
a browser tab. When the compiler's output changes, a program matches again
once it is redeployed, so the examples were redeployed for 0.1.0; the
earlier ids (`7cRrQcR4…`, `5kbvAcXT…`, `9DfNnunA…`, `DBKYSX2a…`) are
programs compiled by an earlier version. The compiler has changed since
0.1.0 and makes smaller, faster code, so the page keeps a copy of the 0.1.0
compiler (`rattle_svm-0.1.0.wasm`): when the current one doesn't match, it
tries 0.1.0 and says which version matched. The check, with 0.1.0:

```console
$ node playground/verify-devnet.mjs
match    unlock AFTvzSSvefzUSKLEouedr2RBiitVyoeoAx5h16n6JnkC: all 1200 bytes match
match    counter 2Nxj6HWnyw6cjD7UMoTQgEgKguBGyoc2o4RMksbqmJPS: all 3192 bytes match
match    amm BJVFp5v9PL6UNFA9y3cWFicgdS76M1dU7QtN3FMxEPsq: all 10200 bytes match
match    bonding_curve 9omF6fdqVGj82BwMiZXsLF4191y3AVqG5ZDFUtsR6QQS: all 26632 bytes match
```

**Same output, native or WebAssembly.** [`playground/test.mjs`](playground/test.mjs)
compiles every example with both builds and checks that the programs are
byte-identical.

How it fits together:

* [`compiler/src/wasm.rs`](compiler/src/wasm.rs): the compiler's interface as
  WebAssembly, plain C-ABI functions over linear memory, with no bindings
  generator.
* [`scripts/build-wasm.sh`](scripts/build-wasm.sh): builds `playground/rattlec.wasm`
  (about 210 KB; 90 KB gzipped), built for size and run through wasm-opt.
* [`playground/rattlec.js`](playground/rattlec.js): loads it and
  compiles from JavaScript, in a browser or in Node.
* [`playground/deploy.js`](playground/deploy.js) and [`verify.js`](playground/verify.js):
  deploys with the upgradeable loader; fetches and compares deployed bytes.

To run it, serve the repository's root and open `/playground/`:

```console
python3 -m http.server 8080    # then open http://localhost:8080/playground/
```

Links can load an example and verify a program: `/playground/?example=unlock&verify=AFTvzSSvefzUSKLEouedr2RBiitVyoeoAx5h16n6JnkC`.

## Cross-program invocation and real SPL tokens

rattlec programs can call other programs and sign for their own program
addresses, through `sol::invoke_signed`, `sol::try_find_program_address`
and `sol::create_program_address`. [`lib/cpi.rt`](lib/cpi.rt) is a library
module that builds the runtime's C-ABI structs; programs import it with
`#[path = "../lib/cpi.rt"] mod cpi; use cpi::*;`.

[`examples/token.rt`](examples/token.rt) creates an SPL Token mint at one of
its program addresses, with another program address as the mint authority,
so only the program can mint. It mints and transfers real tokens, and checks
that the system and token program accounts are the real programs.

Live on devnet:

* Program: [`FUKbnVB42cTaw2qQ7Lv19FsNiZq7EHvah7Q2DW4HgNUc`](https://explorer.solana.com/address/FUKbnVB42cTaw2qQ7Lv19FsNiZq7EHvah7Q2DW4HgNUc?cluster=devnet)
* Mint: [`5KZZUkVkeVvvDue521dEVLo9NW5yMboUG3NpzfcwM6q7`](https://explorer.solana.com/address/5KZZUkVkeVvvDue521dEVLo9NW5yMboUG3NpzfcwM6q7?cluster=devnet)
* Create the mint: [`65wJz7A8…`](https://explorer.solana.com/tx/65wJz7A83q54kdxKiEBgYYDxYuUZzXnJz1sua1EfUjSY1DufqrQ1pKKXCsZKGP1sJ1woDsrgRLhBCTsucJLJqMES?cluster=devnet),
  mint 1,000: [`4Lu8RVuk…`](https://explorer.solana.com/tx/4Lu8RVuknMmAGSP5fW8iJe3P3FQ1YbtdkJGSwZNDBsjMeNcn8G83JWLvCEfPZMNMewwqnV4GrCys7f8RSoMwULhz?cluster=devnet),
  transfer 250: [`3QGpMxgw…`](https://explorer.solana.com/tx/3QGpMxgwbiu5unqVyRgczrs7jxj9nBMELqRxuySAxADLkS9xU2UYYnnQSqji77S9VYe5bqUVSvEh8VxdYhqifmDd?cluster=devnet)

In Solana's VM ([`harness/tests/cpi.rs`](harness/tests/cpi.rs)): SOL moves
through the system program only with the payer's signature; the program
creates an account at its own address and refuses any other; the mint's
authority is the program's address; minting with another authority or a
fake token program is refused, as is a transfer without the owner's
signature.

## Benchmarks

hello, counter and an AMM, each written in Rattle, Anchor, standard Rust
(solana-program) and minimal Rust (pinocchio, `no_std`), all built for sBPF
v3 and run in Solana's VM; all four agree on every one of 113 calls before
anything is measured. [Full results, method and caveats](benchmarks/).

| | Rattle | Rust (pinocchio) | Rust (solana-program) | Anchor |
|---|---:|---:|---:|---:|
| hello: size | **736 B** | 3,456 B | 10,552 B | 50,088 B |
| counter: size | **2,256 B** | 4,832 B | 11,000 B | 83,568 B |
| counter: compute units | **254** | 256 | 607 | 1,510 |
| AMM swap: compute units | **545** | 743 | 1,111 | 2,100 |
| counter, without log syscalls | **54** | 56 | 407 | 1,210 |
| AMM swap, without log syscalls | **345** | 543 | 911 | 1,800 |

All four implementations log the same lines (Anchor also logs each
instruction's name), and each log call costs 100 units, so the last two
rows take those out on every side: the swap's two log calls are 200 of
Rattle's 545 units. [Like for like](benchmarks/#logging-like-for-like).

Rattle makes the smallest programs of the four, so they're the cheapest to
deploy. On compute it beats all three on the AMM swap and ties minimal Rust
on the counter (254 vs 256 units), with every addition still checked unless
the optimizer proves it can't overflow. The devnet programs above were
compiled by 0.1.0 (counter 3,192 B and 322 units, AMM swap 697); these
numbers are from the compiler now. The swap cost 7,056 units before
rattlec had `u128`, and 987 before its optimizer.

## Specifications and executable checks

Rattle source can carry a specification. The `ensures` below describes
what the author expects. The expression `code == CODE` determines the
result at runtime. `rattlec build` warns about the specification and both
proof attributes. With the [Z3 solver](docs/PROOFS.md),
`rattlec prove examples/unlock.rt --function opens` checks this helper
and lists the entrypoint outside the selected scope.

```rust
/// Whether `code` opens the lock: exactly when it equals `CODE`.
#[total]
#[never_panics]
fn opens(code: u64) -> bool
    ensures { result ≡ (code ≡ CODE) }
{
    code == CODE
}
```

## Examples

* [`capacity.rt`](examples/capacity.rt) demonstrates a guarded call to
  a function with a precondition. Run `rattlec prove examples/capacity.rt`
  to check the two helpers and replay their proofs.
* [`hello.rt`](examples/hello.rt): logs a line.
* [`unlock.rt`](examples/unlock.rt): opens for one 8-byte code sent as
  instruction data; any other input fails with an error code.
* [`bonding_curve.rt`](examples/bonding_curve.rt): token launches on a bonding curve; see above.
* [`amm.rt`](examples/amm.rt): a constant-product AMM; see above.
* [`counter.rt`](examples/counter.rt): adds 1 to a `u64` in an account, after
  checking there is one account, that it's writable, that the program owns
  it and that it holds 8 bytes; adding past `u64::MAX` aborts.

[`harness/tests/vm.rs`](harness/tests/vm.rs) compiles each example and runs it
in Solana's VM ([litesvm](https://github.com/LiteSVM/litesvm), with mainnet's
features). Among its 20 tests: the unlock program opens for its code and for
none of 10,000 random others, and the counter counts, keeps the rest of the
account's data, refuses accounts it shouldn't touch, and leaves the account
unchanged when it would overflow.

## What it compiles today

The full reference, with an example of every feature, is
[docs/LANGUAGE.md](docs/LANGUAGE.md). In short:


* Functions, calls between them, recursion; `const` items.
* `u8`, `u16`, `u32`, `u64`, `bool`, `&str`, `&[u8]`.
* `let`, `let mut`, assignment and compound assignment, `if`/`else`,
  `while`, `loop`, `break`, `continue`, `return`.
* Arithmetic, bitwise, shift and comparison operators, with Rattle's checks:
  overflow, division by zero, oversized shifts and out-of-bounds indexing
  log where they happened and abort the program.
* `wrapping_add`, `wrapping_sub`, `wrapping_mul`, `min`, `max`, `len`, indexing.
* Builtins in `sol::`: `log`, `log_u64`, `abort`, `load_u8`, `load_u64`,
  `store_u8`, `store_u64`.

## How it works

```text
.rt ──lex──▶ tokens ──parse──▶ syntax tree ──codegen──▶ sBPF v3 ──▶ ELF (.so)
```

* [`lexer.rs`](compiler/src/lexer.rs): tokens; keeps AnTT's symbols so
  contracts can carry mathematical notation.
* [`parser.rs`](compiler/src/parser.rs): recursive descent with Rust's precedence.
* [`codegen.rs`](compiler/src/codegen.rs): every local in its own stack slot,
  arguments in r1–r5, the result in r0, checked arithmetic.
* [`elf.rs`](compiler/src/elf.rs): the strict v3 layout: a read-only segment
  at 0x0 and the bytecode at 0x1_0000_0000, plus a symbol table.
* [`asm.rs`](compiler/src/asm.rs): `--emit-asm` prints what was generated.

## Building, testing, deploying

```console
cargo test                                # the compiler
cd harness && cargo test --release        # the examples, in Solana's VM
```

Older Solana CLIs can't read sBPF v3 files, so [`deploy/`](deploy) has a small
tool that deploys with the upgradeable loader and lets the cluster verify the
program, and one that calls it:

```console
cd deploy
cargo run --release --bin rattle-svm-deploy -- program.so program-keypair.json payer.json https://api.devnet.solana.com
cargo run --release --bin call -- <program-id> payer.json https://api.devnet.solana.com 2121454c54544152
cargo run --release --bin counter -- <program-id> counter-keypair.json payer.json https://api.devnet.solana.com
cargo run --release --bin amm -- <program-id> pool-keypair.json payer.json https://api.devnet.solana.com <tag> <a> <b>
```

## Writing programs: Rattler

rattlec is the compiler. To write, test, deploy and verify programs, use
[**Rattler**](https://github.com/RattleSolana/Rattler), the framework built
on it: a `rattle` command (`new`, `build`, `test`, `deploy`, `verify`,
`client`), a standard library (accounts, program addresses, calls to the
system program and SPL Token, rounding maths), TypeScript clients from the
IDL, and templates.

```console
cargo install --locked --git https://github.com/RattleSolana/Rattler rattle-cli
rattle new my-amm --template amm && cd my-amm && rattle test
```

## Status and roadmap

rattlec is new. It compiles the subset above, and its examples run in
Solana's VM. Several examples are also on devnet. The optional
[source proofs](docs/PROOFS.md) cover a pure subset of the language.
Comparing program bytes establishes a build match and says nothing about
whether a specification holds.

1. **Hello and unlock in the VM.** Done.
2. **Unlock and the counter live on devnet.** Done.
3. Accounts and instruction data as types, instead of raw offsets.
4. **Constant-product AMM swap math, live on devnet.** Done. Next: real
   SPL token transfers through cross-program invocation.
5. Translation validation: check each compiled program against its source.

## License

Apache-2.0. See [LICENSE](LICENSE).
