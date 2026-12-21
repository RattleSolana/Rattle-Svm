# Devnet examples

These records describe earlier builds. Devnet state can change, and the
current compiler can emit different bytes. Run commands from the repository
root. See the [playground](../playground/) to compare deployed bytes.

## Live on devnet

The examples as compiled by rattlec 0.1.0, deployed on Solana devnet,
with byte comparisons in the [browser playground](../README.md#runs-in-your-browser).

| Example | Program |
|---|---|
| [`unlock.rt`](../examples/unlock.rt) | [`AFTvzSSvefzUSKLEouedr2RBiitVyoeoAx5h16n6JnkC`](https://explorer.solana.com/address/AFTvzSSvefzUSKLEouedr2RBiitVyoeoAx5h16n6JnkC?cluster=devnet) |
| [`counter.rt`](../examples/counter.rt) | [`2Nxj6HWnyw6cjD7UMoTQgEgKguBGyoc2o4RMksbqmJPS`](https://explorer.solana.com/address/2Nxj6HWnyw6cjD7UMoTQgEgKguBGyoc2o4RMksbqmJPS?cluster=devnet) |
| [`amm.rt`](../examples/amm.rt) | [`BJVFp5v9PL6UNFA9y3cWFicgdS76M1dU7QtN3FMxEPsq`](https://explorer.solana.com/address/BJVFp5v9PL6UNFA9y3cWFicgdS76M1dU7QtN3FMxEPsq?cluster=devnet) |
| [`bonding_curve.rt`](../examples/bonding_curve.rt) | [`9omF6fdqVGj82BwMiZXsLF4191y3AVqG5ZDFUtsR6QQS`](https://explorer.solana.com/address/9omF6fdqVGj82BwMiZXsLF4191y3AVqG5ZDFUtsR6QQS?cluster=devnet) |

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

## A constant-product AMM, in Rattle, on devnet

[`examples/amm.rt`](../examples/amm.rt) is an x · y = k pool with a 0.3% fee,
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

## Cross-program invocation and real SPL tokens

rattlec programs can call other programs and sign for their own program
addresses, through `sol::invoke_signed`, `sol::try_find_program_address`
and `sol::create_program_address`. [`lib/cpi.rt`](../lib/cpi.rt) is a library
module that builds the runtime's C-ABI structs; programs import it with
`#[path = "../lib/cpi.rt"] mod cpi; use cpi::*;`.

[`examples/token.rt`](../examples/token.rt) creates an SPL Token mint at one of
its program addresses, with another program address as the mint authority,
so only the program can mint. It mints and transfers real tokens, and checks
that the system and token program accounts are the real programs.

Live on devnet:

* Program: [`FUKbnVB42cTaw2qQ7Lv19FsNiZq7EHvah7Q2DW4HgNUc`](https://explorer.solana.com/address/FUKbnVB42cTaw2qQ7Lv19FsNiZq7EHvah7Q2DW4HgNUc?cluster=devnet)
* Mint: [`5KZZUkVkeVvvDue521dEVLo9NW5yMboUG3NpzfcwM6q7`](https://explorer.solana.com/address/5KZZUkVkeVvvDue521dEVLo9NW5yMboUG3NpzfcwM6q7?cluster=devnet)
* Create the mint: [`65wJz7A8…`](https://explorer.solana.com/tx/65wJz7A83q54kdxKiEBgYYDxYuUZzXnJz1sua1EfUjSY1DufqrQ1pKKXCsZKGP1sJ1woDsrgRLhBCTsucJLJqMES?cluster=devnet),
  mint 1,000: [`4Lu8RVuk…`](https://explorer.solana.com/tx/4Lu8RVuknMmAGSP5fW8iJe3P3FQ1YbtdkJGSwZNDBsjMeNcn8G83JWLvCEfPZMNMewwqnV4GrCys7f8RSoMwULhz?cluster=devnet),
  transfer 250: [`3QGpMxgw…`](https://explorer.solana.com/tx/3QGpMxgwbiu5unqVyRgczrs7jxj9nBMELqRxuySAxADLkS9xU2UYYnnQSqji77S9VYe5bqUVSvEh8VxdYhqifmDd?cluster=devnet)

In Solana's VM ([`harness/tests/cpi.rs`](../harness/tests/cpi.rs)): SOL moves
through the system program only with the payer's signature; the program
creates an account at its own address and refuses any other; the mint's
authority is the program's address; minting with another authority or a
fake token program is refused, as is a transfer without the owner's
signature.

## Building, testing, deploying

```console
cargo test                                # the compiler
cd harness && cargo test --release        # the examples, in Solana's VM
```

The [deployment tools](../deploy) use the upgradeable loader. The following
commands are intended for devnet with disposable test accounts.

```console
cd deploy
cargo run --release --bin rattle-svm-deploy -- program.so program-keypair.json payer.json https://api.devnet.solana.com
cargo run --release --bin call -- <program-id> payer.json https://api.devnet.solana.com 2121454c54544152
cargo run --release --bin counter -- <program-id> counter-keypair.json payer.json https://api.devnet.solana.com
cargo run --release --bin amm -- <program-id> pool-keypair.json payer.json https://api.devnet.solana.com <tag> <a> <b>
```
