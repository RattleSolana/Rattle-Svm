# Benchmarks

The same three programs, written four ways, measured in Solana's VM:

* **Rattle**, compiled by rattle-svm: [`examples/hello.rt`](../examples/hello.rt),
  [`counter.rt`](../examples/counter.rt), [`amm.rt`](../examples/amm.rt).
* **Anchor** 1.2.2, written the Anchor way: typed accounts with
  discriminators, one instruction per action, Anchor errors.
* **Rust with solana-program** 3.0, the standard native entrypoint.
* **Minimal Rust with pinocchio** 0.11.2: `no_std`, no allocator, zero-copy
  accounts. This is the fair baseline: the smallest, fastest Rust you'd
  reasonably write by hand.

![Program size and compute units per call](chart.svg)

| Program | Implementation | Size (bytes) | Compute units | Deploy rent (SOL) |
|---|---|---:|---:|---:|
| hello | Rattle (rattle-svm) | 776 | 110 | 0.00244 |
| hello | Anchor | 50088 | 288 | 0.12942 |
| hello | Rust (solana-program) | 10552 | 154 | 0.02762 |
| hello | Rust (pinocchio, no_std) | 3456 | 107 | 0.00934 |
| counter (increment) | Rattle (rattle-svm) | 4728 | 480 | 0.01262 |
| counter (increment) | Anchor | 83568 | 1510 | 0.21563 |
| counter (increment) | Rust (solana-program) | 11000 | 607 | 0.02877 |
| counter (increment) | Rust (pinocchio, no_std) | 4832 | 256 | 0.01289 |
| AMM (swap, mean of 100) | Rattle (rattle-svm) | 13368 | 987 | 0.03487 |
| AMM (swap, mean of 100) | Anchor | 102616 | 2100 | 0.26468 |
| AMM (swap, mean of 100) | Rust (solana-program) | 19344 | 1111 | 0.05026 |
| AMM (swap, mean of 100) | Rust (pinocchio, no_std) | 12104 | 743 | 0.03161 |

Compute units are per call: hello's one call, an increment of the counter,
and the mean of 100 swaps of random size for the AMM (Rattle 976–1,001;
Anchor 2,030–2,118; solana-program 1,040–1,128; pinocchio 672–760).
Deploy rent is the rent-exempt minimum of the program's ProgramData account:
the program plus the loader's 45-byte header. The Solana CLI reserves twice
the program's length by default, which roughly doubles these figures
(`deploy_lamports_cli_2x` in [`results.json`](results.json)).

## What it shows

**Where Rattle wins**

* **Size, on small programs.** hello is 776 bytes: 4.5× smaller than
  minimal Rust and 65× smaller than Anchor. The counter is about the size of
  minimal Rust (4,728 vs 4,832 bytes) and 18× smaller than Anchor. Size sets
  the rent to deploy, so deploy cost follows the same ratios.
* **Compute, on small programs.** hello costs what minimal Rust costs (110
  vs 107 units). The counter costs less than standard solana-program Rust
  (480 vs 607) and a third of Anchor (1,510).
* **Compute, against standard Rust and Anchor, on arithmetic.** An AMM swap
  costs 987 units: less than solana-program Rust (1,111) and under half of
  Anchor (2,100). It needs a 128-bit multiply and divide, which rattle-svm
  compiles from its `u128` type: 32-bit partial products, and Knuth's
  long division on 32-bit digits.

**Where Rattle loses**

* **Arithmetic, against minimal Rust.** The swap costs 1.3× minimal Rust
  (987 vs 743 units).
* **Compute in general, against minimal Rust.** rattle-svm keeps every value
  in a stack slot and has no register allocation or other optimization, so
  the counter costs 1.9× minimal Rust (480 vs 256 units).
* **Size, against minimal Rust, as programs grow.** The AMM is 22% larger
  than minimal Rust (13,368 vs 12,104 bytes), though still smaller than
  standard Rust (19,344) and a seventh of Anchor (102,616).

The known fix for the rest is keeping values in registers, which isn't built
yet.

### History

Each change to the compiler, with the benchmarks rerun after it. hello and
the counter are in [`results.json`](results.json) at each commit.

| Change | AMM swap (units) | AMM size (bytes) |
|---|---:|---:|
| Before `u128`: the division in Rattle, one bit per iteration | 7,056 | 14,712 |
| `u128` in the compiler | 987 | 13,368 |
| Optimizer: stack slots in registers, dead code | 987 | 13,360 |
| Optimizer: copy and constant propagation, constant folding | 777 | 11,216 |
| Optimizer: unreachable code, jump chains, jumps to the next instruction | 771 | 10,952 |
| Optimizer: loads of stack slots just stored, dead stores | 752 | 10,696 |

## Same behaviour, checked

Every implementation runs the same 113 calls, and the runner checks that they
agree before it reports anything:

* 5 increments; a counter the program doesn't own; a read-only counter; an
  increment past `u64::MAX`;
* swap before init; init; init twice; a zero swap; a swap that misses its
  slippage limit; then 100 random swaps in both directions.

For each call they must agree on success or failure, the numbers the program
logs (via `sol_log_64`), and the account state afterwards, down to the
lamport and the unit. Rattle and both Rust versions share one interface, so
their error codes must match too. Anchor has its own instruction format,
account discriminators and error codes, so for Anchor only the outcomes,
numbers and state are compared.

## Method

* Every program targets **sBPF v3**, the format mainnet deploys today.
  The Rust programs are built with `cargo-build-sbf --arch v3` and Solana's
  platform tools v1.57 (Rust 1.95), with `opt-level = 3`, `lto = "fat"`,
  `codegen-units = 1` and `overflow-checks = true`. Overflow checks are on
  because Rattle checks all arithmetic; Anchor's own templates enable them too.
* Programs run in [litesvm](https://github.com/LiteSVM/litesvm) 0.18.4
  with mainnet's feature set; compute units come from transaction metadata.
* Rattle programs are compiled by rattle-svm at commit `9d1f687`.

To reproduce:

```console
./run.sh
```

It rebuilds every program, reruns every call, checks agreement, and rewrites
`results.json`, `table.md` and `chart.svg`. It needs `cargo-build-sbf` with
platform tools v1.57, Rust 1.98.1 (rustup installs it from
`runner/rust-toolchain.toml`), and python3.

## Caveats

* These are three small programs. Real programs differ; treat the ratios as
  indicative, not general.
* rattle-svm is young and does no optimization; the Rust numbers come from
  LLVM at full optimization with link-time optimization. The comparison is
  as of today's compiler.
* The Anchor versions do more than the others: they check account
  discriminators and log each instruction's name. That's what idiomatic
  Anchor costs, and why it's measured idiomatically.
* Deploy rent leaves out the 36-byte program account and transaction fees,
  which are the same for every implementation.
* Compute costs are litesvm's, with mainnet's features; a validator charges
  the same schedule, but versions can drift.
