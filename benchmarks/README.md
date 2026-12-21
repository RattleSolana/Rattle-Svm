# Benchmarks

The same three programs, written four ways, measured in Solana's VM:

* **Rattle**, compiled by rattlec: [`examples/hello.rt`](../examples/hello.rt),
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
| hello | Rattle (rattlec) | 736 | 105 | 0.00234 |
| hello | Anchor | 50088 | 288 | 0.12942 |
| hello | Rust (solana-program) | 10552 | 154 | 0.02762 |
| hello | Rust (pinocchio, no_std) | 3456 | 107 | 0.00934 |
| counter (increment) | Rattle (rattlec) | 2256 | 254 | 0.00625 |
| counter (increment) | Anchor | 83568 | 1510 | 0.21563 |
| counter (increment) | Rust (solana-program) | 11000 | 607 | 0.02877 |
| counter (increment) | Rust (pinocchio, no_std) | 4832 | 256 | 0.01289 |
| AMM (swap, mean of 100) | Rattle (rattlec) | 7480 | 512 | 0.01971 |
| AMM (swap, mean of 100) | Anchor | 102616 | 2100 | 0.26468 |
| AMM (swap, mean of 100) | Rust (solana-program) | 19344 | 1111 | 0.05026 |
| AMM (swap, mean of 100) | Rust (pinocchio, no_std) | 12104 | 743 | 0.03161 |

Compute units are per call: hello's one call, an increment of the counter,
and the mean of 100 swaps of random size for the AMM (Rattle 504–527,
Anchor 2,030–2,118; solana-program 1,040–1,128; pinocchio 672–760).
Deploy rent is the rent-exempt minimum of the program's ProgramData account:
the program plus the loader's 45-byte header. The Solana CLI reserves twice
the program's length by default, which roughly doubles these figures
(`deploy_lamports_cli_2x` in [`results.json`](results.json)).

### Logging, like for like

Every implementation logs the same lines, through the same two syscalls:
`sol_log_` for a message (100 units for one under 100 bytes) and
`sol_log_64_` for the numbers (100 units). hello logs once; an increment
and a swap twice. Anchor also logs the instruction's name (`Instruction:
SwapXForY`, its default), one more call. Those calls are a fixed cost on
each side, and a large share of these small programs, so here are the
units without them (`log_syscall_cu` and `cu_without_log_syscalls` in
[`results.json`](results.json): the runner prices each call's
`Program log:` lines as the VM does, the larger of 100 and the message's
length for a message and 100 for a line of numbers; `rattlec profile`
shows the same 200 units in syscalls for a Rattle swap):

| Program | Rattle | Rust (pinocchio) | Rust (solana-program) | Anchor |
|---|---:|---:|---:|---:|
| hello | **5** (105) | 7 (107) | 54 (154) | 88 (288) |
| counter (increment) | **54** (254) | 56 (256) | 407 (607) | 1,210 (1,510) |
| AMM swap (mean of 100) | **312** (512) | 543 (743) | 911 (1,111) | 1,800 (2,100) |

Excluding log syscalls, this swap uses 57% of pinocchio's compute units.
With logging included it uses 69%.

## What it shows

**Where Rattle wins**

* **Size.** hello is 736 bytes: 4.7× smaller than minimal Rust and 68×
  smaller than Anchor. The counter (2,256 bytes) and the AMM (7,480) are
  smaller than minimal Rust (4,832 and 12,104), and a thirty-seventh and a
  fourteenth of Anchor. Size sets the rent to deploy, so deploy cost
  follows the same ratios.
* **Compute, on arithmetic.** An AMM swap averages 512 units. The other
  averages are 743 for minimal Rust, 1,111 for solana-program Rust and
  2,100 for Anchor. Rattle's most expensive swap (527) costs less than minimal Rust's
  cheapest (672). It needs a 128-bit multiply and divide, which rattlec
  compiles from its `u128` type (32-bit partial products, and Knuth's long
  division on 32-bit digits), and its optimizer keeps the hot values in
  registers.
* **Compute, on the counter.** An increment costs 254 units against minimal
  Rust's 256, solana-program Rust's 607 and Anchor's 1,510.

**How close it is, and what wasn't given up**

* On the counter and on hello (105 vs 107) Rattle leads minimal Rust by 2
  units: call those ties.
* Every Rattle addition is still checked unless the optimizer proves it
  can't overflow. The counter's source didn't change; the optimizer now
  knows, for example, that an address a load just read through is below
  2^36 (every mapped region ends below 2^35), so adding a small offset to it
  can't overflow, and that check goes. The Rust programs are built with
  `overflow-checks = true` too; pinocchio's counter finds its account with
  unchecked pointer offsets.
* These are three small programs. A program that needs more than r6..r9 for
  its hot values, or that rattlec's simple code generator handles badly,
  can still cost more than hand-written Rust.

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
| Optimizer: comparisons straight into jumps, loads into their copies | 697 | 10,200 |
| 0.1.0, then: registers a return or a call doesn't read are dead | 668 | 9,856 |
| Optimizer: facts across branches; the entry's input address, constant arguments | 622 | 9,136 |
| Optimizer: syscalls' and callees' argument counts; boolean jumps | 613 | 9,056 |
| Optimizer: jumps whose outcome is known go straight on | 600 | 8,960 |
| Optimizer: inverted branches, unreached functions; small functions inlined | 564 | 8,400 |
| Optimizer: value ranges, address additions folded into offsets | 545 | 7,992 |
| v0.4.0 and the current run, including widened multiply optimizations | 512 | 7,480 |

The counter went from 3,472 bytes and 327 units to 3,192 and 322 when
`examples/counter.rt` moved to typed accounts (structs): a field read is one
load at a fixed offset, where the raw version added offsets at run time.
`examples/counter_raw.rt` keeps the raw version.

The optimizer's whole effect, from `u128` to now:

| Program | Size before | Size after | Units before | Units after |
|---|---:|---:|---:|---:|
| hello | 776 | 736 | 110 | 105 |
| counter (increment) | 4,728 | 3,472 | 480 | 327 |
| counter, with structs | 3,472 | 3,192 | 327 | 322 |
| AMM (swap, mean of 100) | 13,368 | 10,200 | 987 | 697 |

Since 0.1.0, with the same source:

| Program | Size, 0.1.0 | Size now | Units, 0.1.0 | Units now |
|---|---:|---:|---:|---:|
| hello | 736 | 736 | 105 | 105 |
| counter (increment) | 3,192 | 2,256 | 322 | 254 |
| AMM (swap, mean of 100) | 10,200 | 7,480 | 697 | 512 |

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
* Rattle programs were compiled at [`35110d3`](https://github.com/RattleSolana/rattlec/commit/35110d3c13d1686f3be198c75ee42656a5c41c5f).
  We also ran the same inputs with v0.4.0. All three Rattle programs
  matched that release in size and compute units.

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
* rattlec uses its default optimizer. The Rust programs use LLVM with
  link-time optimization.
* The Anchor versions do more than the others: they check account
  discriminators and log each instruction's name. That's what idiomatic
  Anchor costs, and why it's measured idiomatically.
* Deploy rent leaves out the 36-byte program account and transaction fees,
  which are the same for every implementation.
* Compute costs are litesvm's, with mainnet's features; a validator charges
  the same schedule, but versions can drift.
