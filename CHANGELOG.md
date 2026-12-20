# Changelog

All notable changes to rattlec (rattle-svm until 0.4.0). Versions follow semantic versioning.

## [Unreleased]

### Security
- Unknown and misplaced attributes, ignored arguments, conflicting
  declarations and duplicate account options are compile errors. An
  instruction must take a declared account group. A manual loader cannot
  use features that need dispatch, such as account closing. Previously
  these declarations could compile without the intended effect. The
  regression tests cover errors, diagnostics and execution in the VM.
- Audit of 482d38e, R1: a constant address in the stack (0x2_0000_0000
  up to 0x2_0004_0000, its 64 frames), given to a builtin that reads or
  writes memory, a syscall taking addresses, `S::at` or `T::slice_at`, is
  an error. The stack is the compiler's own, and since the optimizer keeps
  more slots in registers a store there could be lost or change a local.
  A computed stack address stays undefined behaviour (documented). Tested.
  Only arguments that are addresses are checked: a value stored, a length
  or a byte that happens to be in that range is a number (found by the
  differential test: `store_u64(heap, 8589934592)` was refused). Tested.
- Audit of 76af404..17ae5b5, bug 1: that change stopped checking
  `memcmp`'s fourth argument, where it writes its result (and
  `try_find_program_address`'s bump), so `memcmp(a, b, 8, 0x2_0000_0ff8)`
  compiled. Which arguments are addresses now comes from one table beside
  the builtins' signatures (`codegen::address_args`), and a test requires
  an entry for every builtin. Tested failing first.
- Audit of 76af404..17ae5b5, bug 2: a reference into a struct value in a
  stack frame could outlive it, returned (`&mut p`, through a `let`, or
  in a tuple), given out of the block declaring the value, or stored in
  memory directly or by a function its parameter is passed to, and then
  pointed at reused stack. Each is now an error, as Rust's E0515 and
  E0597 are (the reference rules in docs/LANGUAGE.md). Tested failing
  first.
- Re-check of that rule: a block whose value was a local declared in it
  (`{ let r = &mut p; r }`, and so an `if`, `if let` or `match` arm
  ending that way) lost what the reference pointed into, as the block's
  names were gone by the time it was asked, so every one of the rules
  could be got round. What a block's value points into is now worked out
  while its names are in scope. Tested failing first, with each reported
  form and 600 random nests of blocks, `if`s, `if let`s, `match`es,
  tuples and calls at each place a reference could escape (all refused),
  and the same nests around memory (all compile).
- A second re-check: the rule followed a loop's body once, so a variable
  read before the assignment that, on the previous pass, gave it a
  reference into the frame (`while .. { s = r; r = &mut p; }`) slipped
  by, also into memory and through a function's parameters. Each loop's
  assignments are now followed until what each variable can point into
  stops growing. Tested failing first, with the reported forms and 400
  random chains of variables, assigned in random orders, in loops and
  loops in loops. That following stopped after 64 passes and went on with what
  it had, so a chain of 65 or more variables, linked in reverse, still
  slipped by; it now goes on until nothing grows, which always ends.
  Tested failing first with chains of 63 to 200 links, and a 200-link
  one that is fine compiling quickly.
- The interpreter refused list methods on a `mut` struct value parameter
  (`fn f(mut b: Bag) { b.items.push(1); }`), which compiles; it now runs
  them. The differential generator's value helpers now change their
  copy's lists, and a VM test covers it.
- An instruction whose padded struct arguments fill its dispatcher's 4 KiB
  frame now gets an error naming them, with their sizes, and suggesting
  `#[repr(C, packed)]`, instead of "this function needs more than its 4
  KiB stack frame". A test also checks that a padded argument reads the
  same after its handler calls another program.
- Audit of 482d38e, R2: a test that the optimizer's range analysis never
  removes a local array's index check while the index can be out of bounds
  (`harness/tests/bounds.rs`: eight programs over every byte of input,
  in the VM and the interpreter).
- Audit of 482d38e, R3: each syscall given an address in a stack frame
  (the rent and clock sysvars, `sha256`'s slice) is checked, when it is
  compiled, to reach no more bytes than the region made for it; a test
  holds those sizes to the runtime's `Rent` and `Clock`.
- Following assignments round a loop didn't always end, as the entry above
  said it would: a variable declared inside the loop starts again each
  time it is looked at, so assigning it anything that points into the
  frame (`let mut w = P { .. }; w = same(w);`) counted as growing every
  time, and the compiler never finished. Only what outlives a look at the
  loop now counts: its variables from before the loop, and what its
  blocks give. A loop inside it is looked at until it settles, counting
  what outlives one look at that inner loop, so a reference carried
  round an inner loop through an outer loop's own variable is still
  followed. Found by the differential generator's new generic calls;
  tested failing first, with programs that must still be refused through
  one and two inner loops.

### Source proofs
- Added [`rattlec prove`](docs/PROOFS.md) and `prove::prove_files` for
  pure `u64` and `bool` functions. Z3 checks the input domain, checked
  operations, preconditions at calls and named postconditions, and
  reports failing inputs. Select a function with `--function` or
  export the standalone source with `--emit-smt2`.
- Added a [capacity example](examples/capacity.rt) with a separate VM
  test. Builds still warn about unchecked contracts. The source model
  makes no claim about generated sBPF.

### Build diagnostics
- Unchecked specifications and unused account groups now produce located
  warnings, including in imported files. `rattlec build --strict` treats
  all warnings as errors before writing any outputs. The language server,
  profiler and playground also show the warnings.
- `build_files` returns the code, warnings and access to the IDL from one
  compilation. See [which declarations run checks](docs/DECLARATIONS.md).

### Optimizer
- Slots are private one by one, not a whole frame at a time. A function
  that indexes a local array, passes more than five words of arguments, or
  reads a sysvar or hash into its frame used to keep every local in
  memory and remember nothing about its slots across a call or a store.
  The code generator now says which frame bytes it lets pointers reach
  (`Output::exposed`); the optimizer leaves those alone and treats the
  rest as before, so such functions keep their locals in r6..r9 and lose
  their dead stores (0.5.0's first step to struct and tuple values in the
  frame). Tested: the register use, and a VM program with every kind of
  pointer into its frame, optimizer on and off.

### Struct values
- A struct can be a value in the stack frame, not only a reference to
  memory: `let p = Point { x: 1, y: 2 }`, `Point::zeroed()`, `let mut`,
  field reads and writes, copies (`let q = p`, `q = p`), `*r` to read the
  struct a reference points at and `*r = v` to write one over it, a value
  given to a field holding that struct in place, values passed
  (`fn f(p: Point)`, `mut p`) and returned (`-> Point`), `&mut p`, and a
  value where a `&Point` is expected. A literal's padding is zero, never
  what the stack held before (found by the differential test: copied out,
  it would have put old stack bytes in memory; tested with a frame left
  dirty by an earlier call). Up to 256 bytes; copies are exact,
  unrolled up to 64 bytes and `sol_memcpy_` past that. Tuples and
  `Option`s of values, comparing values and logging them are refused with
  errors. In the interpreter too. Tested: VM programs (literals, copies,
  nesting, bytes fields of the wrong length, passing and returning, copies
  in and out of the heap that don't alias, a value replaced by one built
  from it), errors for misuse, and the differential generator, which now
  makes value blocks and value helpers (100k cases agree).
- A statement that starts with `if`, a loop, `match` or a block ends with
  it, as in Rust: `if c { .. }` followed by `*r = v` on the next line is
  two statements, not a multiplication. `{ .. }.f = v` still parses as
  one.
- `mut` on a parameter is kept for struct values (it was accepted and
  ignored).

### Instruction arguments
- Audit L1's follow-up: a struct argument with padding, of up to 256
  bytes, is copied into a struct value in the dispatcher's stack frame,
  not the heap at `0x3_0000_7000`, so no store the program makes can
  change it after its checks. A larger one keeps the heap copy (and the
  warning). Tested failing first: an instruction that writes over the old
  copy area, with a padded argument and an `Option` of one.

### Tuple values
- A tuple can be a parameter (`fn f(t: (u64, bool))`), passed in
  registers as its elements would be, and a `let mut` tuple's elements
  can be assigned (`t.0 += 1`), as can the whole of it (`t = (a, b)`).
  A struct field can't be a tuple (an error says to use a struct: a tuple
  has no layout in memory), nor can an array element, as before.
- `mut` on any parameter makes it the function's own copy to change, as
  in Rust (it was accepted and ignored).
- Tested: a VM program (pairs, a 128-bit element, a `&mut` element, a
  tuple among more than five words of arguments, `mut` parameters) in the
  VM and the interpreter, optimizer on and off; errors for misuse; the
  differential generator makes tuple functions that take a tuple of their
  own type and change or return it, and `let mut` tuples assigned by
  element and whole (100k cases agree). The generator's coverage test
  now looks at 3000 programs.

### Account discriminators

- `S::DISCRIMINATOR`: the 8-byte discriminator an `Account<S>`'s data is
  checked for, as a `u64` (a `#[discriminator(N)]` its accounts give, or
  the one its name gives), usable in expressions and `const`s, so a
  program needn't copy it by hand. An error where `S`'s accounts give
  different ones. Tested against the generated checks (an account that
  starts with it loads, others are refused) and both IDLs.

### Docs
- `docs/DESIGN-0.5.md`: the plan for 0.5.0's generics (monomorphized)
  and structs and tuples by value, and the roadmap entry for it.

## [0.4.0] - 2026-12-19

### Renamed: rattlec
- The project, crate, library and binary are now **rattlec** (repository
  github.com/RattleSolana/rattlec; the old URLs redirect). Release
  archives are `rattlec-vX-<target>` and the WebAssembly build is
  `rattlec.wasm` and `rattlec.js`; messages begin `rattlec:`. A
  `rattle-svm` binary ships alongside for this release: it prints one
  line on standard error saying the name changed, then works the same,
  byte for byte (tested). Entries below keep the old name.

### Security
- Audit of 68f5dd0/daf1d80, LOW: a program could name the hidden
  variables of the code the compiler writes (`__each0`, a `for` loop's
  index: `__each0 = 0` in the body restarted the loop; `__for0`,
  `__opt..`, ..). Names starting with `__` are now the compiler's own and
  a program can't use them, in any file; tested.
- Audit of e53de27, INFO: sizes of structs held in place saturate
  instead of overflowing (nested `[S; N]` could wrap the size in a
  release build, or panic a debug one); a struct over 10 MiB, the most
  an account holds, and a `List` of structs over 10,240 bytes, the limit
  of any `List`, are refused; tested in release and debug builds. The
  docs say `as_slice` keeps the length it was made with.
- Audit of e53de27, LOW: a struct with no fields held in place (a
  field, `[E; N]`, `List<E, N>`) had elements 1 byte apart in the VM and
  0 in the interpreter. It is now refused (`` `E` has no fields, so `B`
  can't hold it ``); tested.
- Audit of e53de27, LOW: a `&[S; N]` parameter took a slice of any
  length, so `xs[N - 1]` could be past it (bounds-checked, but not the
  promised N). A function now checks such a parameter's length as it
  starts. A `&mut [S]` is now named so in errors (`expected &[O], found
  &[O]` read as no difference). Tested in the interpreter and the VM.
- Audit of e53de27, LOW (miscompile): a `List` method bound its
  receiver and arguments to names a program could also use (`__l`,
  `__a0`), so `let __a0 = 42; b.prices.set(0, __a0)` stored 0. Its names
  are now ones the lexer can't produce. `l[i] = v` now evaluates the
  value before the list and the index, as Rust does (it bound the index
  first). Tested in the interpreter and the VM.
- Audit of e53de27, LOW: `sol::__addr` and `sol::__assert`, which only
  the compiler's own Rattle may use, could be called from an inline
  module, and wrong arguments to them crashed the compiler. Every
  program call of them is now refused (`` `sol` has no `__addr` ``), and
  bad arguments are errors; tested.
- Audit of e53de27, LOW: a `#[repr(C, packed)]` struct, as account
  data or held in place, wasn't marked packed in the IDLs, so a client
  would have laid it out with padding (16 bytes for a packed 9). Both now
  say `"packed": true` (Anchor's: `"repr": {"kind": "c", "packed":
  true}`); tested.
- Audit of e53de27, MEDIUM: the IDLs named a struct held in place (in a
  `List`, an array or a field) by the last part of its path, so
  `List<m::Inner, 2>` and a root `Inner` both became `Inner`, and
  Anchor's IDL used one's layout for both (dropping the padding before
  the 8-aligned slots): clients would have misread the account. They
  are now named by their path (`m::Inner`, `m_Inner` in Anchor's
  format); tested with two structs of one name.
- Audit L1: a padded struct argument is copied to the heap at
  `0x3_0000_7000`, which LANGUAGE.md still called the program's: a store
  there changed the argument after its checks. The memory map now lists
  the generated code's last 4 KiB, and `rattlec build` warns of a store to
  a constant address in it (`rattlec::warnings_files`).
- Audit L2: a `Vec<S>` argument of a struct with no fields was accepted:
  4 bytes could claim u32::MAX elements, and Borsh refuses such vectors.
  It, and `S::slice_at` of one, no longer compile. (I4: an element of 2^31
  bytes or more, which indexing's 32-bit multiply can't take, doesn't
  either.)
- Audit L3: two `&str`/`&[u8]` seeds side by side were ambiguous ("ab",
  "c" and "a", "bc" made one address); they no longer compile. A seed
  argument longer than 32 bytes made the derivation abort; it now fails
  the check with 2008 and a log saying so.
- Audit I3: the arguments `check` counted for seeds, and checked for name
  hash collisions, were the first 16 arguments, where the dispatcher lists
  the first 16 that can be seeds; both now use the dispatcher's list.
- Audit I2: a struct that is both an `#[event]` and an argument was listed
  twice in the Anchor IDL's `types`; it is listed once.
- Audit I1 (tests): a VM run that ran out of compute skipped every
  comparison. Now its logs must start the interpreter's, and the
  interpreter must have done enough work to need the units
  (`interp::Outcome::work`: steps plus what the runtime charges for each
  syscall, at least 1/16 of the budget) or hit its own step limit.

### Language
- Instruction arguments beyond integers and `bool`, in Borsh's layout:
  `Pubkey`, `[u8; N]`, `&[u8]` (or `Vec<u8>`), `&str`, `Option<T>`,
  `&S` for a plain struct (copied into its `#[repr(C)]` layout when it
  has padding) and `Vec<T>` of integers, `bool`s, `Pubkey`s or unpadded
  structs, which a handler reads as a bounds-checked slice. Decoding is
  strict: every length is checked against the data left, `bool`s and
  `Option` tags must be 0 or 1, strings must be UTF-8, and the data must
  end where the arguments do; anything else logs why and returns 101.
  Such arguments can be seeds (their bytes). Tests in the VM with
  `borsh`-encoded data, every short prefix, a byte too many, bad tags,
  bad lengths (up to `u32::MAX`) and invalid UTF-8.
  The differential generator makes `Option`s and slices too; 2 x 100k
  cases, 0 differ.
- `Option<T>`: `Some`, `None`, `is_some`, `is_none`, `unwrap`, `expect`,
  `unwrap_or`, and `if let` / `while let` on `Some(x)` and `None`.
- Slices `&[T]` of integers, `bool`s, `Pubkey`s and structs:
  `T::slice_at(address, len)` (refused if it would wrap the address
  space), `s[i]` (bounds-checked), `len`, `is_empty`, `as_ptr`.
- An `#[accounts]` struct may declare no accounts.
- `sol::walk_table()` and `sol::generated_loading()` name the generated
  loading's table and say whether it ran; with each account's starting
  data length at its header + 4, they are now a documented, tested,
  stable interface for libraries (LANGUAGE.md, "For libraries").
- `List<T, N>` fields: a `u32` length and N slots in place, for account
  data of a fixed size that holds a varying number of integers, `bool`s,
  `Pubkey`s or structs. `len`, `capacity`, `is_empty`, `is_full`, `l[i]`
  (read, write, compound), `get`, `set`, `push`, `push_zeroed`, `pop`,
  `swap_remove`, `clear`, `contains`, `as_slice`; every index is checked
  against the length, and a stored length past the capacity (bad data)
  stops the program before any read. Changing a list needs a `&mut`.
  Written in Rattle by the compiler, so the interpreter runs the same
  code. Tested in the VM: layout, `#[realloc]`, a full list, an index
  past the length, a corrupt length.
- Structs held in place: a field `S`, `[S; N]` (a bounds-checked slice
  of `&S`, `&mut` through a `&mut`) and `[Pubkey; N]`; a parameter
  `&[S; N]`, `&[S]` or `&mut [S]` takes such a slice. A struct that holds
  itself, or one with a reference field, is refused. Argument structs
  and events refuse these fields.
- `for x in s` over a slice, a local array, an array field, a `[u8; N]`
  or a `List`: an index loop, each element checked as `s[i]` is and a
  struct element a reference. The differential generator goes over
  arrays so, changing them as it goes; 100k cases, 0 differ.
- Fixed: the type of a block's value now sees the block's own `let`s, so
  a compound assignment whose right side is an `if let` or a block that
  binds a struct reference compiles (it was typed as `u8`).

### Library
- `system::create_or_adopt`: makes an account at an address whether or
  not someone sent it lamports first (`create_account` fails then, so a
  1-lamport gift could block it), topping up, allocating and assigning;
  tested on fresh and prefunded addresses.
- `token::require_classic`: SPL Token only, for programs that don't take
  Token-2022's extensions. lib/token.rt and LANGUAGE.md say what transfer
  fees, permanent delegates and transfer hooks mean for a vault, how to
  move lamports out of accounts with data, and what `cpi::signer_for`'s
  result does and doesn't say (audit of 68f5dd0).
- `lib/system.rt` (transfer, create_account, allocate, assign) and
  `lib/token.rt` (transfer_checked, mint_to, burn, close_account,
  approve, set_authority for SPL Token and Token-2022, and the associated
  token account's create-idempotent): typed calls over `lib/cpi.rt`. Each
  refuses a program account that isn't the real program with 3000 and a
  log before calling anything. `cpi::signer_for` signs as a program
  address with the canonical bump, refusing seeds that make another
  address. Tested in the VM against the real programs, both token
  programs, fake programs and a non-canonical bump.

### Tests
- The differential test counts a VM run that used all its compute units
  as out of compute even when the log limit dropped the runtime's
  message (it had reported a difference); the case that showed it is
  now a test.
- The differential generator makes `List`s of integers and of structs,
  and structs held in place (one, arrays, lists), read and changed
  through every method, safely and not; 2 x 100k cases, 0 differ.

### IDL
- The new arguments in both formats: `pubkey`, `{ "bytes": N }`,
  `bytes`, `string`, `option`, `vec`, `defined`, with a `types` section
  for argument structs. `scripts/anchor-idl-check` encodes an
  instruction with each kind with Anchor's coder and checks it against
  the `borsh` crate's bytes, which the program decodes.
- Account fields that hold structs in place or `List`s: `{ "defined":
  S }`, `{ "array": [{ "defined": S }, N] }`, `{ "list": [T, N] }`, and
  a `layouts` section with each held struct's layout. Anchor's format
  has a `bytemuck` type for each held struct, and splits a list `x` into
  `x_len`, padding and `x: [T; N]`; each type's fields add up to its
  size (tested).

### Optimizer
- A product of two u128 values that are each a cast from an unsigned
  integer of at most 64 bits (`(a as u128) * (b as u128)`) is one wide
  multiplication, without the overflow check it can't need.
- The optimizer tracks the size of quotients, remainders and products,
  and drops a u64 addition's or multiplication's overflow check when the
  operands' sizes show it can't fail (`x / 1000 * 3`).
- The AMM swap: 537 compute units down to 504 in the profiled run. The
  differential generator now also makes widened u64 products and
  quotients; 2 x 100k cases, 0 differ.

### Tools
- `rattle-svm profile ... --asm`: every instruction with how many times
  it ran, its units and its source place.
- `--idl-format anchor [--address <program id>]`: the IDL in Anchor's
  format (spec 0.1.0), for Codama and Anchor's client generators:
  one-byte instruction discriminators, account and event discriminators,
  bytemuck account types with `#[repr(C)]` padding made explicit, PDA
  seeds, `has_one` relations and errors. Tested for the spec's shape, and
  with Codama 1.11 and Anchor's TypeScript coder 0.32
  (`scripts/anchor-idl-check`): they convert it, render a client, and
  encode and decode the program's bytes.
- `rattle-svm profile program.rt trace.regs [--cu N] [--top N]`: compute
  units by source line from a VM register trace (litesvm's
  `SBF_TRACE_DIR`), with the costliest lines, each function's units and an
  annotated listing. Syscall costs are worked out from their arguments;
  the profiles of the examples add up to exactly the units the VM
  reported (tested from the trace alone, over 23 AMM calls among others).
- Benchmarks: the compute units of each program without its log
  syscalls, which all four implementations make alike (the AMM swap:
  345 against pinocchio's 543), in the READMEs and `results.json`.
- The compiler records each instruction's source place (`Output::lines`),
  kept through the optimizer; `--emit-asm` shows it.

### Tools
- `rattle-svm fmt [--check] file.rt ..`: a formatter that keeps tokens,
  comments and line breaks, and sets indentation and spacing. Every
  example and the programs in the tests are formatted; formatting is
  idempotent and keeps the compiled bytes (tested, also from badly laid
  out copies).
- `rattle-svm lsp`: a language server over standard input and output:
  diagnostics, hover (signatures, struct layouts with offsets), go to
  definition, document symbols and completion. Written without new
  dependencies; tested by driving the binary over stdio.

## [0.3.0] - 2026-12-19

### Security
- A custom error for `#[has_one(f, E::X)]` or `#[constraint(c, E::X)]`
  must be a variant of an `#[error]` enum. Before, a plain enum's first
  variant (0) made a failed check pass, and a constant of 2^32 or more
  was read as an address. The generated code also falls back to 2017 or
  2018 for an error of 0 or past 2^32 - 1.
- `#[realloc]` gives a shrinking account's rent back after the
  instruction has returned 0, not while loading, so a system program call
  during the instruction (a growing `#[realloc]`, an `#[init]` with the
  same payer, a transfer) no longer fails as unbalanced; and it gives
  back only rent(old size) - rent(new size), not every lamport above the
  rent minimum (deposits held in the account stay there).
- `#[has_one(f)]` needs `f` to be `[u8; 32]` or `Pubkey` (it compares 32
  bytes, which for a shorter field ran into the fields after it), and is
  refused on an `#[init]` account, whose data isn't written yet.
- Two `#[event]`s with one name in different modules, which would share a
  discriminator, are a compile error.
- An event's byte field takes a `&[u8]` of its exact length (checked when
  the program runs); before, any number was taken as an address and as
  many bytes as the field holds were logged from it.
- A custom error is checked as the generated code resolves it: a constant
  whose value is that `#[error]` variant's code, so a module or plain enum
  that shadows the enum's name is refused. A shrink refund is computed
  from the account's length after the instruction, and only made when
  that is still the size `#[realloc]` set.

### Accounts
- Events: `#[event] struct E { .. }` and `emit!(E { field: value, .. })`,
  logged with `sol_log_data` as Anchor does: the event's discriminator
  (SHA-256("event:E"), 8 bytes), then its fields packed. The IDL lists
  `events`. `sol::log_data(slices, count)` is a builtin.
- Audit of `#[init(payer)]` and `#[close]`: an `#[init(payer)]` account
  skipped its `#[address(..)]` check, so a keypair account of the
  signer's choosing could be created in place of the address the IDL
  names; it is checked now, and `#[owner(..)]` beside `#[init(payer)]`
  doesn't compile. A close target that is closed too (`a` to `b`, `b` to
  `p`) left lamports in a closed account: it doesn't compile. `space`
  could read the loading's own locals (`space = sol::load_u64(ix + 9)`):
  it is now a number, a constant or `T::SIZE` arithmetic, worked out when
  compiled, in range (8 + `T::SIZE` to 10,240 for `#[init]`, at least 8 +
  `T::SIZE` for `#[realloc]`), and the IDL gives its value, the default
  too.
- `#[realloc(space = N, payer = p, zero)]`: loading resizes the account,
  the payer topping its rent up through the system program or getting
  the excess back, `zero` zeroing new bytes; error 2019
  `ReallocTooLarge` beyond 10,240 bytes of growth or below the type. The
  IDL gives `realloc`.
- `#[has_one(f)]` and `#[constraint(cond)]`, each with an optional error
  (`#[constraint(!vault.locked, VaultError::Locked)]`), checked once the
  accounts are loaded, before the instruction: errors 2017
  `HasOneMismatch` and 2018 `ConstraintFailed` by default. A failed
  account check is now logged by name too. The IDL gives `hasOne`.
- An `#[accounts]` field's attribute keeps nested brackets: the parser
  stripped every `)` at its end, not one.
- `#[close(to = d)]`: once the instruction returns 0, the account's
  lamports go to `d`, its data is zeroed and emptied and it is assigned
  to the system program, so it can't be used again or revived as a `T`
  within the transaction. `d` must be another `#[writable]` account. The
  IDL gives `close`.
- `#[init(payer = p, space = N)]`: loading creates the account too, in the
  same instruction, through the system program: rent-exempt, owned by this
  program, `N` bytes (by default `8 + T::SIZE`), paid by `p`, signed for
  by a PDA's seeds and canonical bump or by a keypair account's own
  signature, then given its discriminator. An address someone already
  sent lamports to is topped up, allocated and assigned instead. An
  account to create must be empty and the system program's: error 2015
  `AccountInUse`. This closes the gap between creating an account and
  initializing it. The IDL gives `payer` and `space`.

## [0.2.0] - 2026-12-19

### Security
- `#[mint]` accepted any token-program account of at least 82 bytes, so a
  165-byte token account passed, its owner field (chosen by whoever
  created it) read as the supply, decimals and `is_initialized`. A mint
  must now be 82 bytes, or a Token-2022 mint with extensions (longer than
  165 bytes, its account type byte 1), and initialized: else 2011
  `WrongAccountType` or 2012 `NotInitialized`.

- `#[token]` accepted any token-program account of at least 165 bytes: a
  Token-2022 mint with extensions (padded to 165 bytes) passed, its
  fields read as a forged mint, owner and amount; so did uninitialized and
  frozen accounts, and an account under a different token program than
  its mint. A token account must now be 165 bytes, or a Token-2022 one
  with extensions (its account type byte 2), initialized (2012), not
  frozen (2013 `Frozen`, unless `#[token(allow_frozen)]`), and under its
  mint's token program (2004).
- An `Account<T>` with a `#[discriminator]` and a `T` under 8 bytes was
  checked for `T::SIZE` bytes, so the discriminator's read could pass the
  end of the data and fail the transaction with the runtime's
  `AccountDataTooSmall` rather than 2005 `DataTooSmall`. It now needs at
  least 8 bytes.
- `#[seeds(..)]` allowed 16 seeds; with the bump that is 17, past the
  runtime's 16, so every call failed after spending its compute on the
  address search. It now takes at most 15, and more is a compile error.
- An `#[error]` variant could take a generated check's code (say 2004
  `WrongOwner`, or 100), so the IDL listed two errors for it and
  `annotate` could explain a failure wrongly; it could also be 0, which
  is success, or past 2^32 - 1, where codes read as the runtime's own
  errors. 100 to 2999 are now reserved, and an error code must be 1 to
  2^32 - 1.
- **Breaking: account data layout.** `Account<T>` checked only the owner
  and size, so an account of another type the program owns, of the same
  size, could be passed as a `T` (a `Note` as a `Config`). Every
  `Account<T>` now starts with an 8-byte discriminator, the first 8 bytes
  of SHA-256("account:T"), and the `T` follows at byte 8: the check is
  2007 `WrongDiscriminator`, and the data needs `8 + T::SIZE` bytes. The
  new `#[init]` attribute is how an account becomes a `T`: its first 8
  bytes must be 0 (else 2014 `DiscriminatorAlreadySet`, which also stops
  re-initialization) and loading writes the discriminator. The IDL gives
  each account type's `discriminator`. `#[discriminator(N)]` still sets
  the value instead. Existing accounts and clients must move their data 8
  bytes on; programs that create accounts declare them `#[init]`.
- `no_extensions` (`#[mint(no_extensions)]`, `#[token(.., no_extensions)]`)
  refuses Token-2022 accounts with extensions, which the checks don't
  inspect (a permanent delegate, transfer fees and hooks,
  non-transferable mints); the language reference now says so.
- With two `#[accounts]` structs of one name in different modules
  (`a::Ctx`, `b::Ctx`), the dispatcher and the IDL found a struct by its
  short name, so an instruction taking `&b::Ctx` could get `a::Ctx`'s
  table of seed arguments: an `args.x` seed then read as empty and
  `#[seeds("vault", user, args.seed)]` accepted one address for every
  `seed`, and the IDL listed `a::Ctx`'s accounts. Structs are now known
  by their full module path; the dispatcher lists an instruction's
  arguments by name (only in programs whose seeds use arguments) and a
  struct's checks find each one there; a compile-time check makes sure
  every instruction using the struct takes each such argument, with one
  type for each across instructions.
- A Token-2022 multisig (355 bytes) passed `#[mint]` and `#[token]`:
  byte 165, where Token-2022 marks a mint or token account with
  extensions, falls inside its sixth signer key, and the creator chooses
  the keys, so it could pose as a mint with any supply or a token account
  with any amount. Token-2022 pads accounts around that size, so a mint or
  token account of exactly 355 bytes is now refused (2011).
- `#[discriminator(0)]` compiled, so every zeroed account passed as a `T`
  and `#[init]` could set an initialized one up again (an admin field
  overwritten). It is now a compile error, as is an explicit
  discriminator equal to another `Account<T>` type's.
- An `Account<T>`'s discriminator comes from `T`'s name without its module
  (Anchor's "account:T"), so `treasury::State` and `notes::State` shared
  one and either could pose as the other. Where more than one struct has
  `T`'s name, an `Account<T>` now needs its own `#[discriminator(N)]`.
- `#[init]` bound the new account to no one and checked only its first 8
  bytes, so whoever came first could initialize an account created but
  not yet initialized, and an account with data past the discriminator
  passed as new. `#[init]` now needs `#[signer]` (a new keypair account,
  created in the same transaction) or `#[seeds(..)]`, and all of the
  account's data must be zeros. examples/amm_accounts.rt's pool signs its
  `init`.
- Two `#[error]` enums in different files could give one code two
  meanings, and the IDL gave both the same message. A code used twice
  anywhere in the program is now a compile error, so each code (and its
  IDL message) belongs to one variant.
- An `#[accounts]` struct used by two instructions could take an `args.x`
  seed of a different type in each (a `u64` here, a `u32` there), giving
  one account two seed layouts. Such an argument now has one type across
  the instructions that use the struct (a compile error otherwise).
- The check that no two `Account<T>` types share a discriminator compared
  types as written, so `Account<State>` in `mod a` and in `mod b` (two
  different structs) with the same `#[discriminator(5)]` compiled, and
  either could pose as the other. Types are now compared by the struct
  their names resolve to (which also accepts one type written two ways,
  `State` and `a::State`). The IDL's `accounts` likewise lists each
  resolved type with the discriminator its accounts are checked for: it
  had ignored `#[discriminator(N)]`, hashed a qualified name as written,
  and could describe another module's struct of the same name.
- In a program with `#[instruction]`s, `S__try_load()`,
  `__rattle_walk(input)` and `S::at(address)` on an `#[accounts]` struct
  compiled, like `S::load` before: each loads the accounts again or gives
  a struct of them without its checks. They are compile errors now, as
  is an `Account<T>` whose `T` holds a reference (account data that
  points wherever its writer chose) or is itself an `#[accounts]` struct.
- lib/cpi.rt's `account` and `next_account` read a repeated account's
  entry (8 bytes, the index of the account it repeats) as a full header,
  so with accounts `[user, A, A]` after an `#[accounts]` struct's loading
  account 2's owner came from the instruction data after it. `account`
  now gives the header of the account it repeats, and `next_account`
  aborts on one; walking steps over the short entry (`entry_after`).
- `place op= value` evaluated the place twice: once to read it and once
  to write it, so `a[next()] += 10` (a local array, or an array field of
  a struct or account) read one element and wrote another, and an index
  or struct reference with an effect ran twice. Now, as in Rust for
  integers, `value` runs first, then the place's base and index, each
  once. The differential generator now writes indexes and values with
  effects (`a[tick(1, i)] += tick(2, v)`).
- `S::load` in a program with `#[instruction]`s no longer compiles: it
  loaded the accounts again over the struct the instruction had. Loading
  now records each account's data length in its header, as lib/cpi.rt's
  `accounts_ok` does, so `cpi_info` and `next_account` work on loaded
  accounts. The language reference documents that a seeds-only `#[init]`
  is first come, first served, and that a closed account keeps its type
  within the transaction unless its data is zeroed.

### Compiler
- Tuples: a function returns up to 4 words of integers, `bool`s and
  struct references, `-> (u64, bool)`, in registers r0 to r3; `let (a,
  mut b, _) = f();` takes one apart, and `t.0` or `f().1` reads an
  element. The interpreter and the differential generator cover them.
- `&[S; N]` and `&[S]` for a struct `S`, and `[S; N]` fields, are refused
  with an error that shows `S::at(base + i * S::SIZE)` instead of a parse
  error.
- Local fixed arrays: `let a = [0u64; 4];`, `let b = [x, y, z];`, `let c:
  [i64; 3] = ..`, of integers or `bool`s, read and written by
  bounds-checked index (`a[i] += 1`), with `a.len()` for `for i in
  0..a.len()`. They live in the stack frame. The interpreter and the
  differential generator cover them.
- Signed integers `i8`, `i16`, `i32`, `i64`, `i128` (and `isize`), with
  Rust's debug semantics: `+ - *` abort on overflow, `/` truncates toward
  zero, `MIN / -1` and `MIN % -1` abort, `>>` is arithmetic, negative or
  too-large shift amounts abort, comparisons are signed. Negation (`-x`),
  `abs`, `unsigned_abs`, signed `min`/`max`, casts that sign-extend or keep
  the bits as Rust's do, negative literals and constants, signed struct
  fields and arrays, `for` over signed ranges, negative `match` patterns
  and ranges (bounds may be constants: `i64::MIN..=-1`), and signed
  instruction arguments (`"i64"` in the IDL). The interpreter and the
  differential generator cover all of it.
- `#[seeds(..)]` can use instruction arguments, as `args.name`: an escrow
  declares `#[seeds("escrow", maker, args.seed)]` and its address is
  checked, not computed by hand. The IDL lists them as `{ "arg": .. }`.
- IDL errors carry messages: an `#[error]` variant's `///` doc comment is
  its `msg`, and the generated check codes have theirs.
- Declared PDAs and token accounts in `#[accounts]` structs:
  `#[seeds("vault", user)]` checks an account is the program's address
  for its seeds (the canonical bump lands in the struct as `name_bump`),
  `#[token(mint = m, authority = u)]` checks an SPL token account (Token or
  Token-2022) and its mint and owner, and `#[mint]` checks a mint. New
  codes 2008 `WrongSeeds`, 2009 `WrongMint` and 2010 `WrongAuthority`; the
  IDL describes the seeds and constraints.
- `Pubkey`: a 32-byte struct field, or an `#[instruction]` argument read as
  a `&[u8]` over the instruction data, that the IDL types as `"pubkey"` so
  generated clients encode and decode addresses.
- `sol::sha256(data, out)`: the SHA-256 digest of a `&[u8]` or `&str`, through
  `sol_sha256`; the interpreter has its own implementation, and the VM
  tests and differential tests check that they agree.
- A function can end in a `loop` that only `return` leaves, or in
  `abort()`, or an `if`/`else` whose branches both end so: such an end
  needs no value after it, as Rust's `!`.
- `sol::rent_minimum(len)`, the rent-exempt minimum balance read from the
  rent sysvar, matching the runtime's `minimum_balance` at every length;
  with `rent_lamports_per_byte_year()` and `rent_exemption_threshold_bits()`.
  Programs no longer need to hard-code rent (the VM tests' cluster charges
  2,575 lamports per byte-year with a threshold of 1.0, not 3,480 and 2.0).
  Commit 3805811.
- `rattle-svm annotate program.rt [log]`: a program's log explained in
  source terms (panics with their line and function, error codes with
  their names, faults with their memory region). Panics in a module's file
  now name the file, relative to the root.
- Errors: one run reports up to ten, one per function or item, with a
  count; a missing `;` is shown at the end of the line it belongs on; and
  Rust that Rattle doesn't have yet (`impl`, traits, generics, closures,
  tuples, array and struct values, `if let`, `?`, labels, `type`,
  `static`, `unsafe`, `Result`) gets an error that says so and what to
  write instead.
- Array fields of any integer type, `bool` or enum: `[u64; 8]` and the
  like, read and written by element (`r.prices[i] += v`), bounds-checked,
  with `len()`; `[u8; N]` fields can now be written by element too. The IDL
  writes them as `{ "array": ["u64", 8] }`. The differential tests generate
  arrays of every element type.
- `for i in a..b` and `for i in a..=b`, over integers of any type; an
  inclusive range can end at the type's largest value. A bare-number bound
  takes the other bound's type. The differential tests generate them.
- `enum` and `match`. An enum's variants are `u64` constants, its name a
  type. `match` takes numbers, `true`/`false`, constants and variants,
  ranges, `|`, `_`, bindings and `if` guards, and must cover every value
  (an error names the variants missing). `#[error] enum` declares a
  program's errors, from 6000; the generated entry point logs the name of
  one an instruction returns, and the IDL lists them. `amm_accounts.rt`
  uses one. The differential tests generate enums and every kind of
  pattern.
- `rattle-svm build --idl out.json` writes the program's interface
  (docs/IDL.md): instructions, accounts and their checks, arguments, data
  layouts and error codes. Also `rattle_svm::idl_files` and, in the
  WebAssembly build, `compiler.idl(source)`.
- `#[accounts]` structs and `#[instruction(N)]` functions: declare an
  instruction's accounts (signer, writable, owner, address, data type,
  discriminator) and the compiler writes the input parsing, the checks and
  the dispatch, each failed check with its own error code and a log line
  naming the account. `examples/amm_accounts.rt` is the AMM written this
  way.
- A struct field can hold a reference to another struct (`left: &mut Leaf`),
  read and written like any field; reading it gives a typed reference.
- The compiler never crashes on broken input. Seeded mutation testing
  (27,000 broken programs) runs in the tests; nesting deeper than 256 levels
  is an error instead of a stack overflow; the WebAssembly build has a 16 MB
  stack, and its loader recovers if the compiler ever traps.
- A misspelt keyword gets a suggestion (`retrn`: did you mean `return`?).
- The optimizer works across branches and calls. It knows which registers a
  return or a call reads; that the entry point's input is at its fixed
  address; and constant arguments that every call agrees on. It tracks
  value ranges: an address that a load or store just used is below 2^36,
  so adding a small offset to it can't overflow, and that check goes.
  Jumps whose outcome is known go straight on. Branches are inverted rather
  than jumped over, `add` folds into the next load's offset, and functions
  no call reaches are removed. Every check the optimizer can't prove away
  stays.
- Small functions (12 expressions or fewer) and functions called once are
  inlined when optimizing.
- Same source, against 0.1.0: counter increment 322 to 254 compute units
  (3,192 to 2,256 bytes), below minimal Rust's 256; AMM swap 697 to 545
  (10,200 to 7,992 bytes); bonding curve 26,632 to 24,512 bytes.

### Testing
- Differential testing reads the entry point's input, and pointers stored
  to memory and read back. 100,000 cases from each of two seeds agree with
  the reference interpreter after every optimizer change.

### Playground
- Verify also tries a copy of the 0.1.0 compiler, which built the devnet
  examples, and says which version matched.

## [0.1.0] - 2026-12-19

The first release: a compiler from Rattle to Solana sBPF v3 programs, as a
command-line tool (`rattle-svm build`) and as WebAssembly for the browser.

### Compiler
- Lexer, recursive-descent parser and code generator for a subset of
  Rattle; contracts, `ghost` code and `prove!` blocks are accepted and set
  aside.
- sBPF v3 ELF output, with a symbol table; `--emit-asm` listings.
- `u8`, `u16`, `u32`, `u64`, `bool`, `&str` and `&[u8]`; functions,
  constants, `if`, `while`, `loop`, `break`, `continue`, `return`.
- Checked arithmetic: overflow, division by zero, oversized shifts and
  out-of-bounds indexing abort with the source position.
- Builtins in `sol::`: logging, memory loads and stores, the clock's slot,
  heap scratch memory, `memcpy`/`memcmp`, cross-program invocation and
  program addresses.
- Builds to WebAssembly with no dependencies (about 230 KB).
- `u128`, with every operator, cast and method, checked like the other
  integers; `load_u128` and `store_u128`. Multiplication and division call
  small helpers added only to programs that use them (32-bit partial
  products; Knuth's algorithm D on 32-bit digits).
- `T::MAX` and `T::MIN` for the integer types.
- Constants may use constants defined later in the file; a constant that
  depends on itself is an error that names the cycle.
- Functions take up to 32 words of arguments: past five, the fifth register
  points at the rest in the caller's frame.
- Functions may return a `u128`.
- An optimizer, on by default (`--no-opt` turns it off): the most-used
  stack slots in registers r6..r9, copy and constant propagation, constant
  folding, store-to-load forwarding, dead code and dead stores, unreachable
  code, jump chains, and peepholes for comparisons and copies. AMM swap
  987 to 697 compute units, counter increment 480 to 327, hello 110 to 105;
  every program smaller.
- Structs: `#[repr(C)]` (or `#[repr(C, packed)]`) `struct`s of integers,
  `bool` and `[u8; N]` fields; `S::at(address)` gives a `&mut S` over
  memory such as an account's data, `S::SIZE` its size; fields read and
  written by name. `&mut S` passes where `&S` is expected, and writing
  through a `&S` is an error.
- Modules: `mod name;` (from `name.rt` or `name/mod.rt` beside the
  declaring file), `#[path = "file.rt"] mod name;`, and inline
  `mod name { .. }`; `use` with globs, lists, `crate`, `self` and `super`;
  `pub` controls what other modules see. Errors in a module's file name
  that file. `rattle_svm::compile_files` and `compile_file` take a program
  of several files.
- The WebAssembly build has `compile_files`, and `playground/rattle_svm.js`
  `compileFiles(root, files)`, for programs of several files; `compile`
  works as before.

- Errors show the source line with a caret under the column, and suggest
  fixes: the closest name for a misspelling (by edit distance), the `use`
  a builtin needs, `let mut`, `==` for `=` in a condition, and other common
  mistakes. The command line and the WebAssembly build give the same text,
  and the playground shows it in full.

### Examples
- `lib/cpi.rt` is a module that `cpi.rt` and `token.rt` import, instead of
  each carrying a copy of it.
- `counter.rt` reads Solana's account header and the counter through
  structs (3,192 bytes and 322 compute units, from 3,472 and 327);
  `counter_raw.rt` keeps the raw-offset version, and both pass the same
  tests.
- `amm.rt` and `bonding_curve.rt` do their `mul_div` with `u128` instead of
  a 64-step division loop: an AMM swap costs 987 compute units, down from
  7,056, with the same results.

### Fixed
- `lib/cpi.rt`: after a cross-program call resized an account (creating
  one, say), `account()` found the accounts after it at the wrong address.
  `accounts_ok` now records each account's length as the program starts, as
  Solana's Rust entrypoint does, and the walk uses those.
- An `else` branch takes its type from the `then` branch, as in Rust, not
  from the context: `1 << (if c { 5u8 } else { 0 })` was refused.
- A cast in a constant keeps the low bits: `(0x1ff as u8) as u64` was 511,
  not 255, and `0x3363c89f as u16` was refused.

### Testing
- [`docs/LANGUAGE.md`](docs/LANGUAGE.md), the language reference; every
  example in it is compiled by the tests, and every counterexample must fail
  with the error it names.
- A reference interpreter for the syntax tree, with Rattle's checked
  arithmetic and panic messages, and a heap and input memory model.
- Differential testing: a seeded generator of well-typed programs over every
  integer width, run in the interpreter and, compiled, in Solana's VM; the
  logs and outcomes must match. 500 cases in CI, any number with
  `RATTLE_DIFF_CASES`.

### Programs, in Solana's VM and on devnet
- hello, unlock, counter, a constant-product AMM, a bonding curve, SPL
  token minting through cross-program calls.

### Tools
- A deploy tool for sBPF v3 programs, which older Solana CLIs can't read.
- A browser playground: compile, deploy with a wallet, and verify a
  deployed program against its source.
- Benchmarks against Anchor and Rust.
