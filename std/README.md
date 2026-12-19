# The Rattle standard library

Plain Rattle modules for writing Solana programs: the parts every program
needs, written once and tested in Solana's VM
([`tests/tests/std.rs`](tests/tests/std.rs)).

| Module | What it gives you |
|---|---|
| [`accounts`](rattle/accounts.rt) | `begin` (exact account count, no duplicates), `account(input, i)` as a typed `&mut Account`, instruction data, the program's own id, and checks: signer, writable, owner, data size, key |
| [`pda`](rattle/pda.rt) | seeds, `find`, `is` and `is_with_bump` for program addresses, ready to sign calls with |
| [`cpi`](rattle/cpi.rt) | system transfer and create account; SPL Token transfer, mint, burn, approve, initialize mint; associated token accounts; and the low-level `meta`, `info`, `call` for any program |
| [`token`](rattle/token.rt) | SPL Token's `Mint` and `TokenAccount` layouts as structs, and `is_mint`, `is_token_account`, `is_token_account_of` |
| [`math`](rattle/math.rt) | `mul_div_down`/`up` through u128, basis points rounded either way, `narrow`, `min`, `max`, `isqrt` |
| [`logging`](rattle/logging.rt) | labelled logs of values, u128s, keys and accounts |

## Using it

With the `rattle` command ([`cli/`](../cli)), one line loads it and `rattle
build` provides the files:

```rust
mod rattle;
use rattle::accounts::*;
```

With `rattle-svm` alone, point at this folder:

```rust
#[path = "path/to/std/rattle/mod.rt"]
mod rattle;
```

## Rules it follows

* **Duplicates are refused.** `begin` fails if any account appears twice in
  an instruction, which rules out a whole class of aliasing bugs. A program
  that must accept the same account twice can't use `begin`.
* **Account positions survive resizes.** `begin` records each account's
  starting data length, and every walk uses it, so `account(input, i)` is
  right after a call to another program grows an account.
* **Calls check the program they call.** Each high-level call refuses a
  program account whose key isn't the real program, returning
  `WRONG_PROGRAM`.
* **The heap's first 2 KiB are the library's** (the structures calls take);
  use `rattle::USER_HEAP` onward.
