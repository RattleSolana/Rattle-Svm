# The language rattlec compiles

rattlec compiles a subset of [Rattle](https://github.com/anthropics/rattle)'s
Rust dialect to Solana sBPF v3. This page says exactly what that subset is.
Anything not described here is not supported yet.

Every example in a `rust` block on this page is compiled by the test suite
(`compiler/tests/language_doc.rs`), and every `rust,compile_fail` block must
fail with the error its first line names. So the examples can't drift from
the compiler.

- [A program](#a-program)
- [Lexical structure](#lexical-structure)
- [Items](#items)
- [Types](#types)
- [Expressions](#expressions)
- [Statements and blocks](#statements-and-blocks)
- [Checked arithmetic](#checked-arithmetic)
- [Builtins](#builtins)
- [Accounts and instructions](#accounts-and-instructions)
- [Cross-program calls](#cross-program-calls)
- [Unchecked specifications](#unchecked-specifications)
- [Tools](#tools)
- [Limits](#limits)
- [What isn't supported yet](#what-isnt-supported-yet)

## A program

A program is one `.rt` file. It needs an entry point: a function marked
`#[entrypoint]`, or else a function named `entrypoint`. The entry point takes
the address of Solana's input region, or nothing, and returns a `u64`: `0` for
success, anything else for a custom program error with that code.

```rust
#![dialect(Rust)]
use sol::log;

#[entrypoint]
fn main(input: u64) -> u64 {
    log("hello from Rattle");
    0
}
```

```rust,compile_fail
// error: the entry point must be
#[entrypoint]
fn main(input: u64) -> u8 {
    0
}
```

## Lexical structure

**Comments**: `// line` and `/* block */`; block comments nest.

**Names**: ASCII letters, digits and `_`, not starting with a digit.
Names starting with `__` are the compiler's own (the code it writes for
`for`, `if let`, `match` and `List` methods uses them), so a program
can't declare or use one.

```rust,compile_fail
// error: names starting with `__` are the compiler's own
fn entrypoint() -> u64 {
    let __total: u64 = 1;
    __total
}
```

**Integer literals**: decimal, `0x` hex, `0o` octal or `0b` binary, with `_`
separators, and an optional type suffix: `255u8`, `0xffff_u16`, `1_000u64`.
A literal without a suffix takes its type from its context, and is a `u64`
when the context doesn't say.

**Character literals**: `'a'`, `'\n'`, `'\0'`, `'\\'`, `'\''`, each the
character's code as an integer.

**String literals**: `"text"` and byte strings `b"text"`, with the escapes
`\n`, `\t`, `\0`, `\\`, `\"`, `\'` and `\xNN` (one byte). Strings are UTF-8 as
written; `\xNN` can make any byte.

```rust
use sol::{log, log_u64};

fn entrypoint() -> u64 {
    let a = 0xff_u8;
    let b = 0b1010u64;
    let c = 1_000_000u64;
    let d = 'A' as u64;
    log("tabs\tand\nnew lines");
    log(b"raw \xff bytes");
    log_u64(a as u64, b, c, d, 0);
    0
}
```

## Items

A file holds functions, constants, structs, modules and `use`
declarations. `pub` makes an item usable from other modules (see
[Modules](#modules)).

**Functions** take up to 32 words of arguments (see [Types](#types) for
how many words each type takes) and return a value of one word or a `u128`.
The first five words travel in registers r1 to r5; when there are more, the
first four do and r5 holds the address of the rest, which the caller keeps
in its own stack frame. Functions may be declared in any order and may call
themselves.

```rust
fn square(x: u64) -> u64 {
    x * x
}

fn sum_of_squares(a: u64, b: u64) -> u64 {
    square(a) + square(b)
}

fn entrypoint() -> u64 {
    if sum_of_squares(3, 4) == 25 { 0 } else { 1 }
}
```

**Constants** are integer expressions evaluated at compile time, from
literals, other constants, `u64::MAX`-style limits, casts and
`+ - * / % & | ^ << >>`. They must fit their type. A constant may use
constants defined later in the file, but none may depend on itself.

```rust
const FEE: u64 = LAMPORTS_PER_SOL / 100 * 3;
const LAMPORTS_PER_SOL: u64 = 1_000_000_000;
const MASK: u8 = 0xf0 | 0x0f;
const ALL: u128 = u128::MAX;

fn entrypoint() -> u64 {
    if FEE == 30_000_000 && MASK == 255 && ALL >> 127 == 1 { 0 } else { 1 }
}
```

```rust,compile_fail
// error: depends on itself: A -> B -> A
const A: u64 = B + 1;
const B: u64 = A * 2;

fn entrypoint() -> u64 {
    0
}
```

```rust,compile_fail
// error: doesn't fit
const TOO_BIG: u8 = 256;

fn entrypoint() -> u64 {
    0
}
```

**`use`** brings builtins from the `sol` module into scope, singly, as a
group, or all of them: `use sol::log;`, `use sol::{log, log_u64};`,
`use sol::*;`. Without `use`, call them by path: `sol::log("hi")`. A function
of the program with the same name as a builtin takes precedence. `use` also
imports from the program's own modules.

## Generic functions

A function can take type parameters and `const` parameters:
`fn f<T, const N: usize>(..)`. There are no traits, so a parameter has no
bounds (`T: Ord` is refused): what the body does with `T` is checked for
each type it is used with. Each set of generic arguments the program uses
makes an instance, a function of its own named for them (`largest<u64>`),
compiled like any other; an operation `T` lacks is an error in that
instance, which the error names with the call that made it.

The arguments are told from the call's, where a parameter's type is `T`,
`&T`, `&mut T`, `&[T]`, or an `Option` or tuple of them; a block counts
by its tail (`{ let g: i32 = -1; g }` is an `i32`), and a number with no
suffix counts as a `u64`. Otherwise write them, `f::<u8>(..)`; a const
argument is a number, a `const`, or arithmetic on them in braces,
`n::<{ K + 1 }>()`.

In the body, `T` is a type (`let x: T`, `x as T`, `(T, u64)`), and
`T::SIZE` its size in bytes (1 for a `bool`), `T::MAX` and `T::MIN` an
integer's limits, `T::at(address)` and `T::zeroed()` a struct's. A const
parameter `N` is a `u64`, and a parameter `&[T; N]` is a slice whose
length is checked to be `N` when the function starts
(`` `xs` is a `&[T; N]` but has another length ``). `T` can be an integer,
a `bool`, a struct (a value as `T`, a reference as `&T`), a tuple or an
`Option`. An `#[instruction]` function or the entry point can't be
generic. One function has at most 64 instances, and instances that make
instances go at most 8 deep.

```rust
use sol::*;

#[repr(C)]
struct Point { x: u64, y: u64 }

fn largest<T>(xs: &[T]) -> T {
    let mut best = xs[0];
    let mut i = 1;
    while i < xs.len() {
        if xs[i] > best {
            best = xs[i];
        }
        i += 1;
    }
    best
}

fn total<const N: usize>(xs: &[u64; N]) -> u64 {
    let mut sum = 0;
    let mut i = 0;
    while i < N {
        sum += xs[i];
        i += 1;
    }
    sum
}

fn pick<T>(first: bool, a: T, b: T) -> T {
    if first { a } else { b }
}

fn entrypoint() -> u64 {
    store_u64(0x3_0000_0000, 3);
    store_u64(0x3_0000_0008, 9);
    let xs = u64::slice_at(0x3_0000_0000, 2);
    let p: Point = pick(false, Point { x: 1, y: 2 }, Point { x: 3, y: 4 });
    let ok = largest(xs) == 9 && total::<2>(xs) == 12 && p.y == 4
        && pick::<u8>(true, 7, 8) == 7 && Point::SIZE == 16;
    if ok { 0 } else { 1 }
}
```

```rust,compile_fail
// error: can't compare `Point` with `Point`
#[repr(C)]
struct Point { x: u64, y: u64 }

fn larger<T>(a: T, b: T) -> T {
    if a > b { a } else { b }
}

fn entrypoint() -> u64 {
    let p: Point = larger(Point { x: 1, y: 2 }, Point { x: 3, y: 4 });
    p.x
}
```

```rust,compile_fail
// error: can't tell what `T` is in this call of `size`
fn size<T>() -> u64 {
    T::SIZE
}

fn entrypoint() -> u64 {
    size()
}
```

## Modules

A program can span files. `mod name;` loads `name.rt` (or `name/mod.rt`)
from the directory of the file that declares it, and
`#[path = "file.rt"] mod name;` loads that file, relative to the same
directory. `mod name { .. }` declares a module inline.

```rust
mod math {
    pub const SCALE: u64 = 1_000;

    pub fn scaled(x: u64) -> u64 {
        x * SCALE + offset()
    }

    // Private: usable in `math` and modules inside it, not outside.
    fn offset() -> u64 {
        7
    }
}

use math::scaled;

fn entrypoint() -> u64 {
    if scaled(2) == 2_007 && math::SCALE == 1_000 { 0 } else { 1 }
}
```

Names resolve as in Rust:

- A module sees its own items and what it imports with `use`, nothing
  else: a module that calls `log` needs its own `use sol::log;` (or
  `use super::*;` when the parent imports it).
- Paths start with `crate` (the root file), `self`, `super`, or a name in
  scope: `crate::math::scaled`, `super::SCALE`, `math::SCALE`.
- `use a::b;`, `use a::{b, c};` and `use a::*;` import items; a glob
  brings in everything the importing module could name through `a::`.
- An item is visible outside its module only if it is `pub`; a module's
  own items and its ancestors' are always visible to it.
- Every item has one name per program, so two modules may each have a
  `HEAP`; a function's symbol in the ELF is its full path (`cpi::account`).
- The `#[entrypoint]` belongs in the root file.

[`lib/cpi.rt`](../lib/cpi.rt) is a library loaded this way: the examples
that call other programs start with

```text
#[path = "../lib/cpi.rt"]
mod cpi;
use cpi::*;
```

The command line reads module files from disk. The playground's compiler
takes them as a map of file names to sources (`compileFiles` in
[`playground/rattlec.js`](../playground/rattlec.js)).

```rust,compile_fail
// error: `offset` is private to module `math`
mod math {
    fn offset() -> u64 {
        7
    }
}

fn entrypoint() -> u64 {
    math::offset()
}
```

```rust,compile_fail
// error: can't find module `util`
mod util;

fn entrypoint() -> u64 {
    0
}
```

## Errors

An error names its place and shows it, with a suggestion when there is a
likely one, on the command line and in the playground alike:

```text
examples/vault.rt:12:5: unknown name `ammount`
   |
12 |     ammount + fee
   |     ^^^^^^^ did you mean `amount`?
```

Suggestions cover misspelt names (the closest variable, constant,
function, builtin, field, method or module item), builtins used without
`use sol::..`, assigning to a variable that isn't `mut`, `=` in a
condition, a `;` after a function's last expression, `++`, unsupported
types, `println!`-style macros, mixed integer types, and
`fn main` without an entry point. A missing `;` is shown where it goes, at
the end of its line.

One run reports up to ten errors, one per function or item: an error stops
the checking of its own function (going on inside it could report errors
that aren't real), and the parser skips to the next item at the same
indentation. The last line counts them:

```text
examples/vault.rt:12:5: unknown name `ammount`
   ..
examples/vault.rt:20:21: `fee` returns `u32` but its body gives `u64`
   ..

2 errors
```

### Reading a failed program's log

`rattlec annotate program.rt [log]` reads a program's log (from the
file, or standard input) and explains it in terms of the source. After a
`panicked at` line it shows the source line, a caret and the function;
after `custom program error: 0x..` the error's name (an `#[error]`
variant, or an account check's, as in [IDL.md](IDL.md)); after an access
violation, which memory region the address is in; and what running out of
compute or calls nested too deep mean.

```text
Program log: panicked at lib.rt:2:5: attempt to divide by zero
   = at lib.rt:2:5, in `lib::halve`
   = |     10 / x
   = |     ^
Program 7xKX.. failed: custom program error: 0x7d3
   = error 2003: NotWritable
```

Panic locations use paths relative to the root source directory.
If `src/main.rt` loads `../shared/math.rt`, the log names
`../shared/math.rt` wherever the checkout lives. Build diagnostics
still use the path the compiler read.

## Types

| Type | Words | Values |
|---|---|---|
| `u8`, `u16`, `u32`, `u64` | 1 | unsigned integers of that width |
| `u128` | 2 | unsigned 128-bit integers: the low word, then the high one |
| `i8`, `i16`, `i32`, `i64` | 1 | signed (two's complement) integers of that width |
| `i128` | 2 | signed 128-bit integers, in two words like a `u128` |
| `usize`, `isize` | 1 | other names for `u64` and `i64` |
| `bool` | 1 | `true`, `false` |
| `&str` | 2 | a UTF-8 string: an address and a length |
| `&[u8]` | 2 | a byte slice: an address and a length |
| `&S`, `&mut S` | 1 | a reference to a [struct](#structs) `S` in memory: its address |
| `()` | 0 | no value |
| `(A, B, ..)` | up to 4 | a [tuple](#tuples) of integers, `bool`s and struct references |
| `Option<T>` | 1 + `T`'s | [`Some(value)` or `None`](#options) |
| `&[T]` | 2 | a [slice](#slices) of integers, `bool`s, `Pubkey`s or structs: an address and a length |

There are no
references other than `&str`, slices and references to structs yet. `T::MAX` and `T::MIN` give an integer type's
limits.

### Signed integers

`i8` to `i128` behave as in Rust with overflow checks on: `+`, `-`, `*`
abort when the result doesn't fit; `/` rounds toward zero and `%` takes the
sign of the left side; `i64::MIN / -1` and `i64::MIN % -1` abort; `-x` and
`x.abs()` abort for `MIN`. `>>` on a signed integer is arithmetic (it copies
the sign bit), and a shift amount that is negative or at least the width
aborts. Comparisons, `min` and `max` are signed. `x.unsigned_abs()` gives the
magnitude in the unsigned type of the same width, so it never aborts.

`as` converts as Rust does: from a narrower signed type it sign-extends,
from a wider one it keeps the low bits, and between a signed and an
unsigned type of one width it keeps the bits (`-1i8 as u8` is 255, `255u8 as
i8` is -1). A negative literal is `-` before a literal: `-128i8` is allowed
though `128i8` isn't. Fields, arrays in structs, instruction arguments (as
little-endian two's complement in the instruction data) and `match`
patterns, including ranges such as `-10..=-1`, can be signed.

```rust
use sol::log_u64;

fn entrypoint() -> u64 {
    let price: i64 = -250;
    let half = price / 2;              // -125
    let rest = -7i32 % 3;              // -1
    let bits = -1i8 as u8;             // 255
    let wide = (-3i32) as i128 * 1_000_000_000_000_000_000_000_000;
    let mag = i64::MIN.unsigned_abs(); // 9223372036854775808, a u64
    let side = match price {
        i64::MIN..=-1 => 1,
        0 => 0,
        _ => 2,
    };
    for k in -2..=2i8 {
        log_u64(k as u64, 0, 0, 0, 0);
    }
    log_u64(half as u64, rest as u64, bits as u64, (wide >> 64) as u64, mag + side);
    0
}
```

Values of `i8` to `i32` sit in a register sign-extended to 64 bits, so
signed comparisons and `>>` use sBPF's signed jumps and arithmetic shift
directly. sBPF v3 has no signed division, so `/` and `%` divide the
magnitudes and fix the sign.

A `u128` supports every integer operator, comparison, cast and method, with
the same checks. sBPF has 64-bit registers only, so rattlec adds, subtracts,
compares and shifts the two words inline, and multiplies and divides with
small helper functions it adds to a program that needs them: multiplication
from 32-bit partial products, and division by Knuth's algorithm D on 32-bit
digits (as `divlu` in Hacker's Delight), so a division takes tens of
instructions, not one step per bit. The usual use is a product of two `u64`
that must not overflow:

```rust
/// ⌊a · b / c⌋ for a result that fits a u64.
fn mul_div(a: u64, b: u64, c: u64) -> u64 {
    ((a as u128) * (b as u128) / (c as u128)) as u64
}

fn entrypoint() -> u64 {
    let big = 1u128 << 100;
    let out = mul_div(u64::MAX, 3_000_000, 4_000_000);
    if out == 13_835_058_055_282_163_711 && big > u64::MAX as u128 { 0 } else { 1 }
}
```

`&str` and `&[u8]` values come from string literals. A literal is a `&[u8]`
where one is expected, and a `&str` otherwise.

```rust
use sol::log;

fn first_byte(bytes: &[u8]) -> u8 {
    bytes[0]
}

fn entrypoint() -> u64 {
    let greeting: &str = "hi";
    log(greeting);
    if first_byte(b"Rattle") == 'R' as u8 && greeting.len() == 2 { 0 } else { 1 }
}
```

### Local arrays

A `let` can hold a fixed array of integers or `bool`s, all of one type:
`[a, b, c]`, or `[value; n]` for `n` copies (`n` a constant expression,
1 to 512). The type can be written, `let a: [u64; 4] = [0; 4];`, and must
then agree with the value's length. `a[i]` reads an element and, for a
`let mut` array, `a[i] = v` and `a[i] op= v` write one; an index past the
end aborts with `index out of bounds`, as in Rust. `a.len()` is the
length, so `for i in 0..a.len()` visits every element.

```rust
use sol::log_u64;

fn entrypoint() -> u64 {
    let prices = [100u64, 250, 75, 300];
    let mut best = [0u64; 2];
    for i in 0..prices.len() {
        if prices[i] > best[1] {
            best[0] = i;
            best[1] = prices[i];
        }
    }
    let mut deltas: [i64; 3] = [0; 3];
    deltas[2] -= 40;
    log_u64(best[0], best[1], deltas[2] as u64, prices.len(), 0);
    0
}
```

An array lives in its function's stack frame, a word for each element
(two for a 128-bit integer), so the frame's 4 KiB bounds it. An array is
not a value: it can't be assigned whole, passed, returned or copied, and
its name alone is an error; use its elements. Arrays in accounts and
other memory are [struct](#structs) fields.

```rust,compile_fail
// error: is an array
fn entrypoint() -> u64 {
    let a = [1u64, 2, 3];
    let b = a;
    0
}
```

A parameter `&[S; N]` or `&[S]` of structs is a slice of them (see
[Slices](#slices)), which an array field `[S; N]` passes as it is; a
`&[S; N]` one is checked to have N elements as the function starts
(`` `xs` is a `&[S; N]` but has another length `` otherwise); of
integers, `&[u64; N]` isn't anything, and the error says what to write.

### Tuples

A function can return a tuple of integers, `bool`s and struct references,
up to 4 words in all (a 128-bit integer takes 2); it comes back in
registers r0 to r3, so nothing goes through memory. `let (a, mut b, _) =
f();` takes it apart, `_` skipping an element; `let t = f();` keeps it
whole, and `t.0`, `t.1` read its elements, as does `f().1`. A tuple is
written `(a, b)`, as a function's result or a `let`'s value.

```rust
use sol::log_u64;

fn div_rem(a: u64, b: u64) -> (u64, u64) {
    if b == 0 {
        return (0, 0);
    }
    (a / b, a % b)
}

fn checked(x: u64) -> (u128, bool) {
    ((x as u128) * 1_000_000_007, x > 10)
}

fn entrypoint() -> u64 {
    let (q, r) = div_rem(17, 5);
    let (mut big, ok) = checked(12);
    big += 1;
    let t = div_rem(100, 7);
    log_u64(q, r, big as u64, ok as u64, t.0 + t.1);
    0
}
```

A tuple is a value: it can be a parameter (`fn f(t: (u64, bool))`,
`mut t` to change its own copy), passed and returned, copied, and a `let
mut` tuple's elements assigned, `t.0 += 1`, or the whole of it, `t = (a,
b)`. It travels in registers and the parameter's words count toward a
call's limit as its elements would. It can't be a struct field or an
array element, which are memory with a layout, and a tuple has none: use
a struct.

```rust
use sol::log_u64;

fn step(mut at: (u64, u64), by: (u64, bool)) -> (u64, u64) {
    at.0 += by.0;
    if by.1 {
        at = (at.1, at.0);
    }
    at
}

fn entrypoint() -> u64 {
    let mut p = (1u64, 2u64);
    p = step(p, (10, true));
    p.1 *= 2;
    log_u64(p.0, p.1, 0, 0, 0);
    0
}
```

```rust,compile_fail
// error: a struct field can't be a tuple
#[repr(C)]
struct Span { ends: (u64, u64) }

fn entrypoint() -> u64 {
    0
}
```

### Options

`Option<T>` holds a `T` or nothing, for `T` an integer, `bool`, `&str`,
`&[u8]` (or `Pubkey`), a slice or a struct reference. `Some(v)` and
`None` make one (`None` where the type is known: a `let` with its type,
an argument, a return value); `is_some()`, `is_none()`, `unwrap()`,
`expect("message")` and `unwrap_or(default)` read one, and `if let` and
`while let` take one apart. `unwrap()` of a `None` panics with Rust's
message, `called `Option::unwrap()` on a `None` value`; `expect` with its
own. An `Option` is a word saying which, then `T`'s words, so it can be a
parameter, a local, or a function's result.

```rust
use sol::log_u64;

fn half(x: u64) -> Option<u64> {
    if x % 2 == 0 { Some(x / 2) } else { None }
}

fn entrypoint() -> u64 {
    let mut found = 0u64;
    if let Some(h) = half(10) {
        found = h;
    }
    let none: Option<u64> = None;
    let mut n = 0u64;
    while let Some(h) = half(n + 4) {
        n += 2;
        if h > 6 { break; }
    }
    log_u64(found, half(7).unwrap_or(99), none.is_none() as u64, n, 0);
    0
}
```

`if let` and `while let` match `Some(x)` (or `Some(mut x)`, `Some(_)`)
and `None`; `match` on an `Option` isn't supported yet.

```rust,compile_fail
// error: `None` of what?
fn entrypoint() -> u64 {
    let x = None;
    0
}
```

### Slices

`&[T]` is a run of `T`s in memory, one after another with no padding: an
address and a length. `&[u8]` is the byte slice; `T` can also be another
integer type, `bool`, `Pubkey` (32 bytes each, read as a `&[u8]`) or a
struct (each element read as a `&S`, `S::SIZE` bytes apart). An
`#[instruction]`'s `Vec<T>` argument is one; `T::slice_at(address, len)`
makes one over memory you have checked, and stops the program with
`slice too long` if `len` elements past `address` would run past the end
of the address space. `s[i]` reads element `i` after checking it is
below `s.len()` (`index out of bounds` otherwise), `s.is_empty()` says
whether there are none, and `s.as_ptr()` is the address. A slice's
elements can't be assigned; a struct element of a `&mut [S]` (from an
array field `[S; N]` or a `List<S, N>` reached through a `&mut`, or a
parameter declared `&mut [S]` or `&mut [S; N]`) is a `&mut S`, so its
fields can.

```rust
use sol::*;

#[repr(C, packed)]
struct Leg { price: u64, side: bool }

fn entrypoint() -> u64 {
    store_u64(0x3_0000_0000, 7);
    store_u64(0x3_0000_0008, 9);
    let xs = u64::slice_at(0x3_0000_0000, 2);
    let legs = Leg::slice_at(0x3_0000_0000, 1);
    log_u64(xs[0] + xs[1], xs.len(), legs[0].price, 0, 0);
    0
}
```

```rust,compile_fail
// error: can only assign to an element of a struct's array field
fn entrypoint() -> u64 {
    let xs = u64::slice_at(0x3_0000_0000, 2);
    xs[0] = 1;
    0
}
```

## Structs

A `struct` describes bytes in memory, such as an account's data, so a
program reads and writes them by field name instead of by offset:

```rust
use sol::log_u64;

#[repr(C)]
struct Vault {
    owner: [u8; 32],
    balance: u64,
    bump: u8,
    open: bool,
}

const HEAP: u64 = 0x3_0000_0000;

fn deposit(vault: &mut Vault, amount: u64) {
    vault.balance += amount;
}

fn entrypoint() -> u64 {
    let vault = Vault::at(HEAP);
    vault.open = true;
    deposit(vault, 5);
    log_u64(vault.balance, vault.owner.len(), Vault::SIZE, 0, 0);
    if vault.open && vault.owner[0] == 0 { 0 } else { 1 }
}
```

- Fields are integers, `bool`, arrays of either (`[u64; 8]`), `Pubkey`
  and arrays of them, another struct held in place (`S`, `[S; N]`; see
  [Structs inside structs](#structs-inside-structs)), a `List<T, N>`
  (see [Lists](#lists)), or a reference to another
  struct, `&S` or `&mut S` (8 bytes: its address). Reading a reference
  field gives a reference you can read fields through, so
  `pair.left.balance` works; writing through a `&S` field is an error, as
  through any `&S`.

```rust
use sol::log_u64;

#[repr(C)]
struct Leaf { value: u64 }

#[repr(C)]
struct Pair { left: &mut Leaf, right: &Leaf }

fn entrypoint() -> u64 {
    let pair = Pair::at(0x3_0000_0000);
    pair.left = Leaf::at(0x3_0000_0100);
    pair.right = Leaf::at(0x3_0000_0200);
    pair.left.value = 7;
    log_u64(pair.left.value, pair.right.value, Pair::SIZE, 0, 0);
    0
}
```

- `S::at(address)` is a `&mut S` over the bytes at `address`, and
  `S::SIZE` is the struct's size in bytes. rattlec provides both for every
  struct; in Rust they'd be a small `impl` with an `unsafe` cast. Nothing
  checks that the bytes are there: check an account's `data_len` against
  `S::SIZE` first. The VM refuses a load or store outside memory the
  program may reach.
- `r.field` reads a field and `r.field = value` (or `+=` and the like)
  writes one, through a `&mut S`. A `&mut S` can be passed where a `&S` is
  expected; writing through a `&S` is an error.
- An array field is used by element: `r.prices[i]` reads one and
  `r.prices[i] = v` (or `+=` and the like) writes one, after checking that
  `i` is below the length, and `r.prices.len()` is its length. A `[u8; N]`
  field also reads whole, as a `&[u8]` of length N over the struct's bytes
  (not a copy), with `as_ptr()`, for `memcpy` and the like. An array's
  elements can be an enum, stored as `u64`s.

```rust
use sol::log_u64;

#[repr(C)]
struct Book {
    count: u8,
    prices: [u64; 4],
    open: [bool; 4],
}

fn entrypoint() -> u64 {
    let b = Book::at(0x3_0000_0000);
    for i in 0..b.prices.len() {
        b.prices[i] = 100 * (i as u64 + 1);
        b.open[i] = i % 2 == 0;
    }
    b.prices[3] += 1;
    log_u64(b.prices[3], b.open[2] as u64, Book::SIZE, 0, 0);
    0
}
```
- A `bool` field reads as `true` for any non-zero byte and is written as 0
  or 1.
- A `Pubkey` field is 32 bytes, as `[u8; 32]`, that the IDL marks as an
  address. As an `#[instruction]` argument, `Pubkey` is the 32 bytes in the
  instruction data, as a `&[u8]`; elsewhere it is a `&[u8]`.
- A reference casts to its address: `r as u64`.

**Layout** is that of `#[repr(C)]` on sBPF: fields in order, each at the
next offset that is a multiple of its alignment, and the size rounded up to
the largest alignment. A field's alignment is its size, at most 8 (so a
`u128` aligns to 8, as on sBPF); a `bool` aligns to 1, an array as its
element, a `Pubkey` to 1, a struct held in place as its largest field
(1 when packed), and a `List` as its length, 4, or its element when
that is more.
`#[repr(C, packed)]` leaves no padding. Without a `repr` attribute
rattlec uses the `#[repr(C)]` layout; write it, since Rust would
otherwise be free to reorder the fields. Solana's own account header has
exactly this layout, as [`examples/counter.rt`](../examples/counter.rt)
shows.

```rust,compile_fail
// error: writing a field needs a `&mut Counter`
#[repr(C)]
struct Counter {
    count: u64,
}

fn bump(counter: &Counter) {
    counter.count += 1;
}

fn entrypoint() -> u64 {
    0
}
```

```rust,compile_fail
// error: `Counter` has no field `total`
#[repr(C)]
struct Counter {
    count: u64,
}

fn entrypoint() -> u64 {
    let c = Counter::at(0x3_0000_0000);
    c.total
}
```

### Structs inside structs

A field can hold another struct in place, its bytes inside the outer
struct's: one (`head: Order`), or an array of them (`levels: [Order; 8]`),
as Anchor's `zero_copy` accounts and `bytemuck` structs do. `r.head` is a
reference to the inner struct (a `&mut Order` when `r` is a `&mut`), so
`r.head.price = 5` writes through it. `r.levels` is a slice of
`&Order`s (`&mut` through a `&mut`): `r.levels[i]` checks `i` against N,
`r.levels.len()` is N, and the slice can be passed to a parameter
`&[Order]` or `&[Order; N]`. `[Pubkey; N]` is a slice of N 32-byte
addresses, each a `&[u8]`.

A struct can't hold itself, or one that holds it, which would have no
end; nor one with a reference field, whose address would mean nothing
in account data.

```rust
use sol::*;

#[repr(C)]
struct Order { price: u64, size: u32, bid: bool }

#[repr(C)]
struct Market { admins: [Pubkey; 2], best: Order, levels: [Order; 4] }

fn total(levels: &[Order]) -> u64 {
    let mut sum = 0;
    for i in 0..levels.len() {
        sum += levels[i].price * levels[i].size as u64;
    }
    sum
}

fn entrypoint() -> u64 {
    let m = Market::at(0x3_0000_0000);
    m.levels[1].price = 7;
    m.levels[1].size = 3;
    m.best.price = m.levels[1].price;
    log_u64(total(m.levels), m.best.price, m.admins.len(), Market::SIZE, Order::SIZE);
    0
}
```

```rust,compile_fail
// error: `Node` holds itself, so it would have no end
#[repr(C)]
struct Node { value: u64, next: Node }

fn entrypoint() -> u64 {
    0
}
```

### Struct values

A struct can also be a value of its own, held in the function's stack
frame: `let p: Point = Point { x: 1, y: 2 };`. A literal gives every
field, in any order (`Point { x, y }` takes the locals `x` and `y`);
`Point::zeroed()` is all zero bytes. Fields read and write as through a
reference, `p.x += 1`, when `p` is `let mut`.

A value is copied whenever it goes somewhere: `let q = p`, `q = p`,
passing it and returning it. As with a `Copy` type in Rust, the copy is
independent and `p` stays usable. `*r` reads the struct a reference points
at, as a value, and `*r = v` writes one over it, so a value moves in and
out of account data or the heap in one line. A field holding a struct in
place takes a value too, `line.from = p`.

A function can take a value (`fn f(p: Point)`, `mut p: Point` to change
its own copy) and return one (`-> Point`). Where a `&Point` is expected, a
value passes its own bytes; `&mut p` gives a `&mut Point` to a `let mut`
value. A value is at most 256 bytes: a frame is 4 KiB. A larger struct
stays in memory, behind a reference.

```rust
use sol::*;

#[repr(C)]
struct Point { x: u64, y: u64 }

#[repr(C)]
struct Line { from: Point, to: Point }

fn mid(a: Point, b: Point) -> Point {
    Point { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 }
}

fn nudge(p: &mut Point) {
    p.x += 1;
}

fn entrypoint() -> u64 {
    let stored = Point::at(0x3_0000_0000);
    stored.x = 4;
    stored.y = 10;
    let mut p = *stored;          // a copy of the bytes in the heap
    p.x = 40;                     // `stored.x` is still 4
    nudge(&mut p);
    let line = Line { from: *stored, to: p };
    let m = mid(line.from, line.to);
    *Point::at(0x3_0000_0010) = m;   // a copy out
    log_u64(stored.x, p.x, m.x, m.y, Point::at(0x3_0000_0010).x);
    0
}
```

A literal gives each field an integer, a `bool`, a struct value or, for
bytes, a slice of exactly that length (checked when the program runs);
a struct with an array or `List` field starts from `S::zeroed()`. Values
aren't compared with `==`, held in tuples or `Option`s, or given to `log_u64`.
Unannotated, `let r = m.best` is a reference to the field, as before;
`let v: Order = m.best` or `let v = *m.best` is a copy.

```rust,compile_fail
// error: `p` is not `mut`
#[repr(C)]
struct Point { x: u64, y: u64 }

fn nudge(p: &mut Point) {
    p.x += 1;
}

fn entrypoint() -> u64 {
    let p = Point { x: 1, y: 2 };
    nudge(&mut p);
    p.x
}
```

A reference into a value can't outlive it, as in Rust: a function can't
return `&mut p` of a value in its frame (nor a field of one, nor a tuple
holding one, nor a `let` given one), since the frame is gone when it
returns; a block can't give a reference to a value declared inside it;
a reference variable can't be given one to a value declared after it;
and one can't be stored in memory (a struct's field, or a function that
keeps its parameter there), which outlives every frame. Each is an error
saying what the reference points into. A `mut` value parameter counts
as part of the frame, since it is the function's own copy.

```rust,compile_fail
// error: returns a reference into `p`, a value in this function's frame, which is gone when it returns
use sol::*;

#[repr(C)]
struct Point { x: u64, y: u64 }

fn origin() -> &mut Point {
    let mut p = Point { x: 0, y: 0 };
    &mut p
}

fn entrypoint() -> u64 {
    origin().x
}
```

### Lists

`List<T, N>` is a vector with room for N elements, kept in place in a
struct: a `u32` length, then N slots of `T` (at `T`'s alignment, so a
`List<u64, N>` has 4 bytes of padding after its length). `T` is an
integer, `bool`, `Pubkey` or a struct with no references. Its size is
fixed, so an account that holds one is the same size however many
elements it has: room for the most it will hold is paid for once.

| Method | Does |
|---|---|
| `l.len()`, `l.capacity()` | the length; N |
| `l.is_empty()`, `l.is_full()` | whether the length is 0; N |
| `l[i]`, `l[i] = v`, `l[i] += v` | element `i`, checked against the length (`index out of bounds`) |
| `l.get(i)` | `Some(element)` when `i` is below the length, else `None` |
| `l.set(i, v)` | `l[i] = v` |
| `l.push(v)` | adds `v` at the end (`the `List` is full` when it is) |
| `l.push_zeroed()` | adds a zeroed element and gives it, a `&mut S` for a struct list, to fill in |
| `l.pop()` | removes the last element and gives `Some` of it, or `None` when empty |
| `l.swap_remove(i)` | removes element `i`, moving the last into its place (gives it for integers) |
| `l.clear()` | sets the length to 0 |
| `l.contains(v)` | whether an element equals `v` (integers, `bool`s, `Pubkey`s) |
| `l.as_slice()` | the elements as a `&[T]` of the length |

A struct element is a reference into the list, as an element of `[S; N]`
is; `pop` gives a reference to the slot it vacated, which the next
`push` overwrites. `as_slice` is a slice of the length the list had
when it was made: after a `pop`, `swap_remove` or `clear` it still
covers the slots those emptied, whose contents a later `push` replaces;
take it again after changing the list. The methods that change a list need it through a
`&mut`. Each method first checks the stored length against N, so a list
whose length is past its capacity, which only bad data (an account
written by another program, say) can hold, stops the program with
``a `List`'s length is past its capacity`` instead of reading past it.

```rust
use sol::*;

#[repr(C)]
struct Order { price: u64, size: u32 }

#[repr(C)]
struct Book { orders: List<Order, 8>, makers: List<Pubkey, 4> }

#[accounts]
struct Place {
    #[signer]
    user: Account,
    #[writable]
    book: Account<Book>,
}

#[instruction(0)]
fn place(a: &Place, price: u64, size: u32) -> u64 {
    let o = a.book.orders.push_zeroed();
    o.price = price;
    o.size = size;
    if !a.book.makers.contains(a.user.key) && !a.book.makers.is_full() {
        a.book.makers.push(a.user.key);
    }
    log_u64(a.book.orders.len(), a.book.makers.len(), Book::SIZE, 0, 0);
    0
}
```

```rust,compile_fail
// error: `push` changes the list, which needs it reached through a `&mut`
#[repr(C)]
struct Book { prices: List<u64, 8> }

fn add(b: &Book, p: u64) {
    b.prices.push(p);
}

fn entrypoint() -> u64 {
    0
}
```

An `#[instruction]`'s struct argument can't hold a `List` or a struct in
place (its bytes are Borsh's, packed); pass a `Vec` instead. The IDL
describes both (docs/IDL.md: `{ "list": [T, N] }` and `layouts`).

## Enums and match

An enum names a set of numbers. Its variants are `u64` constants in a
module of its name, numbered from 0 or on from an explicit value; the
enum's name is a type, the same as `u64`.

```rust
use sol::log_u64;

enum Side { Bid, Ask, Both = 10 }

#[repr(C)]
struct Order { side: Side, qty: u64 }

fn weight(s: Side, qty: u64) -> u64 {
    match s {
        Side::Bid => qty,
        Side::Ask => qty * 2,
        Side::Both => 0,
    }
}

fn bucket(n: u64) -> u64 {
    match n {
        0 => 0,
        1 | 2 | 3 => 1,
        4..=99 => 2,
        x if x % 2 == 0 => x / 2,
        _ => 3,
    }
}

fn entrypoint() -> u64 {
    let o = Order::at(0x3_0000_0000);
    o.side = Side::Ask;
    o.qty = 5;
    log_u64(weight(o.side, o.qty), bucket(50), Side::Both, 0, 0);
    0
}
```

**`match x { pattern => value, .. }`** tests its arms in order and gives the
value of the first that matches. A pattern is a number, `true` or `false`,
a constant or enum variant, a range (`a..=b`, or `a..b` without `b`),
several of these joined with `|`, `_` for anything, or a lowercase name,
which matches anything and names the value in the arm. An arm can add a
condition, `pattern if cond =>`. The arms must cover every value: with a
`_` or name arm, or with every variant of an enum declared in the same
file, or with both `true` and `false`; otherwise it is an error that names
what is missing. An arm after one that matches everything is an error too.

**`#[error] enum`** declares a program's errors. Its variants are numbered
from 6000 unless given values; a value is 1 to 2^32 - 1, outside 100 to
2999, which the generated account checks use (see
[IDL.md](IDL.md#errors)). A variant's doc comment, `/// The swap would
pay out less than asked.`, is its message in the IDL. In a program with `#[instruction]`
functions, an instruction that returns one has its name logged, as
`error: Slippage`, and the IDL lists them all. `return E::Slippage;` is how
an instruction fails.

```rust
#[error]
enum VaultError { Locked, TooMuch, Empty = 6100 }

fn check(amount: u64, balance: u64) -> u64 {
    if balance == 0 {
        return VaultError::Empty;
    }
    if amount > balance {
        return VaultError::TooMuch;
    }
    0
}

fn entrypoint() -> u64 {
    check(5, 3)
}
```

Variants with data (`A(u64)`) aren't supported yet. An enum's name is a
type in the file that declares it; elsewhere, write `u64`.

## Expressions

From lowest to highest precedence, as in Rust:

| Operators | Associativity |
|---|---|
| `=` `+=` `-=` `*=` `/=` `%=` `&=` `\|=` `^=` `<<=` `>>=` | right |
| `\|\|` | left |
| `&&` | left |
| `==` `!=` `<` `<=` `>` `>=` | don't chain |
| `\|` | left |
| `^` | left |
| `&` | left |
| `<<` `>>` | left |
| `+` `-` | left |
| `*` `/` `%` | left |
| `as` | left |
| unary `!`, `&` | prefix |
| calls, method calls, indexing | postfix |

**Arithmetic** (`+ - * / %`) takes two integers of the same type and gives
that type, [checked](#checked-arithmetic). **Bitwise** `& | ^` take two
integers, or two `bool`s, of the same type. **Shifts** `<< >>` take an
integer of any width on the right; `<<` drops the bits shifted past the
type's width, as in Rust.

**Comparisons** take two integers or two `bool`s of the same type and give a
`bool`. `&&` and `||` short-circuit: the right side runs only when it decides
the result.

**`!`** negates a `bool`, or flips every bit of an integer. **Unary `-`**
negates a signed integer, aborting for `MIN`; for an unsigned one it is an
error. **`&expr`** is accepted and is the value
itself, since the only references are `&str` and `&[u8]`.

**`as`** converts between integer widths and signedness and from `bool` to
integers. Narrowing keeps the low bits, as in Rust; widening a signed
integer sign-extends it.

```rust
use sol::log_u64;

fn entrypoint() -> u64 {
    let big: u64 = 0x1234_5678;
    let low = big as u8;            // 0x78
    let flags = 0b1100u8 ^ 0b1010;  // 0b0110
    let shifted = 0xffu8 << 4;      // 0xf0: bits past 8 are dropped
    let yes = true as u64;          // 1
    let all = !0u16;                // 0xffff
    log_u64(low as u64, flags as u64, shifted as u64, yes, all as u64);
    0
}
```

**Methods** on integers: `a.wrapping_add(b)`, `a.wrapping_sub(b)` and
`a.wrapping_mul(b)` wrap at the type's width instead of aborting, and
`a.min(b)` and `a.max(b)` give the smaller or larger. Both operands have the
same type. On `&str` and `&[u8]`: `s.len()` is the length in bytes, and
`s.as_ptr()` is the address of the first byte.

**Indexing** `s[i]` reads byte `i` of a `&str` or `&[u8]` as a `u8`; `i` is a
`usize`, and an index past the end aborts.

```rust
use sol::log_u64;

fn entrypoint() -> u64 {
    let a = 250u8;
    let wrapped = a.wrapping_add(10);    // 4
    let under = 3u8.wrapping_sub(5);     // 254
    let smaller = 7u64.min(3);           // 3
    let word = b"sol";
    log_u64(wrapped as u64, under as u64, smaller, word.len(), word[2] as u64);
    0
}
```

**`if`** is an expression: with an `else`, both branches give the same type.
**`while cond { }`** and **`loop { }`** are statements; `break` and `continue`
apply to the innermost loop. A `{ }` block is an expression whose value is
its last expression without a `;`.

```rust
fn collatz_steps(start: u64) -> u64 {
    let mut n = start;
    let mut steps: u64 = 0;
    while n != 1 {
        n = if n % 2 == 0 { n / 2 } else { 3 * n + 1 };
        steps += 1;
    }
    steps
}

fn first_power_of_two_above(limit: u64) -> u64 {
    let mut p: u64 = 1;
    loop {
        if p > limit {
            break;
        }
        p *= 2;
    }
    p
}

fn entrypoint() -> u64 {
    let ok = collatz_steps(27) == 111 && first_power_of_two_above(1000) == 1024;
    if ok { 0 } else { 1 }
}
```

**`return`** leaves the function early, with a value if it returns one.

## Statements and blocks

`let name = expr;`, `let name: Type = expr;`, `let mut name = expr;`. A
variable can be assigned only if it is `mut`. Names follow block scope, and
an inner `let` may shadow an outer one.

An expression statement ends with `;`, except `if`, `while`, `loop`,
`for`, `match` and block expressions used as statements, which don't need one, as in Rust.

```rust
fn entrypoint() -> u64 {
    let x = 5u64;
    let mut total = 0u64;
    {
        let x = x * 2; // shadows the outer x inside this block
        total += x;
    }
    total += x;
    if total == 15 { 0 } else { 1 }
}
```

```rust,compile_fail
// error: is not `mut`
fn entrypoint() -> u64 {
    let x = 1u64;
    x = 2;
    0
}
```

A function's body needs no value at its end when it can't get there: it
ends in a `return`, in `abort()`, in a `loop` that only `return` leaves
(no `break` of its own), or in an `if`/`else` whose branches both end so.

**`for i in a..b { .. }`** runs its body for each value from `a` up to but
not including `b`; **`a..=b`** includes `b`, and can end at the type's
largest value without overflowing. `i` can't be assigned (write `_` for a
loop that doesn't use it). If one bound is a bare number it takes the
other's type, and a range of two bare numbers is `u64`. `break` and
`continue` work as in `while`.

**`for x in s { .. }`** goes over the elements of a slice, a local array,
an array field or a `List`, in order: it is `for i in 0..s.len()` with
`let x = s[i];` first, so the length is read before each element (a
`List` that the body pushes to or pops from is gone over as it is then)
and each element is checked as `s[i]` is. A struct element is a
reference, so `for o in book.orders { o.price += 1; }` changes the
orders through a `&mut`.

```rust
use sol::log_u64;

fn entrypoint() -> u64 {
    let n: u32 = 10;
    let mut sum: u32 = 0;
    for i in 0..n {
        if i == 7 {
            continue;
        }
        sum += i;
    }
    let mut top: u64 = 0;
    for b in 250u8..=255 {
        top += b as u64;
    }
    let prices = [3u64, 4, 5];
    let mut total = 0;
    for p in prices {
        total += p;
    }
    log_u64(sum as u64, top, total, 0, 0);
    0
}
```

## Checked arithmetic

As in Rattle's Rust dialect, arithmetic never silently wraps. When an
operation's result doesn't fit its type, the program logs where it happened
and aborts, and the transaction fails with no changes. The source checker
models supported operations under the declared preconditions.

| Operation | Aborts when | Logs |
|---|---|---|
| `a + b` | the sum is outside the type's range | `panicked at L:C: attempt to add with overflow` |
| `a - b` | the difference is outside the type's range (for unsigned, `b > a`) | `panicked at L:C: attempt to subtract with overflow` |
| `a * b` | the product is outside the type's range | `panicked at L:C: attempt to multiply with overflow` |
| `a / b` | `b == 0` | `panicked at L:C: attempt to divide by zero` |
| `a / b` | signed, `a == MIN` and `b == -1` | `panicked at L:C: attempt to divide with overflow` |
| `a % b` | `b == 0` | `panicked at L:C: attempt to calculate the remainder with a divisor of zero` |
| `a % b` | signed, `a == MIN` and `b == -1` | `panicked at L:C: attempt to calculate the remainder with overflow` |
| `-a`, `a.abs()` | `a == MIN` | `panicked at L:C: attempt to negate with overflow` |
| `a << b` | `b` ≥ the type's width, or negative | `panicked at L:C: attempt to shift left with overflow` |
| `a >> b` | `b` ≥ the type's width, or negative | `panicked at L:C: attempt to shift right with overflow` |
| `s[i]` | `i ≥ s.len()` | `panicked at L:C: index out of bounds` |

`L:C` is the line and column of the operator (or of `[`). Compound
assignments check the same way. Casts, bitwise operators and `wrapping_*`
never abort.

```rust
use sol::log_u64;

fn entrypoint() -> u64 {
    let a = 200u8;
    let b = a.wrapping_add(100); // 44, no abort
    log_u64(b as u64, 0, 0, 0, 0);
    // let c = a + 100;          // would log "panicked at ...: attempt to add with overflow"
    0
}
```

## Builtins

Builtins live in the `sol` module. Each maps to an sBPF instruction or to one
of the runtime's syscalls.

| Builtin | Does | Maps to |
|---|---|---|
| `log(s: &str or &[u8])` | logs `Program log: s` | `sol_log_` |
| `log_u64(a, b, c, d, e: u64)` | logs the five values in hex | `sol_log_64_` |
| `log_pubkey(addr: u64)` | logs the 32-byte key at `addr` in base 58 | `sol_log_pubkey` |
| `abort()` | stops the program; the transaction fails | `abort` |
| `load_u8/u16/u32/u64/u128(addr: u64) -> uN` | reads memory, little-endian | `ldxb/h/w/dw` (two for `u128`) |
| `store_u8/u16/u32/u64/u128(addr: u64, value: uN)` | writes memory, little-endian | `stxb/h/w/dw` (two for `u128`) |
| `slot() -> u64` | the current slot, from the clock sysvar | `sol_get_clock_sysvar` |
| `walk_table() -> u64`, `generated_loading() -> bool` | the generated loading's table, and whether it has run: see [For libraries](#for-libraries) | none |
| `sha256(data: &[u8], out: u64)` | writes the SHA-256 digest of `data` (a `&[u8]` or `&str`) to the 32 bytes at `out` | `sol_sha256` |
| `rent_minimum(len: u64) -> u64` | the lamports an account of `len` data bytes needs to be rent-exempt, as the runtime's `minimum_balance`, from the rent sysvar | `sol_get_rent_sysvar` |
| `rent_lamports_per_byte_year() -> u64` | the rent sysvar's lamports per byte-year | `sol_get_rent_sysvar` |
| `rent_exemption_threshold_bits() -> u64` | the rent sysvar's exemption threshold, an `f64`, as its bits | `sol_get_rent_sysvar` |
| `memcpy(to, from, len: u64)` | copies `len` bytes | `sol_memcpy_` |
| `log_data(slices, count)` | logs `count` byte slices (`{ address, length }` each) as `Program data:` in Base64 | `sol_log_data` |
| `memcmp(a, b, len, out: u64)` | compares `len` bytes; writes 0 as an `i32` at `out` when equal | `sol_memcmp_` |
| `invoke_signed(ix, infos, n_infos, seeds, n_seeds: u64) -> u64` | calls another program | `sol_invoke_signed_c` |
| `create_program_address(seeds, n, program, out: u64) -> u64` | derives a program address | `sol_create_program_address` |
| `try_find_program_address(seeds, n, program, out, bump_out: u64) -> u64` | finds a program address and its bump | `sol_try_find_program_address` |

Don't hard-code rent: clusters change it. `rent_minimum` reads the sysvar
each time and computes `(128 + len) * lamports_per_byte_year * threshold`
in integers, which is exact while the threshold is a power of two (2.0,
and 1.0 since it was retired).

Builtins returning `u64` from syscalls return the runtime's status: `0` for
success. Memory is checked by the VM: a load or store outside a mapped region,
or a store to read-only memory, fails the transaction.

The memory a program can reach:

| Region | Address | Access |
|---|---|---|
| Read-only data (string literals) | `0x0` | the compiler's own |
| The program's code | `0x1_0000_0000` | none |
| The stack | `0x2_0000_0000` | the compiler's own |
| The heap, 32 KiB | `0x3_0000_0000` | read and write; with `#[instruction]`s or `#[accounts]` loading its last 4 KiB (from `0x3_0000_7000`: argument copies, events, the loaded struct, the walk table) are the generated code's |
| The input: accounts and instruction data | `0x4_0000_0000` (the entry point's `input`) | read; write to writable accounts |

**The compiler's own regions are off limits.** Reading or writing the stack,
or reading the read-only data, by address (`load_u64(0x2_0000_0f00)`,
`store_u64(..)` into a frame, `load_u8(0)`) is undefined behaviour: the
VM allows it, but what it finds there depends on how the compiler laid out
the program, and the optimizer relies on no program doing it (it keeps
locals in registers and removes stores nobody reads). Use string literals
and locals by name, and the heap or account data for anything addressed.
A constant address in the stack, given to a builtin that reads or writes
memory (`load_u64`, `store_u8`, `memcpy`, `sha256`, ..) or to `S::at`,
is an error; an address into the stack computed at run time is undefined
behaviour all the same.

```rust,compile_fail
// error: which is in the stack
use sol::store_u64;

fn entrypoint() -> u64 {
    store_u64(0x2_0000_0ff8, 1);
    0
}
```

```rust
use sol::{load_u64, store_u64, log_u64};

const HEAP: u64 = 0x3_0000_0000;

fn entrypoint(input: u64) -> u64 {
    let accounts = load_u64(input);
    store_u64(HEAP, accounts + 1);
    log_u64(load_u64(HEAP), 0, 0, 0, 0);
    0
}
```

## Accounts and instructions

Instead of finding and checking accounts in the input by hand, a program
can declare them, and the compiler writes the parsing, the checks and the
dispatch. The result is ordinary Rattle, so nothing about it is hidden
from the optimizer or the reference interpreter.

```rust
use sol::log_u64;

#[repr(C)]
struct Counter {
    count: u64,
}

#[accounts]
struct Bump {
    #[signer]
    user: Account,
    #[writable]
    counter: Account<Counter>,
}

#[instruction(0)]
fn bump(a: &Bump, by: u64) -> u64 {
    a.counter.count += by;
    log_u64(a.counter.count, a.counter_info.lamports, 0, 0, 0);
    0
}
```

The dispatcher checks the accounts named by the handler's first
parameter. With a custom entry point, call `S::load(input)` on each path
that needs the checks. A declaration with no dispatch or reachable load
produces a warning. This check follows calls, including helpers. It cannot
tell whether a particular branch runs. Argument seeds, creation with a
payer, resizing and closing require instruction dispatch.

The compiler rejects unknown, misplaced and conflicting attributes.
Only `#[constraint]` and `#[has_one]` may occur more than once on a
field. Every such condition runs until one fails. Supply each option
inside an attribute once. `#[mut]` and `#[writable]` name the same check.

```rust,compile_fail
// error: takes no arguments
#[accounts]
struct Access { #[signer(false)] user: Account }

#[instruction(0)]
fn run(a: &Access) -> u64 { 0 }
```

**`#[accounts] struct S { .. }`** declares the accounts an instruction takes,
in order. Each field is an `Account` (any account) or an `Account<T>` (one
whose data is a `T`), with attributes for what to check:

| Attribute | Checks |
|---|---|
| `#[signer]` | the account signed the transaction |
| `#[writable]` (or `#[mut]`) | it was passed writable |
| `#[owner(program)]` | this program owns it; the default for `Account<T>` |
| `#[owner("base58")]` | that address owns it |
| `#[address("base58")]` | it is that address |
| `#[discriminator(N)]` | the first 8 bytes of its data are `N`, little-endian, instead of `T`'s own discriminator; never 0, nor another type's |
| `#[init]` | for a `#[writable]` `Account<T>` being created, which is also `#[signer]` (a new keypair account) or `#[seeds(..)]` (a PDA): all its data is still 0, and once every check passes, loading writes the discriminator (else 2014 `DiscriminatorAlreadySet`) |
| `#[has_one(f)]`, `#[has_one(f, E::X)]` | for an `Account<T>` (not `#[init]`): `T`'s `[u8; 32]` or `Pubkey` field `f` is the key of the account named `f` (else 2017 `HasOneMismatch`, or `E::X`, a variant of an `#[error]` enum) |
| `#[constraint(cond)]`, `#[constraint(cond, E::X)]` | `cond` holds once the accounts are loaded, before the instruction runs (else 2018 `ConstraintFailed`, or `E::X`) |
| `#[realloc(space = N, payer = p, zero)]` | loading resizes the account to `N` bytes, `p` paying the rent it then needs or getting back what it no longer needs; `zero` zeroes new bytes (else 2019 `ReallocTooLarge`) |
| `#[close(to = d)]` | once the instruction succeeds, its lamports go to `d`, its data is zeroed and it is the system program's |
| `#[init(payer = p, space = N)]` | as `#[init]`, and loading creates the account first, paid by `p` (else 2015 `AccountInUse`) |
| `#[seeds("vault", user)]` | it is this program's address for these seeds, found with the canonical bump; a seed is a string of at most 32 bytes, another account's name (its key), or `args.name`, an argument of the instruction (its bytes: an integer's little-endian, what `to_le_bytes()` gives; a `Pubkey`'s, `[u8; N]`'s, `&[u8]`'s or `&str`'s without a length), up to 15 seeds (the bump makes 16, the runtime's limit). Each seed is at most 32 bytes: a longer argument fails the check with 2008 and a log. Two arguments of varying length (`&[u8]`, `&str`) can't be seeds side by side, since `"ab", "c"` and `"a", "bc"` would make one address: put a fixed-size seed between them. The first 16 arguments that can be seeds can be used |
| `#[token(mint = m, authority = u)]` | it is an initialized, unfrozen SPL token account of mint `m` (under the same token program as `m`), owned by `u`; both are optional and name other accounts. Owned by the Token or Token-2022 program, and 165 bytes, or a Token-2022 account with extensions (its account type byte saying token account; never 355 bytes, a multisig's size). Add `allow_frozen` to accept a frozen account too |
| `#[mint]` | it is an initialized SPL token mint: owned by a token program, and 82 bytes, or a Token-2022 mint with extensions (more than 165 bytes but not 355, a multisig's size, its account type byte saying mint); never a token account, whose fields would read as a forged supply and decimals |

`no_extensions`, as `#[mint(no_extensions)]` or in `#[token(..)]`, refuses
Token-2022 accounts with extensions: only the plain 82 or 165 bytes pass.
Without it, extensions are allowed and not inspected: a mint may have a
permanent delegate (who can move or burn anyone's tokens), a transfer fee
or hook, or be non-transferable, and a program that moves such tokens
must look at the extensions itself or refuse them.

Seeds, mints and authorities are checked after every account's own
checks, so they may name accounts declared later. A seeded account's bump
is in the struct as `name_bump`, ready for `invoke_signed`:

```rust
#[repr(C)]
struct Vault { amount: u64 }

#[accounts]
struct Deposit {
    #[signer] user: Account,
    #[seeds("vault", user)] #[writable] vault: Account<Vault>,
    #[mint] mint: Account,
    #[token(mint = mint, authority = user)] from: Account,
}

#[instruction(0)]
fn deposit(a: &Deposit, amount: u64) -> u64 {
    a.vault.amount = a.vault.amount + amount;
    sol::log_u64(a.vault_bump, 0, 0, 0, 0);
    0
}
```

An `Account<T>`'s data starts with `T`'s discriminator, the first 8 bytes
of SHA-256(`"account:T"`) (`T` without its module path), little-endian;
the `T` follows it, at byte 8. Every `Account<T>` checks it (2007
`WrongDiscriminator`), so an account of another type, of the same size and
owned by the same program, can't be passed as a `T`. Since the name
alone gives it, two structs of one name in different modules (`a::State`,
`b::State`) would share one: an `Account<T>` of such a name doesn't compile
without its own `#[discriminator(N)]`, and no two types may share a value.
`T::DISCRIMINATOR` is the number, a `u64`, as the checks use it (and the
IDLs list it): the `#[discriminator(N)]` its accounts give, or the one
its name gives; use it rather than copying the number, which could drift.
If `Account<T>` fields give different ones, it is an error to use it.
It needs at least
`8 + T::SIZE` bytes of data. An account is made a `T` by an instruction
that declares it `#[init]`: the account must hold only zeros, and loading
the accounts writes the discriminator. An `#[init]` account must sign or
be the address of its seeds, so that no one else can initialize an account
that was created but not yet initialized: create a keypair account and
initialize it in the same transaction. A plain `#[init]` finds the
account created already; an `#[init]` that has `#[seeds(..)]` but no
`#[signer]` is then first come, first served: whoever sends the
instruction first for a created, still-zero PDA initializes it, so the
seeds should name who it belongs to (a signer's key).

`#[init(payer = p)]` creates the account as well, in the same
instruction, so there is no moment when it exists uninitialized:

```rust
use sol::*;

#[repr(C)]
struct Vault {
    amount: u64,
}

#[accounts]
struct Open {
    #[signer]
    #[writable]
    payer: Account,
    #[init(payer = payer)]
    #[writable]
    #[seeds("vault", payer)]
    vault: Account<Vault>,
    #[address("11111111111111111111111111111111")]
    system: Account,
}

#[instruction(0)]
fn open(a: &mut Open, amount: u64) -> u64 {
    a.vault.amount = amount;
    0
}
```

The account must still be empty and the system program's (else 2015
`AccountInUse`); loading checks its seeds, then calls the system program
to create it with `space` bytes (`space = N`: a number, a constant or
arithmetic of them and `T::SIZE`, from `8 + T::SIZE` to 10,240, checked
when compiled; by default `8 + T::SIZE`), owned by this program and rent-exempt
(`sol::rent_minimum(space)`), paid by `p`, which must be another
`#[signer]` `#[writable]` account; a PDA signs with its seeds and
canonical bump, a keypair account by signing the transaction. If someone
sent lamports to the address first, which makes a plain create fail, it
tops the balance up to the rent minimum (if short), allocates and
assigns instead. Then it writes the discriminator. The struct must list
the system program, as above. The calls build their arguments in the
first 384 bytes of the heap and zero them again before the instruction
runs; `S::load` refuses a struct that creates accounts. `#[has_one(..)]` and `#[constraint(..)]` run after every other check
and after `#[init]`, before the instruction. A condition names the
accounts as the struct does (`vault`, `vault_info`, `vault_bump`, and
`program_id`); it can't use the instruction's arguments.

```rust
use sol::*;

#[error]
enum VaultError {
    Locked = 6000,
}

#[repr(C)]
struct Vault {
    authority: [u8; 32],
    amount: u64,
    locked: bool,
}

#[accounts]
struct Withdraw {
    #[signer]
    authority: Account,
    #[writable]
    #[has_one(authority)]
    #[constraint(!vault.locked, VaultError::Locked)]
    vault: Account<Vault>,
}

#[instruction(0)]
fn withdraw(a: &mut Withdraw, n: u64) -> u64 {
    a.vault.amount -= n;
    0
}
```

An instruction that fails these, or any account check, has its error
logged by name like one it returns.

`#[realloc(space = N, payer = p)]` resizes a `#[writable]` `Account<T>`
while loading, before the instruction: to at least `8 + T::SIZE` bytes
and at most 10,240 more than it had when the transaction's instruction
began (else 2019 `ReallocTooLarge`). A bigger account that is no longer
rent-exempt gets the difference from `p` (another `#[signer]`
`#[writable]` account) through the system program, which the struct must
list. A smaller one gives `p` the rent it no longer needs (the rent
minimum for its old size, less the one for its new size; never lamports
deposited beyond that), once the instruction has returned 0, so that a
call of the system program during the instruction still balances; if the
instruction resized the account again, nothing is refunded.
`zero` zeroes the new bytes, which otherwise may hold what a shrink
earlier in the instruction left.

`#[close(to = d)]` on a `#[writable]` `Account<T>` closes it once the
instruction returns 0: all its lamports go to `d` (another `#[writable]`
account, not closed itself; a runtime check that `d` isn't the account,
2016, backs up the refusal of an account passed twice), its data is zeroed and emptied, discriminator and all, and it
goes to the system program. So it can't be used again, even within the
same transaction: an account that someone sends lamports again after it
was closed (revives) is an empty account of the system program, which no
`Account<T>` accepts (2004), and only an `#[init(payer = ..)]` makes it a
`T` again, as new. An instruction that fails closes nothing. A program
that closes an account by hand, moving its lamports out, must do the
same: zero its data and assign it away, or within the transaction it
keeps its type.

```rust
use sol::*;

#[repr(C)]
struct Vault {
    amount: u64,
}

#[accounts]
struct Shut {
    #[signer]
    #[writable]
    owner: Account,
    #[writable]
    #[seeds("vault", owner)]
    #[close(to = owner)]
    vault: Account<Vault>,
}

#[instruction(0)]
fn shut(a: &mut Shut) -> u64 {
    0
}
``` No account may
be passed twice among the declared ones; more accounts may follow them.
The struct the program receives holds, for each account, a reference:
`name` is the `T` for an `Account<T>` (so `a.counter.count` is its data) or
the account's header (`AccountInfo`: `key`, `owner`, `lamports`,
`data_len`, `is_signer`, `is_writable`, `executable`) for an `Account`;
`name_info` is the header of an `Account<T>`. A `#[writable]` account's
references are `&mut`; any other's are `&`, so writing to an account that
wasn't checked writable doesn't compile. `program_id` is the address of
the program's id.

**`#[instruction(N)] fn f(accounts: &S, args..) -> u64`** makes `f` the
handler of instruction `N` (0 to 255). The program's entry point is then
generated: it reads the first byte of the instruction data, decodes the
arguments after it, loads and checks the accounts, and calls the
handler. Instructions belong at the top level of the root file, and a
program with them has no entry point of its own. An `#[accounts]` struct
may declare no accounts, for an instruction that takes none.

The arguments are laid out as Borsh lays them out, so Anchor's and
Codama's clients, and the `borsh` crate, encode them:

| Argument | In the instruction data | The handler gets |
|---|---|---|
| integers, `bool` | little-endian, of their width; a `bool` 0 or 1 | the value |
| `Pubkey`, `[u8; N]` | 32 or N bytes | a `&[u8]` over them |
| `&[u8]` (or `Vec<u8>`) | a `u32` length, then the bytes | a `&[u8]` over them |
| `&str` | a `u32` length, then the bytes, which must be UTF-8 | a `&str` over them |
| `Option<T>` | a byte, 0 (`None`) or 1 (`Some`, then a `T`) | an `Option<T>` |
| `&S` for a struct `S` | its fields in order, without padding; each `bool` 0 or 1 | a `&S`: over the data when `S` has no padding, else over a copy |
| `Vec<T>` for `T` an integer, `bool`, `Pubkey` or a struct without padding | a `u32` count, then the elements | a `&[T]` over them |

Decoding is strict: every length is checked against the data that is
left (a length can't overflow: it is below 2^32, and an element at most
10 KiB), a `bool` must be 0 or 1, an `Option` must start with 0 or 1, a
string must be UTF-8 as Rust defines it, and the data must end exactly
where the arguments do. Anything else logs what was wrong (`swap: the
instruction data is too short`, `.. is longer than its arguments`, `..
`open` must be 0 or 1`, `.. a string must be UTF-8`) and returns 101,
before any account is loaded. A struct argument must be declared at the
top level of the root file and hold no references; one with padding is
copied into its `#[repr(C)]` layout in the heap's 1 KiB below the event
buffer (`0x3_0000_7000`), at most 1 KiB of them per instruction, so
programs that take such arguments must not use that range. A seed
(`args.name`) can be an integer, `Pubkey`, `[u8; N]`, `&[u8]` or `&str`
argument: its bytes, without a length.

```rust
use sol::*;

#[accounts]
struct Nothing {}

#[repr(C)]
struct Order { price: u64, size: u32, buy: bool }

#[instruction(0)]
fn place(a: &Nothing, owner: Pubkey, memo: &str, limit: Option<u64>, order: &Order, fills: Vec<u64>) -> u64 {
    log(memo);
    log_u64(owner[0] as u64, limit.unwrap_or(0), order.price, fills.len(), 0);
    0
}
```

A failed check returns its own error code and logs which account failed
and why, for example `account `pool` (1): must be writable`; the codes are
listed in [IDL.md](IDL.md). Without instructions, `S::load(input)` in a
program's own entry point loads and checks the accounts the same way, and
aborts if a check fails; in a program with instructions it doesn't
compile, since it would load them again over the ones each instruction
gets; so is calling the loading's parts (`S__try_load`,
`__rattle_walk`) or `S::at(address)` on an `#[accounts]` struct. The `T`
of an `Account<T>` holds plain data: no reference fields, and not an
`#[accounts]` struct. Loading records each account's data length in its header (as
`original_data_len`), as lib/cpi.rt's `accounts_ok` does, so `cpi_info`
and `next_account` work on a loaded account's `name_info as u64` (or `name as u64` for
an `Account`). `account(input, i)` walks the input; for an account
passed twice it gives the header of the first, and `next_account`
aborts rather than read a repeated account's short entry as a header.

#### For libraries

Two things the generated loading does are a stable interface, which a
library such as a standard library may rely on and which this compiler
keeps from release to release:

- **Each account's starting data length is at its header + 4**, a `u32`,
  written by the walk before any handler runs, for every account that
  isn't a duplicate; the runtime leaves those bytes as padding. It stays
  the length the account had when the program started, whatever a realloc
  does to the length at header + 80.
- **`sol::generated_loading()`** is `true` once the walk has run, so in
  every `#[instruction]` handler and in a program's own entry point after
  `S::load(input)`, and `false` in a program that never loads accounts
  this way (the heap starts zeroed). It reads the walk table's second
  word, the address of the instruction data's length, at
  **`sol::walk_table()`** + 8; `walk_table()` is `0x3_0000_7df0`. The
  table's first word is the number of accounts, and from + 16 come the
  first 64 accounts' header addresses (0 for a duplicate).

Use the two builtins rather than the address, which they name:

```rust
use sol::*;

#[accounts]
struct Pay { #[signer] user: Account, vault: Account }

#[instruction(0)]
fn pay(a: &Pay) -> u64 {
    if !generated_loading() {
        abort();
    }
    let header = load_u64(walk_table() + 16 + 8);
    log_u64(load_u32(header + 4) as u64, a.vault.data_len, 0, 0, 0);
    0
}
```

### Events

An `#[event] struct` declares something a program tells its clients:
`emit!(E { field: value, .. })` logs it with `sol_log_data`, as Anchor
does, so explorers and clients find it as `Program data:` in the logs: the
8 bytes of its discriminator (the first 8 bytes of
SHA-256("event:E")), then the fields in order, packed, little-endian. A
field is an integer, a `bool` or bytes (`[u8; N]` or `Pubkey`), whose
value in `emit!` is a `&[u8]` of exactly N bytes (an account's `key`, a
byte string; another length aborts); all of them, in the order the
struct declares them (a field named like a variable can be just its
name). Two events can't share a name, even in different modules, as
their discriminators would be the same. The IDL lists the events. `emit!` builds the event in the 1 KiB
below the accounts API's memory, at most 1,008 bytes of it.

```rust
use sol::*;

#[event]
struct Deposited {
    user: Pubkey,
    amount: u64,
}

#[accounts]
struct Deposit {
    #[signer]
    user: Account,
}

#[instruction(0)]
fn deposit(a: &Deposit, amount: u64) -> u64 {
    emit!(Deposited { user: a.user.key, amount });
    0
}
```

With `#[instruction]`s or `#[accounts]` loading, the generated code keeps
its state in the heap's last 4 KiB, which the program must leave alone:
the walk table and the loaded struct in the last 2 KiB (from
`0x3_0000_7800`), `emit!`'s event in the KiB before it (from
`0x3_0000_7400`), and in the KiB before that (from `0x3_0000_7000`)
copies of padded struct arguments of more than 256 bytes, which the
handler's `&S` points to, so a store there changes the argument under it.
A padded struct argument of up to 256 bytes (most) is copied into a
struct value in the dispatcher's stack frame instead, which no address
the program writes can reach. `rattlec build` warns of a store
(`store_u8` to `store_u128`, `memcpy`) to a constant address in that range.
The calls' buffers use the heap's start while a call is made, and are
zeroed again after it. The rest is the program's.

## Cross-program calls

[`lib/cpi.rt`](../lib/cpi.rt) is a module of helpers (see
[Modules](#modules)) that lays out the C-ABI structures that `invoke_signed` takes in the heap, and
provides:

| Helper | Does |
|---|---|
| `accounts_ok(input, count) -> bool` | exactly `count` accounts, none duplicated |
| `account(input, i) -> u64` | account `i`'s header (for a repeated account, the first one's) |
| `next_account(at) -> u64` | the header after the one at `at`; aborts if that account repeats an earlier one |
| `program_id_at(input) -> u64` | the address of the program's own id |
| `ix_data_at(input) -> u64` | the address of the instruction data |
| `key_eq(a, b) -> bool` | two 32-byte keys are equal |
| `cpi_info(slot, acc)` | fills account info `slot` from the account at `acc` |
| `cpi_meta(slot, key, writable, signer)` | fills account meta `slot` |
| `cpi_seed(slot, addr, len)` | fills signer seed `slot` |
| `cpi_call(program, n_metas, data_len, n_infos, n_seeds) -> u64` | calls the program, signing with the seeds if any |
| `cpi_find_address(n_seeds, program)` | finds a program address and appends its bump as a seed |
| `signer_for(n_seeds, program, key) -> u64` | finds the canonical bump of seeds 0..n_seeds, appends it, and gives the count to sign with if they make the address at `key`, else 0 |

Give `signer_for` the program's own id, `a.program_id`: a program signs
only for its own addresses. A nonzero result says the seeds make that
address, not that the account there is one the program made: check its
owner and data before trusting what it holds.

On top of it, [`lib/system.rt`](../lib/system.rt) and
[`lib/token.rt`](../lib/token.rt) call the system program, SPL Token or
Token-2022, and the associated token account program with typed
arguments. Load them beside `cpi`, which they use:

```text
#[path = "../lib/cpi.rt"]
mod cpi;
#[path = "../lib/system.rt"]
mod system;
#[path = "../lib/token.rt"]
mod token;
```

Each account is its header's address (`a.name as u64`, or
`a.name_info as u64` for an `Account<T>`), and the last argument,
`signer`, is 0 or the count `signer_for` gave, to sign as that program
address. Each first checks that the program account it is given is the
real program (for the token calls, SPL Token or Token-2022, and the call
goes to that one) and otherwise logs why and returns `WRONG_PROGRAM`,
3000, without calling anything; else it gives the call's result (a call
that fails fails the transaction).

| Helper | Calls |
|---|---|
| `system::transfer(from, to, system, lamports, signer)` | Transfer |
| `system::create_account(payer, new, system, lamports, space, owner, signer)` | CreateAccount (`owner`: the address of a 32-byte id) |
| `system::allocate(account, system, space, signer)` | Allocate |
| `system::assign(account, system, owner, signer)` | Assign |
| `system::create_or_adopt(payer, new, system, lamports, space, owner, signer)` | CreateAccount when `new` has no lamports; otherwise Transfer (up to `lamports`, if it has less), Allocate and Assign |
| `token::require_classic(token)` | nothing: 0 for SPL Token, `WRONG_PROGRAM` for Token-2022 or anything else |
| `token::transfer_checked(source, mint, destination, authority, token, amount, decimals, signer)` | TransferChecked |
| `token::mint_to(mint, destination, authority, token, amount, signer)` | MintTo |
| `token::burn(account, mint, authority, token, amount, signer)` | Burn |
| `token::close_account(account, destination, authority, token, signer)` | CloseAccount |
| `token::approve(source, delegate, owner, token, amount, signer)` | Approve |
| `token::set_authority(target, current, token, kind, new_authority, signer)` | SetAuthority (`kind`: `token::MINT_TOKENS` .. `CLOSE_ACCOUNT`; `new_authority` 0 for none) |
| `token::create_ata_idempotent(payer, ata, wallet, mint, system, token, ata_program, signer)` | the associated token account program's CreateIdempotent |

```text
fn vault_signer(a: &Vault) -> u64 {
    cpi::cpi_seed(0, "vault".as_ptr(), 5);
    cpi::cpi_seed(1, a.payer.key.as_ptr(), 32);
    cpi::signer_for(2, a.program_id, a.vault.key.as_ptr())
}

#[instruction(2)]
fn pay_out(a: &Vault, lamports: u64) -> u64 {
    let n = vault_signer(a);
    if n == 0 {
        return WRONG_ADDRESS;
    }
    system::transfer(a.vault as u64, a.to as u64, a.system as u64, lamports, n)
}
```

[`harness/tests/programs/typed_cpi.rt`](../harness/tests/programs/typed_cpi.rt)
uses every one, and `harness/tests/typed_cpi.rs` runs it against the
real programs: fake programs refused, a program address signing only
with its canonical bump, and `create_or_adopt` on fresh and prefunded
addresses.

**Making an account at a program address.** `create_account` fails when
the address already has lamports, so anyone who sends it one lamport
first blocks it. `create_or_adopt` takes both: it creates a fresh
address, and tops up, allocates and assigns a prefunded one.

**Lamports out of accounts with data.** `system::transfer` moves
lamports only out of accounts the system program owns that hold no data.
From an account the program owns (a vault `Account<T>`, say), move them
directly: take them from its lamports and add them to the receiver's
(both writable), keeping each rent-exempt and the total unchanged.

```text
let from = a.vault_info as u64;
let to = a.user as u64;
store_u64(from + cpi::ACC_LAMPORTS, load_u64(from + cpi::ACC_LAMPORTS) - amount);
store_u64(to + cpi::ACC_LAMPORTS, load_u64(to + cpi::ACC_LAMPORTS) + amount);
```

**Token-2022.** The token helpers take Token-2022 wherever they take SPL
Token, and Token-2022 mints can carry extensions that change what a
transfer does:

- a transfer fee: the destination gets less than `amount`, so a vault
  that books `amount` books more than it holds. Book the change in the
  vault's balance, read before and after the transfer, instead;
- a permanent delegate: someone else can move or burn the tokens in any
  account of that mint, vaults included;
- a transfer hook: another program runs on each transfer, and a
  transfer fails when it can't run (it fails closed).

A program that doesn't handle these takes SPL Token only
(`token::require_classic`), or refuses mints and token accounts with
extensions with `no_extensions` (see `#[mint]` and `#[token]` above).

[`examples/cpi.rt`](../examples/cpi.rt) transfers SOL and creates an account
at a program address; [`examples/token.rt`](../examples/token.rt) creates an
SPL token mint and mints and transfers tokens.

## Unchecked specifications

rattlec accepts mathematical specifications alongside executable code.
Normal builds warn at each unchecked site, including in imported files.
`rattlec build input.rt --strict` fails on any warning before writing the
program, assembly or IDL. `rattlec build input.rt --require-proofs` invokes
Z3 on every annotated function and fails on unrelated warnings or an
empty proof scope. All three modes emit the same executable code when
they succeed. Specifications never insert runtime guards.

The following forms produce warnings.

- `#![targets(..)]` describes a target for another tool. rattlec always emits
  sBPF. The supported dialect marker `#![dialect(Rust)]` needs no warning.
- `#[total]`, `#[never_panics]`, `#[partial]` and `#[unconfined]` on a function
  or as file defaults such as `#![total]`.
- `requires [name] { .. }` and `ensures [name] { .. }` clauses. The name
  is optional. The body may use AnTT notation such as `≡`, `→`, `ℕ` and `x'`.
- `ghost { .. };` items and statements, and `prove! { .. };` statements.

```rust
#![dialect(Rust)]

ghost { from native.List use get_elem? };

#[total]
#[never_panics]
fn add(x: u64, y: u64) -> u64
    requires { x + y < 2 ^ 64 }
    ensures sum { result ≡ x + y }
{
    prove! { x ≤ x + y };
    x + y
}

fn entrypoint() -> u64 {
    if add(2, 3) == 5 { 0 } else { 1 }
}
```

To reject an amount at runtime, write the condition in the handler
(e.g. `if amount == 0 { return E::Empty; }`). Use
[`#[constraint(..)]`](#accounts-and-instructions) for a condition on
loaded accounts. See [which declarations are enforced](DECLARATIONS.md)
for examples, test coverage and the build API.

## Tools

### Source proofs

The separate native command
`rattlec prove input.rt [--function module::name] [--emit-smt2 RattleProof.smt2]`
uses Z3 to check supported pure `u64`, `u128` and `bool` contracts. It verifies
the domain, the success of checked arithmetic, preconditions at reached
calls and each postcondition. The example above contains `ghost` and
`prove!` blocks and is outside this subset. See the [proof guide](PROOFS.md)
for the exact syntax, replay commands and limits.

### Formatting

`rattlec fmt file.rt ..` rewrites each file in one layout: four spaces
of indentation for each bracket still open (and four more for a line that
continues an expression, or a contract clause), one space around binary
operators and after commas and colons, none inside brackets, `Name<T>`
and `sol::{a, b}` tight, at most one blank line in a row. It keeps every
token, comment and line break where it was, so it never changes what a
program means or the bytes it compiles to, and formatting twice gives
what formatting once does. `rattlec fmt --check file.rt ..` changes
nothing: it lists the files that aren't formatted and fails if any
aren't, for CI.

```text
fn  f(a:u64,b : u64)->u64{        fn f(a: u64, b: u64) -> u64 {
let x=a+ -b*(a-1);          =>        let x = a + -b * (a - 1);
x                                     x
}                                 }
```

### Profiling

`rattlec profile program.rt trace.regs [--cu N] [--top N] [--asm]` shows where
a run spent its compute units, by source line: the costliest lines, each
function's own units, and the program's files with the units of every
line beside it. The trace is the register trace Solana's VM records when
asked: litesvm writes one `.regs` file per program invocation to the
directory `SBF_TRACE_DIR` names (create the VM with
`LiteSVM::new_debuggable(true)`, with litesvm's `register-tracing`
feature). Build the program with the same options as the one traced.
`--asm` adds every instruction, with how many times it ran and its units.

Each instruction costs a unit; a syscall's cost is worked out from its
arguments, as the VM's default budget prices it, so for most programs
the profile adds up to exactly the units the VM reported (the tests check
that). Three kinds of syscall cost what the trace can't tell (it holds no
memory): `sol_log_data`, `sol_sha256` and a call of another program.
Given the units the VM reported (`--cu`), they get what is left; a
profile with more than one of them, or without `--cu`, marks its totals
with `~`. Units in the arithmetic helpers for 128-bit values show as
`(runtime helpers)`; those in the code an `#[accounts]` struct or the
instruction dispatch generates, at the attribute that asked for it.

```text
537 compute units: 337 instructions executed, 200 in syscalls

Top 10 lines

   units      %  line                   source
     147  27.4%  (runtime helpers)
     121  22.5%  amm.rt:109             log_u64(amount_in, out, reserve_in + amount_in, reserve_out - out, 0);
     103  19.2%  amm.rt:108             log("swap: in, out, reserve in, reserve out");
      22   4.1%  amm.rt:69              let fee = amount_in / 1000 * FEE_PER_THOUSAND + (amount_in % 1000) * FEE_PER_THOUSAND / 1000;
```

`rattlec build --emit-asm` lists each instruction with the source line
and column it was compiled from.

### A language server

`rattlec lsp` is a language server on standard input and output (the
Language Server Protocol 3.17, the parts an editor needs most), for
editors to start. It keeps each open file's text, whole, and offers:

| Request | Gives |
|---|---|
| diagnostics | on opening and on every change, the compile errors (up to 10), each at its token; an error in a module's file at the `mod` that loads it |
| hover | a function's signature and doc comment, a constant's declaration, a variable's `let` or parameter, a struct's layout (each field's offset, size and type), a field's type and offset |
| go to definition | functions, structs, constants, enums and their variants, modules (their file), fields, variables |
| document symbols | the file's items, nested: a struct's fields, an enum's variants, a module's items |
| completion | attributes after `#[`, a value's fields after `.` (its struct's, when its declaration names one), a module's or enum's items after `::`, and otherwise keywords, types, builtins and the program's names |

Files that a program loads with `mod` are read from the editor when open
there, else from disk.

## Limits

- At most 32 words of arguments per function and per call.
- A tuple carries up to four words. A 128-bit integer occupies two.
  See [struct values](#struct-values) for the rules on returning structs.
- Each function's locals and temporaries fit in its 4 KiB stack frame.
- A function's code spans at most 32,767 instructions, the reach of a jump.
- A program is at most 65,536 instructions, sBPF's limit.
- Code nests at most 256 levels deep, counting brackets, blocks and
  chains of operators (each `+` in `a + b + c` adds one). Real programs stay
  far below it; past it, the error suggests `let` bindings or a helper.

```rust,compile_fail
// error: at most 32 words
fn many(a: u128, b: u128, c: u128, d: u128, e: u128, f: u128, g: u128, h: u128,
        i: u128, j: u128, k: u128, l: u128, m: u128, n: u128, o: u128, p: u128, q: u64) -> u64 {
    q
}

fn entrypoint() -> u64 {
    0
}
```

## What isn't supported yet

Each of these is refused with an error that says so:

| Feature | Error |
|---|---|
| enum variants with data | `` enum variants with data aren't supported yet `` |
| `impl`, traits, generic structs, closures | `` `impl` blocks aren't supported yet `` and the like, each with what to write instead |
| arrays passed as values | `` `a` is an array .. `` |
| `?`, loop labels, `if let` on anything but an `Option` | `` `if let` matches an `Option` `` and the like |
| `type`, `static`, `unsafe` | `` type aliases aren't supported yet `` and the like |
| macros such as `println!` | ``macro `println!` is not supported`` |
| references to individual integers | `` `&T` is not supported yet `` |
| other types | ``type `T` is not supported yet`` |
| unary minus on an unsigned integer | `` `u64` is unsigned and can't be negated `` |
| other methods | ``method `m` is not supported yet`` |

```rust,compile_fail
// error: `u64` has no `len`
fn entrypoint() -> u64 {
    for i in 7 {
    }
    0
}
```

```rust,compile_fail
// error: is unsigned and can't be negated
fn entrypoint() -> u64 {
    let x: u64 = 1;
    let y = -x;
    0
}
```

Structs can be passed and returned by value. Tuples work as parameters
and return values, but fields and array elements need a memory layout.
Use a struct there. Visibility is private or `pub`. Restricted visibility
and re-exports with `pub use` remain unsupported.
[ROADMAP.md](../ROADMAP.md) says what comes next.
