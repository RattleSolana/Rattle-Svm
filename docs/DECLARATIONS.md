# Which declarations run checks?

A specification is a statement the author wants to hold.
`rattlec build` leaves it unchecked. For example, `requires { amount > 0 }` lets
a zero amount reach the function body. For a rule that must hold at
runtime, write an executable check.

```rust
#[error]
enum PaymentError { ZeroAmount }

#[accounts]
struct Pay {
    #[signer]
    payer: Account,
}

#[instruction(0)]
fn pay(a: &Pay, amount: u64) -> u64 {
    if amount == 0 { return PaymentError::ZeroAmount; }
    0
}
```

The dispatcher checks that the payer signed. After those checks pass,
the handler checks the amount. Changing the body to return zero would
remove the amount check even if a specification still described it.
The [VM regression test](../harness/tests/accounts.rs) runs both versions
of this example with optimization on and off.

## Build policy

| Source | Normal build | `rattlec build file.rt --strict` |
|---|---|---|
| `requires`, `ensures` (including a named clause), `ghost` item or statement, `prove!` | Warn at each site. No runtime effect | Reject |
| `total`, `never_panics`, `partial` or `unconfined` on a function or as a file default | Warn at each site. No proof checked | Reject |
| `#![targets(..)]` | Warn. The target stays sBPF | Reject |
| `#![dialect(Rust)]` | Recognised dialect marker | Accept |
| Unused `#[accounts]` group | Warn that its checks do not run | Reject |
| Unknown or misplaced attribute, ignored argument, duplicate option or conflicting declaration | Reject | Reject |
| Valid instruction and account declarations | Generate ordinary executable checks | Same checks |

Strict mode turns **all** warnings into errors, including existing
reserved-memory warnings. It accepts only warning-free input and never
writes new output on a warning. Check the exit status, since files from
an earlier build can remain on disk. Strict compilation does not establish
a proof.

Use `rattlec build input.rt --require-proofs` to require a complete proof
of supported annotations on the same inputs as the binary. All other
warnings are errors. This mode requires Z3 and at least one annotated
function. A failed proof stops the build before writing any outputs.

Run [`rattlec prove`](PROOFS.md) separately for supported contracts on pure
functions. It checks preconditions at reached calls inside the model
and checks each postcondition for all inputs satisfying its assumptions.
It leaves build warnings and runtime behavior unchanged.

In normal builds, review the warnings. rattlec preserves the text of function contracts
in the parsed syntax tree and skips the contents of proof blocks.
It does not give mathematical notation a second meaning as machine
arithmetic. No step in this build checks a proof against the emitted
sBPF. A proof for a different backend would need a separate argument
connecting it to the Solana program.

## When accounts are checked

A handler's first parameter must refer to a declared `#[accounts]`
struct. The dispatcher decodes the arguments, attempts to load the
group, calls the handler on success and finishes the account changes
only if the handler returns zero. A manual entry point must call
`Group::load(input)` before relying on those checks. The compiler follows
calls from the entry point to find unused groups, including in imported
files. A second diagnostic reports paths that may return success without
loading **any** declared group. It follows helpers, returns, branches,
short-circuit expressions and loop exits. Different branches may load
different groups. A path that aborts or returns a known nonzero code can
skip loading. Direct construction such as `Group::at(address)` also warns.

For example, `if n > 0 { let a = Group::load(input); } 0` can return
success when `n` is zero. Returning an explicit error for zero and then
loading the group makes the intended paths clear. See the
[compiler cases](../compiler/tests/declarations.rs) and
[VM example](../harness/tests/accounts.rs).

The analysis is conservative. It treats unknown values as possibly zero
and may warn on an infeasible path or an intentionally account-free
success. It cannot establish which group a business rule needs, the
origin of the input pointer or the ordering of every raw memory access.
Prefer generated dispatch when the required accounts depend on a tag.

The [language reference](LANGUAGE.md#accounts-and-instructions) gives the
syntax. The [error table](IDL.md#errors) maps codes to failed checks.

| Declaration | Executable effect | VM tests |
|---|---|---|
| `#[instruction(N)]`, `#[accounts]` | Select a handler by tag, decode arguments, require enough distinct declared accounts. Additional accounts need the program's own checks | [Dispatch](../harness/tests/accounts.rs), [arguments](../harness/tests/args.rs) |
| `#[signer]`, `#[writable]` or `#[mut]` | Check the supplied account flags. A signature alone does not identify an expected authority | [Flags](../harness/tests/accounts.rs) |
| `Account<T>`, `#[owner]`, `#[address]`, `#[discriminator]` | Check the declared owner and address, required data size and type tag. Bare `Account` has no implicit owner requirement | [Account types and manual loading](../harness/tests/accounts.rs), [discriminators](../harness/tests/discriminators.rs) |
| `#[seeds]`, `#[mint]`, `#[token]` | Match the derived address or validate token program, kind, state and specified relationships. Use `no_extensions` to refuse extensions | [Addresses, mints and token accounts](../harness/tests/accounts.rs) |
| `#[init]`, `#[init(payer = ..)]` | Check fresh data and initialise its discriminator. With a payer, create or adopt the account first | [Initialisation](../harness/tests/create.rs) |
| `#[has_one]`, `#[constraint]` | Compare stored keys or evaluate executable conditions after loading and before the handler. Each can be repeated | [Conditions and custom errors](../harness/tests/constraints.rs) |
| `#[realloc]`, `#[close]` | Resize during loading, settle refunds and close designated accounts on successful return | [Resize](../harness/tests/realloc.rs), [close](../harness/tests/create.rs) |

Argument seeds, creation with a payer, resizing and closing require
`#[instruction]` dispatch. Using a manual loader with those features is
a compile error. Error enums name return codes and events describe log
data. Neither adds a business rule. Client metadata describes the
interface and cannot enforce it.

## Tool authors

Use [`build_files`](../compiler/src/lib.rs) with `WarningPolicy::Warn`
to get the output and located warnings from the same compilation, or
`WarningPolicy::Deny` to return a compile error on warnings.
Native callers can select `WarningPolicy::RequireProofs` to receive
the successful proof in `build.proof` and reject all other warnings. Use
`build.idl(name)` for that compilation's interface. Byte-only
helpers keep their existing signatures and discard diagnostics on
success. `warnings_files` is available for callers needing only warnings.
The browser wrapper returns a `warnings` string on successful compiles.
The language server publishes warnings with severity 2. See the
[compiler tests](../compiler/tests/declarations.rs) and
[editor tests](../compiler/tests/lsp.rs).
