# Design notes for 0.5.0: generics, and structs and tuples by value

Plans, not reference: [LANGUAGE.md](LANGUAGE.md) says what rattlec
compiles today. Each part lands as 0.4.0's features did: interpreter and
compiler together, the differential generator extended, at least 2 x 100k
cases with no difference, VM tests, documentation with compiled
examples, and an audit before release.

## Generics (gap 4)

### What

```text
fn largest<T>(xs: &[T]) -> T { .. }
fn total<const N: usize>(xs: &[u64; N]) -> u64 { .. }
#[repr(C)]
struct Ring<T, const N: usize> { head: u32, items: [T; N] }
fn bytes<T>() -> u64 { T::SIZE }
```

Type parameters stand for the types the language has: integers, `bool`,
`Pubkey`, and structs (by reference, `&T`, or held in place). Const
parameters are `usize` numbers. There are no traits: what a body does with
a `T` (`+`, `<`, a field) is checked when it is instantiated, and the
error names both the use and the generic definition.

### How: monomorphization before code generation

1. The parser keeps generic items as templates instead of refusing them
   (today: `generic functions aren't supported yet`).
2. A pass after module resolution (where `size_structs` runs now) finds
   every use, with its type arguments written (`largest::<u64>(xs)`) or
   inferred from the arguments' types, the way `type_of` types an
   expression, and makes one copy per distinct set of arguments, with the
   parameters replaced. Instances are named by their arguments
   (`largest<u64>`), which no program can write as a name, so they can't
   clash with its own.
3. Instances can make more instances (a generic calling a generic). A
   limit of instances per item (64) and of depth (8) stops a runaway, with
   an error that says which.
4. Code generation, the interpreter and the optimizer then see ordinary
   functions and structs: nothing below the pass changes, and the
   differential test covers instances as it covers any code.

`T::SIZE`, `T::at`, `T::slice_at` work on a struct `T`; for an integer
`T`, `T::SIZE` is its width, and `T::MAX`/`T::MIN` its bounds, as today
for named types.

### Account data and the IDL

A generic struct as account data (`Account<Ring<Order, 16>>`) is an
instance like any other. The IDL names it by its instance name in both
formats (`Ring<Order, 16>`; in Anchor's, `Ring_Order_16`), and its
discriminator is SHA-256("account:" + that name). Clients must use the
same name, which the IDL gives them; a test fixes the rule.

### Tests

The generator writes generic helpers over the types it already uses and
calls them at several instances; coverage needles for type and const
parameters, inference, explicit `::<..>`, and a generic struct held in
place. Errors: an operation `T` doesn't have, too many instances, an
uninferrable `T`.

### As built (step 1: generic functions)

Generic functions are in, as above: `compiler/src/mono.rs` runs in
`modules::load` after `resolve`, so the code generator and the interpreter
both see only instances. What differs from the plan:

- Inference has its own small typer (locals, parameters, literals with a
  suffix, casts, fields, calls, `slice_at`, method results), not
  `type_of`, as it runs before code generation. A number with no suffix
  counts as a `u64`: there is no expected type to go by, so the
  differential generator casts its inferred arguments.
- `T` can also be a tuple or an `Option`; `Pubkey` isn't separate (it is
  `&[u8]`, which `&[T]` with `T` a `u8` gives).
- `&[T; N]` for integers is now allowed everywhere (a slice with its
  length checked on entry, as for structs). `N` isn't inferred: a local
  array can't be passed as a slice, so it is always written.
- A const argument can be arithmetic in braces (`{ N + 1 }`), which is
  what lets instances make instances and the depth limit be reached.
- Errors in an instance carry help naming it and the call that made it.

Generic structs (and so the account-data and IDL rules above) are the next
step; until then `struct W<T>` says `generic structs aren't supported yet`.

## Structs and tuples by value (gap 5)

### What

```text
let p = Point { x: 1, y: 2 };       // a struct value, on the stack
let q = p;                          // a copy
let r = *account.position;          // a copy out of account data
*account.position = q;              // a copy into it
fn mid(a: Point, b: Point) -> Point { .. }
fn pair(t: (u64, u64)) -> (u64, u64) { .. }
```

Today a struct exists only behind a reference (`S::at`, account data, an
argument), and tuples only as `let` and return values of up to 4 words.

### How

- **Where a value lives.** A struct or tuple value gets a slot in the
  stack frame, at its alignment; its fields are loads and stores there,
  as through a reference. `&p` gives a `&mut S` to the slot, so every
  function that takes a reference takes a local too.
- **What "cheap" means.** A value of at most 4 words (32 bytes) is passed
  and returned in registers, as tuples are now. A larger one is passed
  by a pointer to a copy the caller makes, and returned through a slot
  the caller provides. *As built (struct values):* every struct value
  is passed as a pointer to the caller's copy, whatever its size, and
  returned through a pointer the caller passes first (in r1). One rule
  for all sizes keeps a value's fields where its struct's layout puts
  them (padding and alignment as in memory, so `*r = v` is one copy),
  and costs a call two instructions more than registers would for the
  smallest values. Functions taking or returning values aren't inlined. A value over 256 bytes is refused, with help to
  use a reference: the stack is small, and a frame's size is fixed when
  the function is compiled.
- **Copies.** `let q = p`, `*r = q` and passing a value copy its bytes
  (word stores when aligned, `memcpy` past 64 bytes). No move semantics:
  a value stays usable after it is copied, as a `Copy` type in Rust.
- **The optimizer.** It assumes no code reads the stack by address. A
  slot whose address is taken is marked, and the passes that keep slots
  in registers, forward stores to loads or remove dead stores leave a
  marked slot alone. This is also what audit L1's suggested follow-up
  (copying padded struct arguments to the stack, not the heap at
  `0x3_0000_7000`) needs; that change can come with this one. *Done:*
  up to 256 bytes, the copy is a struct value in the dispatcher's frame.
- **Tuples** become values the same way: as parameters, in struct fields,
  and in arrays. *As built:* as parameters (and `mut` ones), with
  element and whole assignment; they stay in registers and slots, as
  before. Not in struct fields or arrays: memory has a layout and a tuple
  has none (Rust leaves it unspecified, and account clients have no tuple
  type); a struct is the way to name one there.

### Tests

The generator makes struct literals, copies in and out of the heap,
values passed to and returned from helpers (both sizes of each, around
the 32-byte line), and checks that a copy doesn't alias its source.
VM tests run a program that keeps values and references to them in one
frame, against the optimizer on and off.

## Order

Gap 5's frame slots and the optimizer change come first: generic code over
values needs them, and the L1 follow-up does. Then generics. Typed CPI
helpers (gap 6) shipped in 0.4.0.
