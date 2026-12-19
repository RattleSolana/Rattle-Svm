# The IDL

`rattlec build program.rt --idl program.json` writes a JSON description
of the program's interface next to the program: its instructions, the
accounts each takes and what is checked on them, the arguments and how they
are encoded, the account data layouts, and the error codes. Clients,
explorers and the `rattle` tooling read it; nothing else is needed to call
the program.

It comes from the program's `#[accounts]` structs, `#[instruction(N)]`
functions and `#[error]` enums (see [LANGUAGE.md](LANGUAGE.md)). A program
without them gets an IDL with no instructions.

Status: version `0.1`. Fields may be added; existing ones keep their meaning.
Readers should ignore fields they don't know.

The same JSON comes from the library, `rattlec::idl_files(root_name,
source, read, name)`, and from the WebAssembly build, `compiler.idl(source)`
in `playground/rattlec.js`, which returns it parsed.

## Anchor's format

`rattlec build program.rt --idl program.json --idl-format anchor
--address <program id>` writes the interface in the format of Anchor's IDL
(spec 0.1.0, as Anchor 0.30 and later write it) instead, so that the
client generators made for Anchor programs work on a Rattle program:
Codama (`@codama/nodes-from-anchor`, then any of its renderers) and
Anchor's TypeScript client (`new Program(idl)`, `BorshCoder`). The library
call is `rattlec::anchor_idl_files(root_name, source, read, name,
address)`. Without `--address` the system program's address stands in.

| rattlec | Anchor's IDL |
|---|---|
| `#[instruction(N)]` | an instruction with `"discriminator": [N]`, one byte (Anchor allows custom discriminators); its arguments follow it packed and little-endian, which is what Borsh makes of them |
| `#[accounts]` field | an instruction account with `writable` and `signer`; `#[address]` as `address`, `#[seeds]` as `pda.seeds` (`const` bytes, `account` and `arg` paths), and `#[has_one(f)]` on account `a` as `relations: ["a"]` on account `f` |
| `Account<T>` data | an entry in `accounts` (name and 8-byte discriminator, the same as Anchor's) and a type `T` with `"serialization": "bytemuck"` and `"repr": {"kind": "c"}`, whose fields include the padding `#[repr(C)]` adds as `_paddingN` byte arrays, so reading the fields in order finds each at its offset |
| `#[event]` | an entry in `events` (Anchor's discriminator) and a plain struct type: `emit!` logs the fields packed, as Anchor does |
| `#[error]` enums and the generated checks' codes | `errors`, with each `msg` |
| instruction arguments | `pubkey`, `{"array": ["u8", N]}`, `bytes`, `string`, `{"option": T}`, `{"vec": T}`, and a struct argument as `{"defined": {"name": S}}` with a Borsh struct type `S` |

What Anchor's format has no place for (owner checks, `#[token]` and
`#[mint]`, `#[init]`, `#[close]`, `#[realloc]`, `#[constraint]`) is only
in rattlec's own IDL. [`scripts/anchor-idl-check`](../scripts/anchor-idl-check)
runs Codama and Anchor's coder on the IDL of a test program, and checks
an instruction's data, an account and an event against rattlec's bytes,
and encodes an instruction with every kind of argument with Anchor's coder,
which must give the bytes the `borsh` crate gives (`harness/tests/args.rs`).

## Shape

```json
{
  "idl": "rattle/0.1",
  "name": "amm",
  "instructions": [
    {
      "name": "swap_x",
      "discriminator": 1,
      "accounts": [
        { "name": "user", "signer": true, "writable": false },
        { "name": "pool", "signer": false, "writable": true,
          "owner": "program", "data": "Pool", "discriminator": null }
      ],
      "args": [
        { "name": "amount_in", "type": "u64" },
        { "name": "min_out", "type": "u64" }
      ]
    }
  ],
  "accounts": [
    {
      "name": "Pool",
      "discriminator": [241, 154, 109, 4, 17, 177, 109, 188],
      "size": 24,
      "fields": [
        { "name": "initialized", "type": "u64", "offset": 0 },
        { "name": "reserve_x", "type": "u64", "offset": 8 },
        { "name": "reserve_y", "type": "u64", "offset": 16 }
      ]
    }
  ],
  "layouts": [],
  "events": [],
  "errors": [
    { "code": 6000, "name": "Slippage", "msg": "The swap would pay out less than the minimum asked for." }
  ],
  "types": [],
  "encoding": {
    "instruction": "discriminator as 1 byte, then each argument in order as Borsh encodes it: integers little-endian, packed with no padding",
    "bool": "1 byte, 0 or 1",
    "bytes": "a u32 length, then the bytes; a string's must be UTF-8",
    "option": "1 byte, 0 (None) or 1 (Some, then the value)",
    "vec": "a u32 count, then the elements"
  }
}
```

## Fields

### `instructions[]`

| Field | Meaning |
|---|---|
| `name` | The handler function's name. |
| `discriminator` | 0 to 255: the first byte of the instruction data. |
| `accounts` | In the order the transaction must pass them. More may follow; the program ignores them. |
| `args` | In order, after the discriminator byte, as Borsh encodes them. The data must end exactly where the last one does. |

### `instructions[].accounts[]`

| Field | Meaning |
|---|---|
| `name` | The field's name in the `#[accounts]` struct. |
| `signer` | Must sign the transaction. |
| `writable` | Must be passed writable. |
| `owner` | Absent: not checked. `"program"`: owned by this program. Otherwise a base58 address the owner must equal. |
| `address` | Absent: not checked. Otherwise the base58 address the account must have. |
| `data` | Absent: untyped. Otherwise the name of an entry in `accounts`: the account's data must be at least that size. |
| `discriminator` | Absent or `null`: an untyped account's first 8 bytes aren't checked, a typed one's must be its type's `discriminator`. Otherwise the u64 the data's first 8 bytes must hold, little-endian. |
| `init` | Present and `true`: the account is being made a `data`: its first 8 bytes must be 0, and the program writes the discriminator there. |
| `hasOne` | Fields of the account's data, each holding the key of the account of that name. |
| `realloc` | Loading resizes the account: `payer` pays (or gets back) its rent, `space` when a number, `zero` when new bytes are zeroed. |
| `close` | The account the instruction closes, once it succeeds: its lamports go to this account. |
| `payer` | With `init`: the program creates the account, paid by this account (a signer). It must be empty and the system program's. |
| `space` | With `payer`, when given as a number: the bytes it is created with (else `8 +` the size of `data`). |
| `seeds` | Absent: not checked. Otherwise the account is the program's address for these seeds, in order: `{ "const": "text" }` (the string's bytes), `{ "account": "name" }` (that account's key) or `{ "arg": "name" }` (that instruction argument's bytes, as encoded in the instruction data). A client can derive it. |
| `token` | Absent: not checked. Otherwise an initialized SPL token account, `mint` and `authority` (each optional) naming the accounts that must be its mint and owner, and `allowFrozen: true` when a frozen one passes too. |
| `mint` | Present and `true`: an SPL token mint. |
| `noExtensions` | Present and `true`: the mint or token account has no Token-2022 extensions. |

No account may appear twice among an instruction's declared accounts.

### `instructions[].args[].type` and `accounts[].fields[].type`

`u8`, `u16`, `u32`, `u64`, `u128`, `bool`; for fields also `[u8; N]` as
`{ "bytes": N }`, another array `[T; N]` as `{ "array": ["T", N] }` (an
enum element is `"u64"`), and a reference to a struct as
`{ "ref": "Name" }`. A field or argument declared `Pubkey` is `"pubkey"`: 32
bytes that are an address, which a client shows in base58. Sizes: 1, 2, 4, 8, 16, 1 bytes; `bytes` N; `array` N
times the element's; `ref` 8; `pubkey` 32.

A field can also hold another struct in place, whose layout `layouts`
gives: one as `{ "defined": "Order" }`, an array of them as
`{ "array": [{ "defined": "Order" }, N] }` (and `[Pubkey; N]` as
`{ "array": ["pubkey", N] }`), and a `List<T, N>` as
`{ "list": [T, N] }`: a little-endian `u32` length, then N slots of `T`
starting at offset 4, or 8 when `T` aligns to 8, of which the first
length are in use; the list's size rounds up to its alignment (4, or
`T`'s when more). For example `List<u64, 3>` is 32 bytes: the length,
4 bytes of padding, three `u64`s. A held struct is named by its path from the
root (`"m::Inner"`; in Anchor's format `m_Inner`), so two structs of one
name in different modules stay two types.

An argument can also be (the arguments only):

| Type | Declared | Encoded |
|---|---|---|
| `{ "bytes": N }` | `[u8; N]` | N bytes |
| `"bytes"` | `&[u8]`, `Vec<u8>` | a u32 length, then the bytes |
| `"string"` | `&str` | a u32 length, then the bytes, which must be UTF-8 |
| `{ "option": T }` | `Option<T>` | 1 byte, 0 (`None`) or 1 (`Some`), then a `T` when 1 |
| `{ "vec": T }` | `Vec<T>` | a u32 count, then the elements |
| `{ "defined": "Name" }` | `&Name`, a struct in `types` | its fields in order, packed with no padding |

The program refuses (code 101, with a log saying why) data that is too
short or too long for its arguments, a `bool` or an `Option`'s first byte
other than 0 or 1, and a string that isn't UTF-8.

### `types[]`

The structs that arguments name with `defined`: `{ "name": "Params",
"fields": [{ "name": "fee", "type": "u16" }, ..] }`, each field's type as
above. The Anchor-format IDL lists them in its `types` too, as Borsh
structs, so Anchor's and Codama's clients encode them.

### `layouts[]`

The structs account data holds in place, each once, by name: `{ "name":
"Order", "size": 16, "align": 8, "fields": [{ "name": "price", "type":
"u64", "offset": 0 }, ..] }`, laid out as `accounts[]` are. The
Anchor-format IDL lists them in its `types` as `bytemuck` structs with
their padding, and writes a `List<T, N>` field `x` as three fields:
`x_len` (`u32`), padding when `T` aligns to 8, and `x`, an array of N
`T`s; a client reads the first `x_len` of them.

### `accounts[]`

Data layouts of the structs named by `Account<T>`: the account's data is
the 8 bytes of `discriminator` (the first 8 bytes of
SHA-256("account:Name")), then the struct, of `size` bytes, each field at
its byte `offset` from the struct's start, so at `8 + offset` in the data
(`#[repr(C)]` alignment, or none when packed, which `"packed": true`
says; Anchor's format then has `"repr": {"kind": "c", "packed": true}`).

### `events[]`

The `#[event]` structs: each `emit!` logs, as `Program data: ` and Base64
(`sol_log_data`), the 8 bytes of `discriminator` (the first 8 bytes of
SHA-256("event:Name"), as Anchor's) and then `fields` in order, packed
with no padding, little-endian (a `bool` 1 byte, a `pubkey` or `bytes` as
they are). For example:

```json
{ "name": "Deposited", "discriminator": [..], "fields": [{ "name": "user", "type": "pubkey" }, { "name": "amount", "type": "u64" }] }
```

### `errors[]`

Custom program error codes the program returns, from its `#[error]` enums
(codes start at 6000), plus the codes of the generated checks, which every
program with `#[accounts]` shares. Codes 100 to 2999 are reserved for the
generated checks: an `#[error]` variant there, at 0 (success) or past
2^32 - 1 (the runtime's own errors) doesn't compile, so a code always
names one error. Each entry's `msg`, when present, says what it means: an
`#[error]` variant's doc comment (`/// ...` lines just before it, joined by
spaces), and for the generated codes, the meanings in the table below.

| Code | Name | When |
|---:|---|---|
| 100 | `UnknownInstruction` | The first byte names no instruction. |
| 101 | `InstructionDataLength` | The data's length isn't what the arguments need. |
| 2000 | `NotEnoughAccounts` | Fewer accounts than the instruction declares. |
| 2001 | `DuplicateAccount` | A declared account is passed twice. |
| 2002 | `MissingSignature` | A `#[signer]` account didn't sign. |
| 2003 | `NotWritable` | A `#[writable]` account was passed read-only. |
| 2004 | `WrongOwner` | The owner check failed. |
| 2005 | `DataTooSmall` | The account's data is smaller than its type. |
| 2006 | `WrongAddress` | The `#[address]` check failed. |
| 2007 | `WrongDiscriminator` | The account's data doesn't start with its type's discriminator, or the `#[discriminator]` given. |
| 2008 | `WrongSeeds` | The account isn't the address of its `#[seeds]`. |
| 2009 | `WrongMint` | A `#[token]` account is of another mint. |
| 2010 | `WrongAuthority` | A `#[token]` account is owned by someone else. |
| 2011 | `WrongAccountType` | A `#[mint]` isn't a mint, or a `#[token]` account isn't a token account. |
| 2012 | `NotInitialized` | A `#[mint]` or `#[token]` account isn't initialized. |
| 2013 | `Frozen` | A `#[token]` account is frozen, without `allow_frozen`. |
| 2014 | `DiscriminatorAlreadySet` | An `#[init]` account already has a discriminator: it was initialized before. |
| 2015 | `AccountInUse` | An account to create already has data or an owner other than the system program. |
| 2016 | `CloseIntoItself` | An account to close is also the one to receive its lamports. |
| 2017 | `HasOneMismatch` | A field `#[has_one(..)]` names doesn't hold the key of the account of that name. |
| 2018 | `ConstraintFailed` | An account's `#[constraint(..)]` doesn't hold. |
| 2019 | `ReallocTooLarge` | An account would grow by more than 10,240 bytes in one instruction, or shrink below its type. |

Each failed check also logs which account failed and why.
