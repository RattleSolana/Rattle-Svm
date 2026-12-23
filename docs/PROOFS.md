# Proving pure Rattle functions

`rattlec prove` uses the Z3 solver to check a **source model**. The compiler
translates pure functions to SMT-LIB, checks that the domain has a witness
and rules out counterexamples to each requested property. A normal build
never runs this command or turns a contract into a runtime guard.

## Try it

Install [Z3](https://github.com/Z3Prover/z3) and check that `z3 -version`
works from your shell. Use the native compiler from this checkout.

```sh
cargo run --locked -- build examples/fees.rt --require-proofs -o fees.so
```

The [fee example](../examples/fees.rt) rounds a percentage up to a whole
unit. It widens the multiplication to `u128` and checks the result before
narrowing it to `u64`. The solver checks five obligations. At least one
input satisfies the rate limit. Arithmetic succeeds and the abort arm is
unreachable. The fee stays within the amount, covers the exact product
when scaled, and is the smallest whole number that does so.

Change `remainder > 0` to `remainder > 1` in a copy and rebuild it.
The `covers` postcondition fails. One counterexample is an amount of 1
at 1 basis point. The exact fee is 0.0001 units, so charging 0 instead
of 1 violates the rounding rule. The solver may find another example.
The [VM regression](../harness/tests/accounts.rs) runs both versions
at that boundary and checks signatures, invalid rates and large amounts.

```sh
(cd harness && cargo test --release --locked --test accounts fee_quote)
```

The native `--require-proofs` policy checks **every annotated function**
using the same parsed program as the binary and IDL. It fails on an
empty proof scope, any unresolved obligation or any other warning.
It never accepts a previous proof. Neither `--strict` nor a function
selector can be combined with this policy. `--no-opt` is supported.
The report goes to standard error so assembly remains on standard output.
On a proof failure no assembly, executable or IDL is written. Existing
files remain untouched. Always check the exit status before using them.

For a standalone proof or a replayable export, run the following commands.

```sh
cargo run --locked -- prove examples/capacity.rt --emit-smt2 RattleProof.smt2
cargo run --locked -- prove examples/unlock.rt --function opens
```

The [capacity example](../examples/capacity.rt) checks two functions.
`remaining(capacity, used)` assumes `used ≤ capacity`, subtracts without
underflow and returns a value bounded by `capacity`. Its caller `free_slots`
first handles `used > capacity`. The proof checks that the call reaches
`remaining` only with valid inputs. Changing `>` to `<` in that branch makes
the proof fail.

The instruction handler and signer check are outside the pure model.
The [VM test](../harness/tests/accounts.rs) separately exercises the
compiled program with and without optimization, including missing
signatures, zero capacity, overcapacity and the maximum `u64`.

The second command checks only `opens` and lists the omitted entrypoint.
Proving all of [unlock.rt](../examples/unlock.rt) stops at the entrypoint,
which reads runtime memory. Use a full module path such as `logic::limit`
to select an imported function.

## Read the report

With no selector, the command starts at **every function** with a
`requires` or `ensures` clause or a `#[total]` or `#[never_panics]`
attribute. For each selected function it proves the following.

1. **The domain has a witness.** At least one typed input satisfies all
   `requires` clauses together. An inconsistent domain is an error.
   The report includes concrete input values when there are parameters.
2. **Evaluation succeeds under those preconditions.** Every reached
   arithmetic operation is defined and stays in range. Every reached
   call satisfies the callee's preconditions. A discarded `let` binding
   must still succeed. The model follows the chosen `if` branch and the
   short-circuit rules for `&&` and `||`. The accepted call graph is
   acyclic and contains no loops, so evaluation is structurally finite.
   This is the scope of `total` and `never_panics`.
3. **Each `ensures` clause holds.** Each check ranges over all
   inputs in the domain and checks both successful evaluation and the
   claimed result. The witness from step 1 does not limit these checks
   to one example.

The command follows calls through the resolved program, including
imported modules. Annotated callees get their own checks. Unannotated
pure helpers are expanded and checked **at their call sites only**. The
report also lists annotated functions outside a selected call graph.

**Unproved callers are assumptions.** An instruction handler reads account
memory, so the model cannot follow it. When code outside the proof calls a
function with a `requires` clause, nothing checks that clause at the call.
The report names each such call.

```text
assumed precondition: main (fees.rt:40:9) calls fee, which requires { bps <= 10000 }
```

Check each one by hand, or guard it with executable code. The build still
succeeds by default. Add `--deny-assumptions` to
`rattlec build --require-proofs` to fail instead and write no output.
The option rejects every unproved call, including one that follows a
correct runtime guard. The exported script lists the same calls by input
index, without file paths.

An empty scope, unknown selector, unsupported expression, inconsistent
preconditions or missing solver exits with an error. Timeouts and
`unknown` results are inconclusive and also stop the command. For a
failing property the command asks Z3 for input values to reproduce
the failure. No file is emitted for a failed check. `--emit-smt2` requires a
new file and never overwrites an existing one.

## Accepted language

| Part | Supported subset |
|---|---|
| Function types | `u64`, `u128` and `bool` parameters and result |
| Executable expressions | Literals, immutable bindings, nested blocks with a final expression, `if` with `else`, pure calls, `!`, `&&`, `\|\|`, comparisons and checked `+ - * / %` |
| Casts | Unsigned casts between `u64` and `u128`. Widening preserves the value. Narrowing keeps the low 64 bits. |
| Abort guards | `if condition { sol::abort(); }` with optional literal `sol::log` messages before the abort. The guard must evaluate safely and be false on every reached path. |
| Contract names | Original parameters, `result` only in `ensures`, same-module `u64` and `u128` constants, `u64::MAX` and `u128::MAX` |
| Contract values | `true`, `false`, unsigned literals through `u128::MAX`, `2 ^ N` for literal N from 0 through 128, parenthesized expressions |
| Contract operations | From high to low precedence, `¬ !`, `* ·`, `+ -`, `< ≤ > ≥`, `≡ ≠`, `∧`, `∨`, `→`, `↔`. ASCII `<= >= == != && \|\|` also work. Implication associates to the right. |
| Contract form | `requires [name] { proposition }` or `ensures [name] { proposition }` with an optional label and up to 256 tokens |

Specification arithmetic uses mathematical integers. In particular, a
true equation in a specification cannot excuse overflow in the body.
Equality on propositions means logical equivalence. Separate multiple
bounds with `∧`. The proof grammar is a subset of the mathematical
notation a build will preserve.

Casting the product after multiplication cannot prevent an overflow.
Use `a as u128 * b as u128` to widen both operands before multiplying.
To check for loss on a narrowing cast, state a property such as
`ensures { result == x }`. A guarantee that `x <= u64::MAX` must come
from a precondition or the path to the cast.

Mutation, loops, recursion, explicit `return`, references,
account access, general syscalls, signed integers and arbitrary proof scripts are
outside this model. The tool refuses unrelated build warnings even with
a selector. That includes unused account groups, reserved stores,
`ghost`, `prove!`, file defaults, `partial` and `unconfined`. A successful
standalone proof leaves the [strict build policy](DECLARATIONS.md) unchanged.

## Inspect and replay

`--emit-smt2` writes the exact queries sent to Z3. Each input file has
a SHA-256 digest in load order, with the root at index 0. Comments
identify the functions, the generated parameter names and the expected
answer to each query. The CLI also reports the solver version and the
digests of the query file and the ordinary optimized ELF.

```sh
z3 -smt2 -T:60 -t:5000 -memory:768 RattleProof.smt2
```

Check the response to **every** query. A domain query must return
`sat` with values for each input. The other queries assert the negation
of the property under that domain, so each must return `unsat`. A
successful solver exit alone is insufficient. `rattlec prove` checks
the entire response and rejects unexpected output. The command limits
Z3 to 60 seconds per run, five seconds per query and 768 MiB.

The [model](../compiler/src/prove/model.smt2) represents each expression
as its value and a success flag. The proof relies on the Rattle front
end, constant evaluation, translation and the installed Z3 solver.
The exported queries support replay, with no independent proof
certificate. Compare both the input and ELF hashes. A contract-only
change can leave the ELF unchanged.

The checks leave code generation, optimization, instruction dispatch,
account data and authorization, compute limits, VM execution and any
deployed executable outside their claim. Keep testing those separately.
The [integration tests](../compiler/tests/prove.rs) compare the model's
values and failures against the reference interpreter on boundary
inputs. Run them with
`cargo test --locked --test prove -- --include-ignored --test-threads=1`.
