//! `#[accounts]` structs and `#[instruction(N)]` functions.
//!
//! Both are written out as ordinary Rattle, which the parser then parses in
//! their place, so the code generator, the optimizer and the reference
//! interpreter see nothing new:
//!
//! * A module with an `#[accounts]` struct gets, once, the `AccountInfo`
//!   struct (an account's header in Solana's input) and `__rattle_walk`,
//!   which records where each account starts in a table at the end of the
//!   heap.
//! * Each `#[accounts] struct S` becomes a plain struct of references, plus
//!   `S__try_load`, which checks the accounts the struct declares and fills
//!   one in (or returns an error code), and `S__load`, behind `S::load`,
//!   which also walks the input and aborts on a failed check.
//! * The `#[instruction(N)]` functions of a file get an entry point that
//!   reads the first byte of the instruction data and calls the function it
//!   names, with its accounts loaded and its arguments decoded.
//!
//! The end of the heap belongs to this: the walk's table at `WALK_TABLE`
//! (528 bytes) and the loaded struct at `STRUCT_AT` (up to 1,520 bytes).

use crate::ast::{ArgShape, Type};
use crate::error::{Error, Pos};

/// The heap's end, 32 KiB after its start.
const HEAP_END: u64 = 0x3_0000_8000;
/// The walk's table: the number of accounts, the address of the instruction
/// data's length, then each account's header address (0 for a duplicate),
/// for the first `MAX_ACCOUNTS`.
pub const WALK_TABLE: u64 = HEAP_END - 528;
/// Where `emit!` builds an event: 1 KiB below the struct, the slice that
/// `sol_log_data` takes at its end.
pub const EVENT_AT: u64 = STRUCT_AT - 1024;
pub const EVENT_MAX: u64 = 1024 - 16;

/// An event's discriminator: the first 8 bytes of sha256("event:Name"),
/// as Anchor's.
pub fn event_discriminator(name: &str) -> u64 {
    let short = name.rsplit("::").next().unwrap_or(name);
    let hash = crate::sha256::digest(format!("event:{short}").as_bytes());
    u64::from_le_bytes(hash[..8].try_into().unwrap())
}

/// The function an `#[event] struct` gets, behind `emit!(E { .. })`: it
/// takes the fields in order (a `[u8; N]` by its address), writes the
/// discriminator and each field packed (as Borsh does) and logs them with
/// `sol_log_data`.
pub fn event_fn(name: &str, public: bool, fields: &[crate::ast::FieldDef], pos: Pos) -> Result<String, Error> {
    use crate::ast::FieldTy;
    let vis = if public { "pub " } else { "" };
    let mut params = Vec::new();
    let mut body = format!("    sol::store_u64({EVENT_AT:#x}, {:#x});\n", event_discriminator(name));
    let mut at = 8u64;
    for (i, f) in fields.iter().enumerate() {
        let (ty, size, write) = match f.ty {
            FieldTy::Bytes(n) => (
                "&[u8]".to_string(),
                n,
                format!(
                    "if v{i}.len() != {n} {{\n        sol::log(\"{name}: `{}` must be {n} bytes\");\n        sol::abort();\n    }}\n    sol::memcpy({:#x}, v{i}.as_ptr(), {n})",
                    f.name,
                    EVENT_AT + at
                ),
            ),
            FieldTy::Scalar(t) if t.is_int() || t == Type::Bool => {
                let bits = if t == Type::Bool { 8 } else { t.bits() };
                (t.name().to_string(), bits as u64 / 8, format!("sol::store_u{bits}({:#x}, v{i} as u{bits})", EVENT_AT + at))
            }
            _ => return Err(Error::at(f.pos, format!("`{name}`: an event's field is an integer, a `bool` or bytes (`[u8; N]`, `Pubkey`)"))),
        };
        params.push(format!("v{i}: {ty}"));
        body.push_str(&format!("    {write};\n"));
        at += size;
    }
    if at > EVENT_MAX {
        return Err(Error::at(pos, format!("`{name}` is {at} bytes as an event; at most {EVENT_MAX}")));
    }
    let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
    Ok(format!(
        "{vis}fn {name}__emit__{}({}) {{\n{body}    sol::store_u64({:#x}, {EVENT_AT:#x});\n    sol::store_u64({:#x}, {at});\n    sol::log_data({:#x}, 1);\n}}\n",
        names.join("__"),
        params.join(", "),
        EVENT_AT + EVENT_MAX,
        EVENT_AT + EVENT_MAX + 8,
        EVENT_AT + EVENT_MAX,
    ))
}

/// Where `S__try_load` builds the struct.
pub const STRUCT_AT: u64 = HEAP_END - 2048;
pub const MAX_ACCOUNTS: usize = 64;

/// Error codes of the generated checks, as in docs/IDL.md.
/// Each: the code, its name and what it means.
pub const ERRORS: [(u64, &str, &str); 22] = [
    (100, "UnknownInstruction", "The first byte of the instruction data names no instruction"),
    (101, "InstructionDataLength", "The instruction data's length isn't what the arguments need"),
    (2000, "NotEnoughAccounts", "Fewer accounts than the instruction declares"),
    (2001, "DuplicateAccount", "A declared account is passed twice"),
    (2002, "MissingSignature", "An account that must sign didn't"),
    (2003, "NotWritable", "An account that must be writable was passed read-only"),
    (2004, "WrongOwner", "An account has the wrong owner"),
    (2005, "DataTooSmall", "An account's data is smaller than its type"),
    (2006, "WrongAddress", "An account isn't the address it must be"),
    (2007, "WrongDiscriminator", "An account's data doesn't start with its type's discriminator"),
    (2008, "WrongSeeds", "An account isn't the address of its seeds"),
    (2009, "WrongMint", "A token account is of another mint"),
    (2010, "WrongAuthority", "A token account is owned by someone else"),
    (2011, "WrongAccountType", "A mint or token account isn't one"),
    (2012, "NotInitialized", "A mint or token account isn't initialized"),
    (2013, "Frozen", "A token account is frozen"),
    (2014, "DiscriminatorAlreadySet", "An account to initialize already has a discriminator"),
    (2015, "AccountInUse", "An account to create already has data or an owner other than the system program"),
    (2016, "CloseIntoItself", "An account to close is also the one to receive its lamports"),
    (2017, "HasOneMismatch", "An account's data doesn't hold the key of the account it names"),
    (2018, "ConstraintFailed", "An account's #[constraint] doesn't hold"),
    (2019, "ReallocTooLarge", "An account would grow by more than 10,240 bytes in one instruction, or shrink below its type"),
];

/// The system program, all zeros.
pub const SYSTEM_PROGRAM: &str = "11111111111111111111111111111111";

/// Where the generated calls of the system program build what
/// `sol_invoke_signed_c` takes: the start of the heap, zeroed again after.
/// The instruction, its account metas, the account infos, the data and the
/// signer seeds.
const CPI_AT: u64 = 0x3_0000_0000;
const CPI_METAS: u64 = CPI_AT + 64;
const CPI_INFOS: u64 = CPI_AT + 128;
const CPI_DATA: u64 = CPI_AT + 256;
const CPI_SIGNERS: u64 = CPI_AT + 320;
const CPI_END: u64 = CPI_AT + 384;

/// The SPL Token programs, either of which may own a token account or mint.
const TOKEN_PROGRAMS: [&str; 2] = ["TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA", "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb"];

/// What `#[token(..)]` asks of a token account besides being one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TokenCheck {
    /// The account that must be its mint.
    pub mint: Option<String>,
    /// The account that must own it.
    pub authority: Option<String>,
    /// `allow_frozen`: a frozen account passes too.
    pub allow_frozen: bool,
}

/// The discriminator of an `Account<T>`: the first 8 bytes of
/// SHA-256("account:T"), little-endian, at the start of the account's data.
/// `T` is the struct's own name, without its module path.
pub fn discriminator(type_name: &str) -> u64 {
    let short = type_name.rsplit("::").next().unwrap_or(type_name);
    let hash = crate::sha256::digest(format!("account:{short}").as_bytes());
    u64::from_le_bytes(hash[..8].try_into().unwrap())
}

/// `S::DISCRIMINATOR`, for each struct `S` (by its full name): the value
/// its `Account<S>` fields are checked for (a `#[discriminator(N)]` one's,
/// else the one its name gives), each different one with the field that
/// gives it; empty when no field holds an `S`.
fn account_discriminators(program: &crate::ast::Program) -> std::collections::HashMap<String, Vec<(u64, String)>> {
    let mut out: std::collections::HashMap<String, Vec<(u64, String)>> = std::collections::HashMap::new();
    for st in &program.interface.structs {
        for f in &st.fields {
            let Some(d) = &f.data else { continue };
            let short = d.rsplit("::").next().unwrap_or(d);
            let full = data_type(program, st, f).unwrap_or_else(|| d.clone());
            let value = f.discriminator.unwrap_or_else(|| discriminator(short));
            let seen = out.entry(full).or_default();
            if !seen.iter().any(|s| s.0 == value) {
                seen.push((value, format!("{}.{}", st.name, f.name)));
            }
        }
    }
    out
}

/// Puts each `S::DISCRIMINATOR` in the program's place as the number the
/// generated checks use for an `Account<S>`, so a program never copies it
/// by hand (and can't drift from it).
pub fn fill_discriminators(program: &mut crate::ast::Program) -> Result<(), Error> {
    use crate::ast::{Expr, ExprKind, Item, Stmt};
    let discs = account_discriminators(program);
    let structs: Vec<String> = program.items.iter().filter_map(|i| match i {
        Item::Struct(s) => Some(s.name.clone()),
        _ => None,
    }).collect();
    fn walk(e: &mut Expr, f: &mut dyn FnMut(&mut Expr) -> Result<(), Error>) -> Result<(), Error> {
        f(e)?;
        match &mut e.kind {
            ExprKind::Unary(_, a) | ExprKind::Cast(a, _) | ExprKind::Field(a, _) => walk(a, f)?,
            ExprKind::Binary(_, a, b) | ExprKind::Assign(a, _, b) | ExprKind::Index(a, b) | ExprKind::Repeat(a, b) => {
                walk(a, f)?;
                walk(b, f)?;
            }
            ExprKind::Call(_, args) | ExprKind::Array(args) | ExprKind::Tuple(args) => {
                for a in args {
                    walk(a, f)?;
                }
            }
            ExprKind::MethodCall(r, _, args) => {
                walk(r, f)?;
                for a in args {
                    walk(a, f)?;
                }
            }
            ExprKind::StructLit(_, fields) => {
                for (_, a) in fields {
                    walk(a, f)?;
                }
            }
            ExprKind::If(c, then, els) => {
                walk(c, f)?;
                block(then, f)?;
                if let Some(x) = els {
                    walk(x, f)?;
                }
            }
            ExprKind::While(c, b) => {
                walk(c, f)?;
                block(b, f)?;
            }
            ExprKind::Loop(b) | ExprKind::Block(b) => block(b, f)?,
            ExprKind::Return(Some(x)) => walk(x, f)?,
            _ => {}
        }
        Ok(())
    }
    fn block(b: &mut crate::ast::Block, f: &mut dyn FnMut(&mut Expr) -> Result<(), Error>) -> Result<(), Error> {
        for s in &mut b.stmts {
            match s {
                Stmt::Let { init, .. } => walk(init, f)?,
                Stmt::Expr(e) => walk(e, f)?,
            }
        }
        if let Some(t) = &mut b.tail {
            walk(t, f)?;
        }
        Ok(())
    }
    let mut fill = |e: &mut Expr| -> Result<(), Error> {
        let ExprKind::Path(p) = &e.kind else { return Ok(()) };
        if p.len() != 2 || p[1] != "DISCRIMINATOR" || !structs.contains(&p[0]) {
            return Ok(());
        }
        let value = match discs.get(&p[0]).map(Vec::as_slice) {
            None | Some([]) => discriminator(&p[0]),
            Some([(v, _)]) => *v,
            Some(several) => {
                let list: Vec<String> = several.iter().map(|(v, at)| format!("`{at}` {v:#x}")).collect();
                return Err(Error::at(e.pos, format!("`{}::DISCRIMINATOR` isn't one number: its accounts are checked for {}", p[0], list.join(", ")))
                    .help("give them one `#[discriminator(N)]`"));
            }
        };
        e.kind = ExprKind::Int(value as u128, Some(Type::U64));
        Ok(())
    };
    for item in &mut program.items {
        match item {
            Item::Fn(f) => block(&mut f.body, &mut fill)?,
            Item::Const(c) => walk(&mut c.value, &mut fill)?,
            _ => {}
        }
    }
    Ok(())
}

/// One seed of a program-derived address: a string, or another account's key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seed {
    Str(String),
    Account(String),
    /// `args.name`: an argument of the instruction, its bytes as in the
    /// instruction data (little-endian).
    Arg(String),
}

/// The instruction arguments an `#[accounts]` struct's seeds use, each
/// once, in order: the dispatcher stores where each one is in a table at
/// `seed_scratch(fields).2` before loading the accounts.
pub fn arg_seeds(fields: &[AccField]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in fields.iter().filter_map(|f| f.seeds.as_ref()).flatten() {
        if let Seed::Arg(n) = s {
            if !out.contains(n) {
                out.push(n.clone());
            }
        }
    }
    out
}

/// Where a struct's address derivations work, just past the loaded struct:
/// the seeds' (pointer, length) pairs, then the derived address and bump.
fn seed_scratch(fields: &[AccField]) -> (u64, u64) {
    let (_, program_id) = layout(fields);
    let scratch = (STRUCT_AT + program_id + 8).div_ceil(8) * 8;
    (scratch, scratch + 16 * 16)
}

/// At most this many of an instruction's arguments can be seeds: the
/// dispatcher lists the first ones at `ARG_DIR`.
pub const MAX_ARG_SEEDS: u64 = 16;

/// Whether an argument of this shape can be a seed: its bytes as they are.
fn seedable(s: &ArgShape) -> bool {
    matches!(s, ArgShape::Int(_) | ArgShape::Pubkey | ArgShape::ByteArray(_) | ArgShape::Bytes | ArgShape::Str)
}

/// The arguments the dispatcher lists at `ARG_DIR` for seeds, by index:
/// the first `MAX_ARG_SEEDS` that can be seeds.
fn listed_seed_args(ins: &Instr) -> Vec<usize> {
    (0..ins.args.len()).filter(|&k| ins.shapes.get(k).is_some_and(seedable)).take(MAX_ARG_SEEDS as usize).collect()
}

/// The instruction's arguments, for seeds: a count, then for each its
/// name's `arg_hash`, where it is in the instruction data and its size.
pub const ARG_DIR: u64 = WALK_TABLE - 8 - 24 * MAX_ARG_SEEDS;

/// An argument's name as the dispatcher lists it: 31 bits of FNV-1a.
pub fn arg_hash(name: &str) -> u64 {
    let mut h: u32 = 0x811c_9dc5;
    for b in name.bytes() {
        h = (h ^ b as u32).wrapping_mul(0x0100_0193);
    }
    (h & 0x7fff_ffff) as u64
}

/// Who must own an account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Owner {
    Any,
    /// This program.
    Program,
    /// A fixed address, kept as written (base58) and as four words.
    Key(String, [u64; 4]),
}

/// One account an `#[accounts]` struct declares.
#[derive(Clone, Debug)]
pub struct AccField {
    pub name: String,
    /// `Account<T>`: the struct its data holds.
    pub data: Option<String>,
    pub signer: bool,
    pub writable: bool,
    pub owner: Owner,
    pub address: Option<(String, [u64; 4])>,
    pub discriminator: Option<u64>,
    /// `#[init]`: an `Account<T>` being created, its discriminator still 0;
    /// loading it writes the discriminator.
    pub init: bool,
    /// `#[init(payer = p, space = N)]`: loading also creates it, paid by
    /// account `p`, with `N` bytes (by default `8 + T::SIZE`).
    pub payer: Option<String>,
    pub space: Option<String>,
    /// `#[close(to = d)]`: after the instruction succeeds, its lamports go
    /// to account `d`, its data is zeroed and it goes to the system program.
    pub close: Option<String>,
    /// `#[has_one(f)]`: field `f` of its data is the key of account `f`;
    /// with the error to return instead of 2017, if given.
    pub has_one: Vec<(String, Option<String>)>,
    /// `#[constraint(expr)]`, `#[constraint(expr, Error::X)]`: a condition
    /// on the loaded accounts, and the error if it fails (else 2018).
    pub constraints: Vec<(String, Option<String>)>,
    /// `#[realloc(space = N, payer = p, zero)]`: the size loading resizes
    /// the account to, who pays its rent (and gets back what a smaller
    /// one no longer needs), and whether new bytes are zeroed.
    pub realloc: Option<(String, String, bool)>,
    /// `#[seeds(..)]`: the account is this program's address for them, with
    /// the canonical bump, which the struct holds as `name_bump`.
    pub seeds: Option<Vec<Seed>>,
    /// `#[token(mint = m, authority = a)]`: an SPL token account, with that
    /// mint and owner when given (the names of other accounts).
    pub token: Option<TokenCheck>,
    /// `#[mint]`: an SPL token mint.
    pub mint: bool,
    /// `no_extensions` in `#[mint(..)]` or `#[token(..)]`: no Token-2022
    /// extensions (the plain 82 or 165 bytes).
    pub no_extensions: bool,
    pub pos: Pos,
}

/// An `#[accounts]` struct, as the IDL describes it.
#[derive(Clone, Debug)]
pub struct AccStruct {
    pub name: String,
    pub fields: Vec<AccField>,
}

/// An `#[instruction(N)]` function, as the IDL describes it.
#[derive(Clone, Debug)]
pub struct Instr {
    pub tag: u8,
    pub name: String,
    /// The `#[accounts]` struct its first parameter refers to.
    pub accounts: String,
    pub args: Vec<(String, Type)>,
    /// Each argument's layout in the instruction data.
    pub shapes: Vec<crate::ast::ArgShape>,
    pub pos: Pos,
}

/// The program's interface, for `--idl`.
#[derive(Clone, Debug, Default)]
pub struct Interface {
    pub structs: Vec<AccStruct>,
    pub instructions: Vec<Instr>,
    /// `#[error]` enums: each variant's name and code.
    pub errors: Vec<(String, u64)>,
    /// The doc comments of `#[error]` variants, by code: the IDL's `msg`.
    pub error_msgs: Vec<(u64, String)>,
    /// The `#[error]` enums' names.
    pub error_enums: Vec<String>,
}

impl Interface {
    pub fn extend(&mut self, other: Interface) {
        self.structs.extend(other.structs);
        self.instructions.extend(other.instructions);
        self.errors.extend(other.errors);
        self.error_msgs.extend(other.error_msgs);
        self.error_enums.extend(other.error_enums);
    }
}

/// The 32 bytes a base58 address stands for, as four little-endian words.
pub fn base58(text: &str, pos: Pos) -> Result<[u64; 4], Error> {
    const ALPHABET: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    let bad = || Error::at(pos, format!("`{text}` isn't a base58 address of 32 bytes"));
    // Big-endian bytes, built up digit by digit.
    let mut bytes: Vec<u8> = Vec::new();
    for c in text.bytes() {
        let mut carry = ALPHABET.iter().position(|&a| a == c).ok_or_else(bad)? as u32;
        for b in bytes.iter_mut().rev() {
            carry += *b as u32 * 58;
            *b = carry as u8;
            carry >>= 8;
        }
        while carry > 0 {
            bytes.insert(0, carry as u8);
            carry >>= 8;
        }
    }
    let zeros = text.bytes().take_while(|&c| c == b'1').count();
    let mut full = vec![0u8; zeros];
    full.extend(bytes);
    if full.len() != 32 {
        return Err(bad());
    }
    let mut words = [0u64; 4];
    for (i, w) in words.iter_mut().enumerate() {
        *w = u64::from_le_bytes(full[i * 8..i * 8 + 8].try_into().unwrap());
    }
    Ok(words)
}

/// Rattle that checks the 32 bytes at `at` equal `words`; on a mismatch,
/// logs `why` and returns `code`.
fn key_check(at: &str, words: &[u64; 4], why: &str, code: u64) -> String {
    let cond: Vec<String> = (0..4).map(|i| format!("sol::load_u64({at} + {}) != {:#x}", i * 8, words[i])).collect();
    format!("    if {} {{\n        sol::log({why:?});\n        return {code};\n    }}\n", cond.join(" || "))
}

/// The items a module gets once, with its first `#[accounts]` struct.
pub fn helpers(public: bool) -> String {
    let vis = if public { "pub " } else { "" };
    format!(
        "/// An account's header in the program's input.
#[repr(C)]
{vis}struct AccountInfo {{
    dup: u8,
    is_signer: bool,
    is_writable: bool,
    executable: bool,
    original_data_len: u32,
    key: [u8; 32],
    owner: [u8; 32],
    lamports: u64,
    data_len: u64,
}}

/// Account info `slot` for the system program calls: the account whose
/// header is at `a`.
{vis}fn __rattle_info(slot: u64, a: u64) {{
    let at = {CPI_INFOS:#x} + slot * 56;
    sol::store_u64(at, a + 8);
    sol::store_u64(at + 8, a + 72);
    sol::store_u64(at + 16, sol::load_u64(a + 80));
    sol::store_u64(at + 24, a + 88);
    sol::store_u64(at + 32, a + 40);
    sol::store_u64(at + 40, sol::load_u64((a + 88 + sol::load_u32(a + 4) as u64 + 10240 + 7) & !7));
    sol::store_u8(at + 48, sol::load_u8(a + 1));
    sol::store_u8(at + 49, sol::load_u8(a + 2));
    sol::store_u8(at + 50, sol::load_u8(a + 3));
}}

/// Account meta `slot`: the account whose header is at `a`, writable.
{vis}fn __rattle_meta(slot: u64, a: u64, signer: bool) {{
    let at = {CPI_METAS:#x} + slot * 16;
    sol::store_u64(at, a + 8);
    sol::store_u8(at + 8, 1);
    sol::store_u8(at + 9, signer as u8);
}}

/// Calls the system program (its header at `system`) with the metas, data
/// and signer seeds in place, and the two account infos.
{vis}fn __rattle_system(system: u64, metas: u64, len: u64, signers: u64) -> u64 {{
    sol::store_u64({CPI_AT:#x}, system + 8);
    sol::store_u64({CPI_AT:#x} + 8, {CPI_METAS:#x});
    sol::store_u64({CPI_AT:#x} + 16, metas);
    sol::store_u64({CPI_AT:#x} + 24, {CPI_DATA:#x});
    sol::store_u64({CPI_AT:#x} + 32, len);
    sol::invoke_signed({CPI_AT:#x}, {CPI_INFOS:#x}, 2, {CPI_SIGNERS:#x}, signers)
}}

/// The heap the calls used, zero again for the program.
{vis}fn __rattle_cpi_clear() {{
    let mut at: u64 = {CPI_AT:#x};
    while at < {CPI_END:#x} {{
        sol::store_u64(at, 0);
        at = at + 8;
    }}
}}

{vis}fn __rattle_walk(input: u64) -> u64 {{
    let count = sol::load_u64(input);
    sol::store_u64({WALK_TABLE:#x}, count);
    let mut at = input + 8;
    let mut i: u64 = 0;
    while i < count {{
        if sol::load_u8(at) != 0xff {{
            if i < {MAX_ACCOUNTS} {{
                sol::store_u64({WALK_TABLE:#x} + 16 + i * 8, 0);
            }}
            at = at + 8;
        }} else {{
            // The data length as the program starts, in the header's
            // padding, where lib/cpi.rt's walk reads it.
            sol::store_u32(at + 4, sol::load_u64(at + 80) as u32);
            if i < {MAX_ACCOUNTS} {{
                sol::store_u64({WALK_TABLE:#x} + 16 + i * 8, at);
            }}
            at = ((at + 88 + sol::load_u64(at + 80) + 10240 + 7) & !7) + 8;
        }}
        i = i + 1;
    }}
    sol::store_u64({WALK_TABLE:#x} + 8, at);
    at
}}
"
    )
}

/// Where each field of the generated struct is: each account's reference,
/// then `NAME_info` for each typed one, then `program_id`.
fn layout(fields: &[AccField]) -> (Vec<(String, String, u64)>, u64) {
    let mut out = Vec::new();
    let mut at = 0;
    for f in fields {
        let m = if f.writable { "&mut " } else { "&" };
        match &f.data {
            Some(t) => {
                out.push((f.name.clone(), format!("{m}{t}"), at));
                at += 8;
                out.push((format!("{}_info", f.name), format!("{m}AccountInfo"), at));
            }
            None => out.push((f.name.clone(), format!("{m}AccountInfo"), at)),
        }
        at += 8;
    }
    for f in fields.iter().filter(|f| f.seeds.is_some()) {
        out.push((format!("{}_bump", f.name), "u64".to_string(), at));
        at += 8;
    }
    (out, at)
}

/// The struct and the functions an `#[accounts] struct` becomes.
pub fn expand(name: &str, public: bool, fields: &[AccField], pos: Pos) -> Result<String, Error> {
    if fields.len() > MAX_ACCOUNTS {
        return Err(Error::at(pos, format!("`{name}` declares more than {MAX_ACCOUNTS} accounts")));
    }
    let vis = if public { "pub " } else { "" };
    let (slots, program_id) = layout(fields);
    let mut s = format!("#[repr(C)]\n{vis}struct {name} {{\n");
    for (f, ty, _) in &slots {
        s.push_str(&format!("    {f}: {ty},\n"));
    }
    s.push_str("    program_id: u64,\n}\n\n");

    let n = fields.len();
    s.push_str(&format!(
        "{vis}fn {name}__try_load() -> u64 {{
    if sol::load_u64({WALK_TABLE:#x}) < {n} {{
        sol::log(\"{name}: needs {n} accounts\");
        return 2000;
    }}
    let ix = sol::load_u64({WALK_TABLE:#x} + 8);
    let program_id = ix + 8 + sol::load_u64(ix);
    sol::store_u64({STRUCT_AT:#x} + {program_id}, program_id);
"
    ));
    for (k, f) in fields.iter().enumerate() {
        let who = format!("account `{}` ({k})", f.name);
        s.push_str(&format!(
            "    let a{k} = sol::load_u64({WALK_TABLE:#x} + {});\n    if a{k} == 0 {{\n        sol::log(\"{who}: passed twice\");\n        return 2001;\n    }}\n",
            16 + 8 * k
        ));
        if f.signer {
            s.push_str(&format!("    if sol::load_u8(a{k} + 1) == 0 {{\n        sol::log(\"{who}: must sign\");\n        return 2002;\n    }}\n"));
        }
        if f.writable {
            s.push_str(&format!("    if sol::load_u8(a{k} + 2) == 0 {{\n        sol::log(\"{who}: must be writable\");\n        return 2003;\n    }}\n"));
        }
        if f.payer.is_some() {
            // Created here: still empty and the system program's (which
            // is all zeros); it may hold lamports already.
            s.push_str(&format!(
                "    if sol::load_u64(a{k} + 80) != 0 || sol::load_u64(a{k} + 40) != 0 || sol::load_u64(a{k} + 48) != 0 || sol::load_u64(a{k} + 56) != 0 || sol::load_u64(a{k} + 64) != 0 {{\n        sol::log(\"{who}: already in use\");\n        return 2015;\n    }}\n"
            ));
            if let Some((text, words)) = &f.address {
                s.push_str(&key_check(&format!("a{k} + 8"), words, &format!("{who}: must be {text}"), 2006));
            }
            continue;
        }
        match &f.owner {
            Owner::Any => {}
            Owner::Program => s.push_str(&format!(
                "    if {} {{\n        sol::log(\"{who}: not owned by this program\");\n        return 2004;\n    }}\n",
                (0..4).map(|i| format!("sol::load_u64(a{k} + {}) != sol::load_u64(program_id + {})", 40 + i * 8, i * 8)).collect::<Vec<_>>().join(" || ")
            )),
            Owner::Key(text, words) => s.push_str(&key_check(&format!("a{k} + 40"), words, &format!("{who}: must be owned by {text}"), 2004)),
        }
        if let Some((text, words)) = &f.address {
            s.push_str(&key_check(&format!("a{k} + 8"), words, &format!("{who}: must be {text}"), 2006));
        }
        // An `Account<T>`'s data is its discriminator, then a `T`.
        let min = match (&f.data, f.discriminator) {
            (Some(t), _) => Some(format!("8 + {t}::SIZE")),
            (None, Some(_)) => Some("8".to_string()),
            (None, None) => None,
        };
        if let Some(min) = min {
            s.push_str(&format!("    if sol::load_u64(a{k} + 80) < {min} {{\n        sol::log(\"{who}: data too small\");\n        return 2005;\n    }}\n"));
        }
        // Every `Account<T>` has one, so an account of another type of the
        // same size can't pose as a `T`.
        let disc = f.discriminator.or(f.data.as_deref().map(discriminator));
        if f.init {
            // Every byte of a new account is 0, not only the discriminator's.
            s.push_str(&format!(
                "    let ilen{k} = sol::load_u64(a{k} + 80);\n    let mut z{k}: u64 = 0;\n    while z{k} < ilen{k} {{\n        if z{k} + 8 <= ilen{k} {{\n            if sol::load_u64(a{k} + 88 + z{k}) != 0 {{\n                sol::log(\"{who}: already initialized\");\n                return 2014;\n            }}\n            z{k} = z{k} + 8;\n        }} else {{\n            if sol::load_u8(a{k} + 88 + z{k}) != 0 {{\n                sol::log(\"{who}: already initialized\");\n                return 2014;\n            }}\n            z{k} = z{k} + 1;\n        }}\n    }}\n"
            ));
        } else if let Some(d) = disc {
            s.push_str(&format!("    if sol::load_u64(a{k} + 88) != {d:#x} {{\n        sol::log(\"{who}: wrong discriminator\");\n        return 2007;\n    }}\n"));
        }
    }
    // Checks that name other accounts, all of them loaded by now.
    let index = |n: &str, what: &str| {
        fields.iter().position(|f| f.name == n).ok_or_else(|| Error::at(pos, format!("`{name}`: {what} names `{n}`, which isn't one of its accounts")))
    };
    let same_key = |a: &str, b: &str| (0..4).map(|i| format!("sol::load_u64({a} + {}) != sol::load_u64({b} + {})", i * 8, i * 8)).collect::<Vec<_>>().join(" || ");
    let is_token_program = |at: &str| {
        TOKEN_PROGRAMS
            .iter()
            .map(|p| {
                let w = base58(p, pos).expect("a valid address");
                format!("({})", (0..4).map(|i| format!("sol::load_u64({at} + {}) != {:#x}", i * 8, w[i])).collect::<Vec<_>>().join(" || "))
            })
            .collect::<Vec<_>>()
            .join(" && ")
    };
    // Whether the key at `at` is the Token-2022 program.
    let is_token_2022 = |at: &str| {
        let w = base58(TOKEN_PROGRAMS[1], pos).expect("a valid address");
        format!("({})", (0..4).map(|i| format!("sol::load_u64({at} + {}) == {:#x}", i * 8, w[i])).collect::<Vec<_>>().join(" && "))
    };
    // Seeds and the derived address go just past the struct.
    let (scratch, out_at) = seed_scratch(fields);
    let args = arg_seeds(fields);
    if fields.iter().any(|f| f.seeds.is_some()) && out_at + 40 > ARG_DIR {
        return Err(Error::at(pos, format!("`{name}` has too many accounts to also derive addresses")));
    }
    let mut second = String::new();
    for (k, f) in fields.iter().enumerate() {
        let who = format!("account `{}` ({k})", f.name);
        if f.mint || f.token.is_some() {
            // A mint is 82 bytes, a token account 165. Token-2022 pads one
            // with extensions to 165 bytes and puts its kind after: 1 for
            // a mint, 2 for a token account. Anything else, a mint passed as
            // a token account or the other way, is refused: their fields
            // overlap. Token-2022 never makes a mint or token account of 355
            // bytes, a multisig's size: its signer keys cover byte 165.
            let (len, kind, what) = if f.mint { (82, 1, "a mint") } else { (165, 2, "a token account") };
            second.push_str(&format!(
                "    if {} {{\n        sol::log(\"{who}: must be owned by a token program\");\n        return 2004;\n    }}\n",
                is_token_program(&format!("a{k} + 40")),
            ));
            if f.no_extensions {
                second.push_str(&format!(
                    "    if sol::load_u64(a{k} + 80) != {len} {{\n        sol::log(\"{who}: not {what} without extensions\");\n        return 2011;\n    }}\n"
                ));
            } else {
                second.push_str(&format!(
                    "    let len{k} = sol::load_u64(a{k} + 80);\n    if len{k} != {len} && !({} && len{k} > 165 && len{k} != 355 && sol::load_u8(a{k} + 88 + 165) == {kind}) {{\n        sol::log(\"{who}: not {what}\");\n        return 2011;\n    }}\n",
                    is_token_2022(&format!("a{k} + 40")),
                ));
            }
        }
        if f.mint {
            second.push_str(&format!("    if sol::load_u8(a{k} + 88 + 45) != 1 {{\n        sol::log(\"{who}: not initialized\");\n        return 2012;\n    }}\n"));
        }
        if let Some(TokenCheck { mint, authority, allow_frozen }) = &f.token {
            // The state: 0 uninitialized, 1 initialized, 2 frozen.
            second.push_str(&format!("    let state{k} = sol::load_u8(a{k} + 88 + 108);\n    if state{k} == 0 {{\n        sol::log(\"{who}: not initialized\");\n        return 2012;\n    }}\n"));
            if !allow_frozen {
                second.push_str(&format!("    if state{k} == 2 {{\n        sol::log(\"{who}: frozen\");\n        return 2013;\n    }}\n"));
            }
            if let Some(m) = mint {
                let j = index(m, "`#[token(mint = ..)]`")?;
                second.push_str(&format!("    if {} {{\n        sol::log(\"{who}: not of mint `{m}`\");\n        return 2009;\n    }}\n", same_key(&format!("a{k} + 88"), &format!("a{j} + 8"))));
                // Under the same token program as its mint.
                second.push_str(&format!(
                    "    if {} {{\n        sol::log(\"{who}: not under the token program of `{m}`\");\n        return 2004;\n    }}\n",
                    same_key(&format!("a{k} + 40"), &format!("a{j} + 40"))
                ));
            }
            if let Some(a) = authority {
                let j = index(a, "`#[token(authority = ..)]`")?;
                second.push_str(&format!("    if {} {{\n        sol::log(\"{who}: not owned by `{a}`\");\n        return 2010;\n    }}\n", same_key(&format!("a{k} + 120"), &format!("a{j} + 8"))));
            }
        }
        if let Some(seeds) = &f.seeds {
            for (i, seed) in seeds.iter().enumerate() {
                let (ptr, len) = match seed {
                    Seed::Str(text) => (format!("\"{text}\".as_ptr()"), text.len().to_string()),
                    Seed::Account(n) => (format!("a{} + 8", index(n, "`#[seeds(..)]`")?), "32".to_string()),
                    Seed::Arg(n) => {
                        // Found by name among the arguments the dispatcher
                        // listed for this instruction.
                        let e = format!("e{k}_{i}");
                        second.push_str(&format!(
                            "    let mut {e}: u64 = 0;\n    let mut j{e}: u64 = 0;\n    while j{e} < sol::load_u64({ARG_DIR:#x}) && j{e} < {MAX_ARG_SEEDS} {{\n        if sol::load_u64({ARG_DIR:#x} + 8 + j{e} * 24) == {:#x} {{\n            {e} = {ARG_DIR:#x} + 8 + j{e} * 24;\n        }}\n        j{e} = j{e} + 1;\n    }}\n    if {e} == 0 {{\n        sol::log(\"{who}: the instruction has no argument `{n}` for its seeds\");\n        return 2008;\n    }}\n",
                            arg_hash(n)
                        ));
                        // The runtime takes seeds of at most 32 bytes.
                        second.push_str(&format!(
                            "    if sol::load_u64({e} + 16) > 32 {{\n        sol::log(\"{who}: seed `{n}` is longer than 32 bytes\");\n        return 2008;\n    }}\n"
                        ));
                        (format!("sol::load_u64({e} + 8)"), format!("sol::load_u64({e} + 16)"))
                    }
                };
                second.push_str(&format!("    sol::store_u64({:#x}, {ptr});\n    sol::store_u64({:#x}, {len});\n", scratch + 16 * i as u64, scratch + 16 * i as u64 + 8));
            }
            let bump = slots.iter().find(|s| s.0 == format!("{}_bump", f.name)).unwrap().2;
            second.push_str(&format!(
                "    if sol::try_find_program_address({scratch:#x}, {}, program_id, {out_at:#x}, {:#x}) != 0 || {} {{\n        sol::log(\"{who}: not the address of its seeds\");\n        return 2008;\n    }}\n    sol::store_u64({STRUCT_AT:#x} + {bump}, sol::load_u8({:#x}) as u64);\n",
                seeds.len(),
                out_at + 32,
                same_key(&format!("a{k} + 8"), &format!("{out_at:#x}")),
                out_at + 32,
            ));
        }
        if let Some((space, payer, zero)) = &f.realloc {
            let j = index(payer, "`#[realloc(payer = ..)]`")?;
            if !fields[j].signer || !fields[j].writable || j == k || f.data.is_none() || !f.writable || f.init || f.close.is_some() {
                return Err(Error::at(f.pos, format!("`{}`: `#[realloc(..)]` is for a `#[writable]` `Account<T>` (not `#[init]` or closed), its payer another `#[signer]` `#[writable]` account", f.name)));
            }
            let sys = fields.iter().position(|g| g.address.as_ref().is_some_and(|a| a.0 == SYSTEM_PROGRAM)).ok_or_else(|| {
                Error::at(f.pos, format!("`{}`: resizing an account may call the system program for its rent, which `{name}` must list", f.name))
                    .help(format!("add `#[address(\"{SYSTEM_PROGRAM}\")] system: Account`"))
            })?;
            let t = f.data.as_deref().unwrap();
            let zeroing = if *zero {
                format!("        let mut z{k}: u64 = old{k};\n        while z{k} < new{k} {{\n            sol::store_u8(a{k} + 88 + z{k}, 0);\n            z{k} = z{k} + 1;\n        }}\n")
            } else {
                String::new()
            };
            second.push_str(&format!(
                "    let new{k}: u64 = {space};
    let old{k} = sol::load_u64(a{k} + 80);
    if new{k} < 8 + {t}::SIZE || new{k} > sol::load_u32(a{k} + 4) as u64 + 10240 {{
        sol::log(\"{who}: can't be resized to that\");
        return 2019;
    }}
    let rent{k} = sol::rent_minimum(new{k});
    let have{k} = sol::load_u64(a{k} + 72);
    if have{k} < rent{k} {{
        __rattle_info(0, a{j});
        __rattle_info(1, a{k});
        __rattle_meta(0, a{j}, true);
        __rattle_meta(1, a{k}, false);
        sol::store_u32({CPI_DATA:#x}, 2);
        sol::store_u64({:#x}, rent{k} - have{k});
        let c{k} = __rattle_system(a{sys}, 2, 12, 0);
        __rattle_cpi_clear();
        if c{k} != 0 {{
            sol::log(\"{who}: its payer couldn't pay the rent\");
            return c{k};
        }}
    }}
    sol::store_u64(a{k} + 80, new{k});
    if new{k} > old{k} {{
{zeroing}    }}
",
                CPI_DATA + 4,
            ));
        }
        if let Some(payer) = &f.payer {
            let j = index(payer, "`#[init(payer = ..)]`")?;
            if !fields[j].signer || !fields[j].writable || j == k {
                return Err(Error::at(f.pos, format!("`{}`: its payer `{payer}` must be another account, `#[signer]` and `#[writable]`", f.name)));
            }
            let sys = fields.iter().position(|g| g.address.as_ref().is_some_and(|a| a.0 == SYSTEM_PROGRAM)).ok_or_else(|| {
                Error::at(f.pos, format!("`{}`: creating an account calls the system program, which `{name}` must list", f.name))
                    .help(format!("add `#[address(\"{SYSTEM_PROGRAM}\")] system: Account`"))
            })?;
            let t = f.data.as_deref().unwrap_or("u64");
            let space = f.space.clone().unwrap_or_else(|| format!("8 + {t}::SIZE"));
            // A PDA signs with its seeds and bump; a new keypair account
            // signed the transaction.
            let signers = match &f.seeds {
                Some(seeds) => {
                    let n = seeds.len() as u64;
                    second.push_str(&format!(
                        "    sol::store_u64({:#x}, {:#x});\n    sol::store_u64({:#x}, 1);\n    sol::store_u64({CPI_SIGNERS:#x}, {scratch:#x});\n    sol::store_u64({:#x}, {});\n",
                        scratch + 16 * n,
                        out_at + 32,
                        scratch + 16 * n + 8,
                        CPI_SIGNERS + 8,
                        n + 1
                    ));
                    1
                }
                None => 0,
            };
            let owner = |at: u64| (0..4).map(|i| format!("        sol::store_u64({:#x}, sol::load_u64(program_id + {}));\n", at + 8 * i, 8 * i)).collect::<String>();
            second.push_str(&format!(
                "    let space{k}: u64 = {space};
    if space{k} < 8 + {t}::SIZE || space{k} > 10240 {{
        sol::log(\"{who}: its space must be from 8 + the size of its type to 10,240 bytes\");
        return 2005;
    }}
    let rent{k} = sol::rent_minimum(space{k});
    let have{k} = sol::load_u64(a{k} + 72);
    __rattle_info(0, a{j});
    __rattle_info(1, a{k});
    let mut c{k}: u64 = 0;
    if have{k} == 0 {{
        __rattle_meta(0, a{j}, true);
        __rattle_meta(1, a{k}, true);
        sol::store_u32({CPI_DATA:#x}, 0);
        sol::store_u64({:#x}, rent{k});
        sol::store_u64({:#x}, space{k});
{}        c{k} = __rattle_system(a{sys}, 2, 52, {signers});
    }} else {{
        if have{k} < rent{k} {{
            __rattle_meta(0, a{j}, true);
            __rattle_meta(1, a{k}, false);
            sol::store_u32({CPI_DATA:#x}, 2);
            sol::store_u64({:#x}, rent{k} - have{k});
            c{k} = __rattle_system(a{sys}, 2, 12, 0);
        }}
        if c{k} == 0 {{
            __rattle_meta(0, a{k}, true);
            sol::store_u32({CPI_DATA:#x}, 8);
            sol::store_u64({:#x}, space{k});
            c{k} = __rattle_system(a{sys}, 1, 12, {signers});
        }}
        if c{k} == 0 {{
            __rattle_meta(0, a{k}, true);
            sol::store_u32({CPI_DATA:#x}, 1);
{}            c{k} = __rattle_system(a{sys}, 1, 36, {signers});
        }}
    }}
    __rattle_cpi_clear();
    if c{k} != 0 {{
        sol::log(\"{who}: the system program didn't create it\");
        return c{k};
    }}
",
                CPI_DATA + 4,
                CPI_DATA + 12,
                owner(CPI_DATA + 20),
                CPI_DATA + 4,
                CPI_DATA + 4,
                owner(CPI_DATA + 4).replace("        sol::", "            sol::"),
            ));
        }
    }
    s.push_str(&second);
    for (k, f) in fields.iter().enumerate() {
        let at = |field: &str| slots.iter().find(|s| s.0 == field).unwrap().2;
        if f.data.is_some() {
            s.push_str(&format!("    sol::store_u64({STRUCT_AT:#x} + {}, a{k} + 96);\n", at(&f.name)));
            s.push_str(&format!("    sol::store_u64({STRUCT_AT:#x} + {}, a{k});\n", at(&format!("{}_info", f.name))));
        } else {
            s.push_str(&format!("    sol::store_u64({STRUCT_AT:#x} + {}, a{k});\n", at(&f.name)));
        }
    }
    // Every check has passed: an `#[init]` account becomes a `T`. (If the
    // instruction then fails, the runtime undoes this.)
    for (k, f) in fields.iter().enumerate().filter(|(_, f)| f.init) {
        let d = f.discriminator.or(f.data.as_deref().map(discriminator)).unwrap_or(0);
        s.push_str(&format!("    sol::store_u64(a{k} + 88, {d:#x});\n"));
    }
    // `#[has_one]` and `#[constraint]`, on the loaded struct. A failed one
    // returns its error, or the default code if that error would read as
    // success (0) or as the struct's address (2^32 and up).
    let fail = |err: Option<&str>, code: u64| match err {
        None => format!("        return {code};\n"),
        Some(e) => format!("        let e: u64 = {e};\n        if e == 0 || e > 0xffff_ffff {{\n            return {code};\n        }}\n        return e;\n"),
    };
    let mut checks = String::new();
    for (k, f) in fields.iter().enumerate() {
        let who = format!("account `{}` ({k})", f.name);
        for (field, err) in &f.has_one {
            let j = index(field, "`#[has_one(..)]`")?;
            if f.data.is_none() || j == k {
                return Err(Error::at(f.pos, format!("`{}`: `#[has_one({field})]` is for an `Account<T>` whose `T` has a field `{field}` holding another account's key", f.name)));
            }
            let key = if fields[j].data.is_some() { format!("s.{field}_info.key.as_ptr()") } else { format!("s.{field}.key.as_ptr()") };
            let words = (0..4).map(|i| format!("sol::load_u64(h{k}_{j} + {}) != sol::load_u64(k{k}_{j} + {})", 8 * i, 8 * i)).collect::<Vec<_>>().join(" || ");
            if f.init {
                return Err(Error::at(f.pos, format!("`{}`: `#[has_one({field})]` on an `#[init]` account would check data not written yet", f.name)));
            }
            checks.push_str(&format!(
                "    let h{k}_{j}: u64 = s.{}.{field}.as_ptr();\n    let k{k}_{j}: u64 = {key};\n    if {words} {{\n        sol::log(\"{who}: its `{field}` isn't account `{field}`\");\n{}    }}\n",
                f.name,
                fail(err.as_deref(), 2017)
            ));
        }
        for (expr, err) in &f.constraints {
            checks.push_str(&format!(
                "    if !({expr}) {{\n        sol::log(\"{who}: a constraint doesn't hold\");\n{}    }}\n",
                fail(err.as_deref(), 2018)
            ));
        }
    }
    if !checks.is_empty() {
        s.push_str(&format!("    let checked = {name}__check({name}::at({STRUCT_AT:#x}));\n    if checked != 0 {{\n        return checked;\n    }}\n"));
    }
    s.push_str(&format!("    {STRUCT_AT:#x}\n}}\n\n"));
    // Seeds from instruction arguments need the dispatcher, which knows
    // where they are.
    let guard = if !args.is_empty() {
        format!("    sol::log(\"{name}: its seeds use instruction arguments; load it through an #[instruction]\");\n    sol::abort();\n")
    } else if fields.iter().any(|f| f.payer.is_some()) {
        format!("    sol::log(\"{name}: it creates accounts; load it through an #[instruction]\");\n    sol::abort();\n")
    } else {
        String::new()
    };
    if !checks.is_empty() {
        // Each account by its name, for the conditions.
        let names: String = slots.iter().map(|(n, _, _)| format!("    let {n} = s.{n};\n")).collect();
        s.push_str(&format!("{vis}fn {name}__check(s: &mut {name}) -> u64 {{\n{names}    let program_id = s.program_id;\n{checks}    0\n}}\n\n"));
    }
    // After the instruction succeeds: what a smaller account no longer
    // needs for rent goes back to the payer (here, after any calls the
    // instruction made, which a balance moved before would upset), then
    // the accounts it closes.
    s.push_str(&format!("{vis}fn {name}__finish() -> u64 {{\n"));
    for (k, f) in fields.iter().enumerate() {
        let Some((space, payer, _)) = &f.realloc else { continue };
        let j = index(payer, "`#[realloc(payer = ..)]`")?;
        s.push_str(&format!(
            "    let r{k} = sol::load_u64({WALK_TABLE:#x} + {});
    let p{k} = sol::load_u64({WALK_TABLE:#x} + {});
    let was{k} = sol::load_u32(r{k} + 4) as u64;
    let now{k} = sol::load_u64(r{k} + 80);
    if now{k} < was{k} && now{k} == {space} {{
        let keep{k} = sol::rent_minimum(now{k});
        let have{k} = sol::load_u64(r{k} + 72);
        let mut back{k} = sol::rent_minimum(was{k}) - keep{k};
        if have{k} < keep{k} + back{k} {{
            back{k} = 0;
            if have{k} > keep{k} {{
                back{k} = have{k} - keep{k};
            }}
        }}
        sol::store_u64(r{k} + 72, have{k} - back{k});
        sol::store_u64(p{k} + 72, sol::load_u64(p{k} + 72) + back{k});
    }}
",
            16 + 8 * k,
            16 + 8 * j,
        ));
    }
    for (k, f) in fields.iter().enumerate() {
        let Some(to) = &f.close else { continue };
        let j = index(to, "`#[close(to = ..)]`")?;
        if fields[j].close.is_some() && j != k {
            return Err(Error::at(f.pos, format!("`{}`: its lamports go to `{to}`, which is closed too", f.name)).help("send them to an account that stays open"));
        }
        if j == k || !fields[j].writable || f.data.is_none() || !f.writable || f.init {
            return Err(Error::at(f.pos, format!("`{}`: `#[close(to = ..)]` is for a `#[writable]` `Account<T>` that isn't `#[init]`, its lamports going to another `#[writable]` account", f.name)));
        }
        let who = format!("account `{}` ({k})", f.name);
        s.push_str(&format!(
            "    let c{k} = sol::load_u64({WALK_TABLE:#x} + {});
    let d{k} = sol::load_u64({WALK_TABLE:#x} + {});
    if c{k} == d{k} || !({}) {{
        sol::log(\"{who}: can't close into itself\");
        return 2016;
    }}
    sol::store_u64(d{k} + 72, sol::load_u64(d{k} + 72) + sol::load_u64(c{k} + 72));
    sol::store_u64(c{k} + 72, 0);
    let n{k} = sol::load_u64(c{k} + 80);
    let mut z{k}: u64 = 0;
    while z{k} + 8 <= n{k} {{
        sol::store_u64(c{k} + 88 + z{k}, 0);
        z{k} = z{k} + 8;
    }}
    while z{k} < n{k} {{
        sol::store_u8(c{k} + 88 + z{k}, 0);
        z{k} = z{k} + 1;
    }}
    sol::store_u64(c{k} + 80, 0);
    sol::store_u64(c{k} + 40, 0);
    sol::store_u64(c{k} + 48, 0);
    sol::store_u64(c{k} + 56, 0);
    sol::store_u64(c{k} + 64, 0);
",
            16 + 8 * k,
            16 + 8 * j,
            same_key(&format!("c{k} + 8"), &format!("d{k} + 8")),
        ));
    }
    s.push_str("    0\n}\n\n");
    s.push_str(&format!(
        "{vis}fn {name}__load(input: u64) -> &mut {name} {{
{guard}    __rattle_walk(input);
    let r = {name}__try_load();
    if r < 0x1_0000_0000 {{
        sol::log(\"{name}: the accounts failed their checks\");
        sol::abort();
    }}
    {name}::at(r)
}}
"
    ));
    Ok(s)
}

/// Where the dispatcher copies a struct argument whose `#[repr(C)]` layout
/// has padding (the instruction data has none): the 1 KiB below the event
/// buffer.
pub const ARG_COPY: u64 = EVENT_AT - 1024;
pub const ARG_COPY_MAX: u64 = 1024;

/// Writes the Rattle that decodes the instruction's arguments, Borsh-style,
/// from `at` up to `end`, each into `v{i}`; any shortfall, malformed byte
/// or invalid UTF-8 logs and returns 101.
/// The start of the name of a padded argument's copy in the dispatcher's
/// frame: `__stacked_<argument>_<n>`.
pub const STACKED: &str = "__stacked_";

struct Decoder<'a> {
    ins: &'a str,
    structs: &'a [crate::ast::StructDef],
    out: String,
    /// Fresh names.
    n: usize,
    /// Bytes of `ARG_COPY` used.
    copy: u64,
    /// The struct values padded arguments are copied into, declared where
    /// they last until the instruction returns.
    prelude: String,
    /// The argument being decoded, which names its copy.
    arg: String,
    utf8: bool,
    pos: Pos,
}

impl Decoder<'_> {
    fn fail(&mut self, indent: &str, what: &str) {
        self.out.push_str(&format!("{indent}    sol::log(\"{}: {what}\");\n{indent}    return 101;\n", self.ins));
    }

    /// Ensures `n` (an expression) more bytes are there.
    fn need(&mut self, indent: &str, n: &str) {
        self.out.push_str(&format!("{indent}if end - at < {n} {{\n"));
        self.fail(indent, "the instruction data is too short");
        self.out.push_str(&format!("{indent}}}\n"));
    }

    fn fresh(&mut self) -> String {
        self.n += 1;
        format!("d{}", self.n)
    }

    fn strukt(&self, name: &str) -> Result<&crate::ast::StructDef, Error> {
        self.structs.iter().find(|s| s.name == name).ok_or_else(|| {
            Error::at(self.pos, format!("`{}`: an argument's struct `{name}` must be declared at the top level of the root file", self.ins))
        })
    }

    /// The bytes a struct takes in the instruction data: its fields packed.
    fn packed_size(&self, name: &str) -> Result<u64, Error> {
        let s = self.strukt(name)?;
        let mut n = 0;
        for f in &s.fields {
            if matches!(f.ty, crate::ast::FieldTy::Scalar(Type::Struct(..))) {
                return Err(Error::at(self.pos, format!("`{}`: `{name}.{}` is a reference, which an argument can't hold", self.ins, f.name)));
            }
            if matches!(f.ty, crate::ast::FieldTy::List(..)) || f.ty.held_struct().is_some() {
                return Err(Error::at(self.pos, format!("`{}`: `{name}.{}` is a `{}`, which an argument can't hold", self.ins, f.name, f.ty.written()))
                    .help("an argument struct holds integers, `bool`s, `Pubkey`s and arrays of them; pass a `Vec` or more arguments instead"));
            }
            n += f.ty.size();
        }
        Ok(n)
    }

    /// Whether the struct's own layout is its packed one.
    fn unpadded(&self, name: &str) -> Result<bool, Error> {
        Ok(self.strukt(name)?.layout().size == self.packed_size(name)?)
    }

    /// The size of a `Vec` element.
    fn elem_size(&self, s: &ArgShape) -> Result<u64, Error> {
        Ok(match s {
            ArgShape::Int(Type::Bool) => 1,
            ArgShape::Int(t) => t.bits() as u64 / 8,
            ArgShape::Pubkey => 32,
            ArgShape::Struct(n) => {
                if !self.unpadded(n)? {
                    return Err(Error::at(self.pos, format!("`{}`: a `Vec<{n}>` needs `{n}` without padding", self.ins))
                        .help(format!("declare `{n}` `#[repr(C, packed)]`, or order its fields so none needs padding")));
                }
                let size = self.packed_size(n)?;
                if size == 0 {
                    // Its count could be anything at no cost in bytes, and
                    // Borsh refuses such vectors.
                    return Err(Error::at(self.pos, format!("`{}`: `{n}` has no fields, so a `Vec<{n}>` would have no size", self.ins)));
                }
                size
            }
            _ => return Err(Error::at(self.pos, format!("`{}`: a `Vec`'s elements have a fixed size", self.ins))),
        })
    }

    /// Checks the `bool`s of a struct at `base` (an expression): each byte
    /// 0 or 1.
    fn check_bools(&mut self, indent: &str, name: &str, base: &str) -> Result<(), Error> {
        let s = self.strukt(name)?.clone();
        let mut off = 0;
        for f in &s.fields {
            match f.ty {
                crate::ast::FieldTy::Scalar(Type::Bool) => {
                    self.out.push_str(&format!("{indent}if sol::load_u8({base} + {off}) > 1 {{\n"));
                    self.fail(indent, &format!("`{}` must be 0 or 1", f.name));
                    self.out.push_str(&format!("{indent}}}\n"));
                }
                crate::ast::FieldTy::Array(Type::Bool, n) => {
                    let k = self.fresh();
                    self.out.push_str(&format!("{indent}let mut {k} = 0u64;\n{indent}while {k} < {n} {{\n{indent}    if sol::load_u8({base} + {off} + {k}) > 1 {{\n"));
                    self.fail(&format!("{indent}    "), &format!("`{}` must be 0 or 1", f.name));
                    self.out.push_str(&format!("{indent}    }}\n{indent}    {k} += 1;\n{indent}}}\n"));
                }
                _ => {}
            }
            off += f.ty.size();
        }
        Ok(())
    }

    /// Decodes one value of `shape` (Rust type `ty`) at `at` into a new
    /// `let` named `var`, and moves `at` past it.
    fn value(&mut self, indent: &str, shape: &ArgShape, ty: Type, var: &str) -> Result<(), Error> {
        let o = indent;
        match shape {
            ArgShape::Int(t) => {
                let size = if *t == Type::Bool { 1 } else { t.bits() as u64 / 8 };
                self.need(o, &size.to_string());
                let load = format!("sol::load_u{}(at)", if *t == Type::Bool { 8 } else { t.bits() });
                if *t == Type::Bool {
                    self.out.push_str(&format!("{o}if {load} > 1 {{\n"));
                    self.fail(o, "a `bool` must be 0 or 1");
                    self.out.push_str(&format!("{o}}}\n{o}let {var} = {load} == 1;\n"));
                } else if t.is_signed() {
                    self.out.push_str(&format!("{o}let {var} = {load} as {};\n", t.name()));
                } else {
                    self.out.push_str(&format!("{o}let {var} = {load};\n"));
                }
                self.out.push_str(&format!("{o}at = at + {size};\n"));
            }
            ArgShape::Pubkey | ArgShape::ByteArray(_) => {
                let n = if let ArgShape::ByteArray(n) = shape { *n } else { 32 };
                self.need(o, &n.to_string());
                self.out.push_str(&format!("{o}let {var} = u8::slice_at(at, {n});\n{o}at = at + {n};\n"));
            }
            ArgShape::Bytes | ArgShape::Str => {
                let n = self.fresh();
                self.need(o, "4");
                self.out.push_str(&format!("{o}let {n} = sol::load_u32(at) as u64;\n{o}at = at + 4;\n"));
                self.need(o, &n);
                if *shape == ArgShape::Str {
                    self.utf8 = true;
                    self.out.push_str(&format!("{o}if !__rattle_utf8(at, {n}) {{\n"));
                    self.fail(o, "a string must be UTF-8");
                    self.out.push_str(&format!("{o}}}\n{o}let {var} = sol::__str_unchecked(u8::slice_at(at, {n}));\n"));
                } else {
                    self.out.push_str(&format!("{o}let {var} = u8::slice_at(at, {n});\n"));
                }
                self.out.push_str(&format!("{o}at = at + {n};\n"));
            }
            ArgShape::Option(inner) => {
                let Type::Option(it) = ty else { unreachable!() };
                let (flag, w) = (self.fresh(), self.fresh());
                self.need(o, "1");
                self.out.push_str(&format!("{o}let {flag} = sol::load_u8(at);\n{o}at = at + 1;\n{o}if {flag} > 1 {{\n"));
                self.fail(o, "an `Option` must start with 0 or 1");
                self.out.push_str(&format!("{o}}}\n{o}let mut {var}: {} = None;\n{o}if {flag} == 1 {{\n", type_text(ty)));
                self.value(&format!("{o}    "), inner, *it, &w)?;
                self.out.push_str(&format!("{o}    {var} = Some({w});\n{o}}}\n"));
            }
            ArgShape::Struct(name) => {
                let size = self.packed_size(name)?;
                self.need(o, &size.to_string());
                self.check_bools(o, name, "at")?;
                if self.unpadded(name)? {
                    self.out.push_str(&format!("{o}let {var} = {name}::at(at);\n"));
                } else if self.strukt(name)?.layout().size <= 256 {
                    // Copy it, field by field, into its own layout: a struct
                    // value in the dispatcher's frame, which no address the
                    // program can write names (audit L1).
                    let layout = self.strukt(name)?.layout();
                    // Named for its argument (`STACKED`), for the error a
                    // full frame gives.
                    let n = self.fresh();
                    let (c, r, d) = (format!("{STACKED}{}_{n}", self.arg), self.fresh(), self.fresh());
                    self.prelude.push_str(&format!("        let mut {c}: {name} = {name}::zeroed();\n"));
                    self.out.push_str(&format!("{o}let {r}: &mut {name} = &mut {c};\n{o}let {d} = {r} as u64;\n"));
                    let mut from = 0;
                    for (_, coff, ft) in &layout.fields {
                        let n = ft.size();
                        match n {
                            1 | 2 | 4 | 8 | 16 if !matches!(ft, crate::ast::FieldTy::Bytes(_) | crate::ast::FieldTy::Array(..)) => {
                                let w = n * 8;
                                self.out.push_str(&format!("{o}sol::store_u{w}({d} + {coff}, sol::load_u{w}(at + {from}));\n"));
                            }
                            _ => self.out.push_str(&format!("{o}sol::memcpy({d} + {coff}, at + {from}, {n});\n")),
                        }
                        from += n;
                    }
                    self.out.push_str(&format!("{o}let {var} = {r};\n"));
                } else {
                    // Past what a value can be: the heap, below the events.
                    let s = self.strukt(name)?.clone();
                    let layout = s.layout();
                    let dst = ARG_COPY + self.copy;
                    self.copy += layout.size.div_ceil(8) * 8;
                    if self.copy > ARG_COPY_MAX {
                        return Err(Error::at(self.pos, format!("`{}`: its struct arguments with padding take more than {ARG_COPY_MAX} bytes", self.ins))
                            .help("declare them `#[repr(C, packed)]`, or order their fields so none needs padding"));
                    }
                    let mut from = 0;
                    for (_, coff, ft) in &layout.fields {
                        let n = ft.size();
                        let to = dst + coff;
                        match n {
                            1 | 2 | 4 | 8 | 16 if !matches!(ft, crate::ast::FieldTy::Bytes(_) | crate::ast::FieldTy::Array(..)) => {
                                let w = n * 8;
                                self.out.push_str(&format!("{o}sol::store_u{w}({to:#x}, sol::load_u{w}(at + {from}));\n"));
                            }
                            _ => self.out.push_str(&format!("{o}sol::memcpy({to:#x}, at + {from}, {n});\n")),
                        }
                        from += n;
                    }
                    self.out.push_str(&format!("{o}let {var} = {name}::at({dst:#x});\n"));
                }
                self.out.push_str(&format!("{o}at = at + {size};\n"));
            }
            ArgShape::Vec(inner) => {
                let size = self.elem_size(inner)?;
                let n = self.fresh();
                self.need(o, "4");
                self.out.push_str(&format!("{o}let {n} = sol::load_u32(at) as u64;\n{o}at = at + 4;\n"));
                // n * size can't overflow: n is below 2^32, size below 2^14.
                self.need(o, &format!("{n} * {size}"));
                let elem = match inner.as_ref() {
                    ArgShape::Int(t) => t.name().to_string(),
                    ArgShape::Pubkey => "Pubkey".to_string(),
                    ArgShape::Struct(s) => s.clone(),
                    _ => unreachable!(),
                };
                match inner.as_ref() {
                    ArgShape::Int(Type::Bool) => {
                        let k = self.fresh();
                        self.out.push_str(&format!("{o}let mut {k} = 0u64;\n{o}while {k} < {n} {{\n{o}    if sol::load_u8(at + {k}) > 1 {{\n"));
                        self.fail(&format!("{o}    "), "a `bool` must be 0 or 1");
                        self.out.push_str(&format!("{o}    }}\n{o}    {k} += 1;\n{o}}}\n"));
                    }
                    ArgShape::Struct(s) if self.has_bools(s)? => {
                        let k = self.fresh();
                        self.out.push_str(&format!("{o}let mut {k} = 0u64;\n{o}while {k} < {n} {{\n"));
                        let s = s.clone();
                        self.check_bools(&format!("{o}    "), &s, &format!("at + {k} * {size}"))?;
                        self.out.push_str(&format!("{o}    {k} += 1;\n{o}}}\n"));
                    }
                    _ => {}
                }
                self.out.push_str(&format!("{o}let {var} = {elem}::slice_at(at, {n});\n{o}at = at + {n} * {size};\n"));
            }
            ArgShape::Other => {
                return Err(Error::at(self.pos, format!("`{}`: an instruction's argument can't be a `{}`", self.ins, ty.name())));
            }
        }
        Ok(())
    }

    fn has_bools(&self, name: &str) -> Result<bool, Error> {
        Ok(self.strukt(name)?.fields.iter().any(|f| matches!(f.ty, crate::ast::FieldTy::Scalar(Type::Bool) | crate::ast::FieldTy::Array(Type::Bool, _))))
    }
}

/// A type as Rattle source writes it.
fn type_text(t: Type) -> String {
    match t {
        Type::Option(i) => format!("Option<{}>", type_text(*i)),
        Type::Struct(s, false) => format!("&{s}"),
        Type::Slice(Type::Bytes) => "&[Pubkey]".into(),
        Type::Slice(Type::Struct(s, _)) => format!("&[{s}]"),
        t => t.name().to_string(),
    }
}

/// The UTF-8 check the dispatcher runs on a `&str` argument: Rust's
/// definition (no overlong forms, no surrogates, nothing past U+10FFFF).
const UTF8_CHECK: &str = "
fn __rattle_utf8(p: u64, n: u64) -> bool {
    let mut i = 0u64;
    while i < n {
        let b = sol::load_u8(p + i) as u64;
        if b < 0x80 {
            i += 1;
            continue;
        }
        let mut need = 0u64;
        let mut lo = 0x80u64;
        let mut hi = 0xbfu64;
        if b >= 0xc2 && b <= 0xdf {
            need = 1;
        } else if b == 0xe0 {
            need = 2;
            lo = 0xa0;
        } else if b >= 0xe1 && b <= 0xec {
            need = 2;
        } else if b == 0xed {
            need = 2;
            hi = 0x9f;
        } else if b == 0xee || b == 0xef {
            need = 2;
        } else if b == 0xf0 {
            need = 3;
            lo = 0x90;
        } else if b >= 0xf1 && b <= 0xf3 {
            need = 3;
        } else if b == 0xf4 {
            need = 3;
            hi = 0x8f;
        } else {
            return false;
        }
        if n - i <= need {
            return false;
        }
        let mut k = 1u64;
        while k <= need {
            let c = sol::load_u8(p + i + k) as u64;
            if c < lo || c > hi {
                return false;
            }
            lo = 0x80;
            hi = 0xbf;
            k += 1;
        }
        i += need + 1;
    }
    true
}
";

/// The size of an argument in the instruction data, and Rattle that reads
/// one at `at`.
#[allow(dead_code)]
fn arg(t: Type, at: &str) -> Option<(u64, String)> {
    Some(match t {
        Type::U8 => (1, format!("sol::load_u8({at})")),
        Type::U16 => (2, format!("sol::load_u16({at})")),
        Type::U32 => (4, format!("sol::load_u32({at})")),
        Type::U64 => (8, format!("sol::load_u64({at})")),
        Type::U128 => (16, format!("sol::load_u128({at})")),
        Type::Bool => (1, format!("sol::load_u8({at}) == 1")),
        Type::I8 => (1, format!("sol::load_u8({at}) as i8")),
        Type::I16 => (2, format!("sol::load_u16({at}) as i16")),
        Type::I32 => (4, format!("sol::load_u32({at}) as i32")),
        Type::I64 => (8, format!("sol::load_u64({at}) as i64")),
        Type::I128 => (16, format!("sol::load_u128({at}) as i128")),
        // A `Pubkey`: the 32 bytes in the instruction data, as a `&[u8]`.
        Type::Bytes => (32, format!("__RattleKey::at({at}).key")),
        _ => return None,
    })
}

/// The entry point that dispatches to the `#[instruction(N)]` functions.
pub fn dispatcher(instrs: &[Instr], errors: &[(String, u64)], structs: &[crate::ast::StructDef]) -> Result<String, Error> {
    for (i, a) in instrs.iter().enumerate() {
        if let Some(b) = instrs[..i].iter().find(|b| b.tag == a.tag) {
            return Err(Error::at(a.pos, format!("`{}` and `{}` are both instruction {}", b.name, a.name, a.tag)));
        }
    }
    let mut s = String::from(
        "/// Set when some `#[accounts]` struct's seeds use instruction
/// arguments: the dispatcher then lists them at `ARG_DIR`.
const __RATTLE_ARG_SEEDS: u64 = 0;

#[repr(C)]
struct __RattleKey {
    key: [u8; 32],
}

#[entrypoint]
fn entrypoint(input: u64) -> u64 {
    let ix = __rattle_walk(input);
    let len = sol::load_u64(ix);
    let data = ix + 8;
    if len == 0 {
        sol::log(\"no instruction: the data is empty\");
        return 101;
    }
    let tag = sol::load_u8(data);
    let mut r: u64 = 0;
    let mut found = false;
",
    );
    let mut utf8 = false;
    for ins in instrs {
        let mut d = Decoder { ins: &ins.name, structs, out: String::new(), n: 0, copy: 0, prelude: String::new(), arg: String::new(), utf8: false, pos: ins.pos };
        let ind = "        ";
        d.out.push_str(&format!("{ind}let end = data + len;\n{ind}let mut at = data + 1;\n"));
        let mut reads = Vec::new();
        let mut seeds: Vec<(String, String, String)> = Vec::new();
        for (i, ((pname, t), shape)) in ins.args.iter().zip(&ins.shapes).enumerate() {
            let var = format!("v{i}");
            let start = format!("p{i}");
            d.out.push_str(&format!("{ind}let {start} = at;\n"));
            d.arg = pname.clone();
            d.value(ind, shape, *t, &var)?;
            // Where a seed finds the argument: its bytes, without a length.
            let place = match shape {
                ArgShape::Int(t) => Some((start.clone(), (if *t == Type::Bool { 1 } else { t.bits() / 8 }).to_string())),
                ArgShape::Pubkey | ArgShape::ByteArray(_) | ArgShape::Bytes | ArgShape::Str => Some((format!("{var}.as_ptr()"), format!("{var}.len()"))),
                _ => None,
            };
            if let Some((ptr, n)) = place {
                seeds.push((pname.clone(), ptr, n));
            }
            reads.push(var);
        }
        d.out.push_str(&format!("{ind}if at != end {{\n"));
        d.fail(ind, "the instruction data is longer than its arguments");
        d.out.push_str(&format!("{ind}}}\n"));
        utf8 |= d.utf8;
        let mut checks = d.prelude + &d.out;
        // The arguments, by name, for seeds that use them (`check` makes
        // sure each one a struct's seeds use is listed).
        let listed: Vec<&(String, String, String)> = seeds.iter().take(MAX_ARG_SEEDS as usize).collect();
        checks.push_str(&format!("        if __RATTLE_ARG_SEEDS != 0 {{\n            sol::store_u64({ARG_DIR:#x}, {});\n", listed.len()));
        for (j, (pname, ptr, n)) in listed.iter().enumerate() {
            let at = ARG_DIR + 8 + 24 * j as u64;
            checks.push_str(&format!(
                "            sol::store_u64({at:#x}, {:#x});\n            sol::store_u64({:#x}, {ptr});\n            sol::store_u64({:#x}, {n});\n",
                arg_hash(pname),
                at + 8,
                at + 16
            ));
        }
        checks.push_str("        }\n");
        let call_args = if reads.is_empty() { String::new() } else { format!(", {}", reads.join(", ")) };
        s.push_str(&format!(
            "    if tag == {} {{
        found = true;
{checks}        let a = {}__try_load();
        if a < 0x1_0000_0000 {{
            r = a;
        }} else {{
            r = {}({}::at(a){call_args});
            if r == 0 {{
                r = {}__finish();
            }}
        }}
    }}
",
            ins.tag,
            ins.accounts,
            ins.name,
            ins.accounts,
            ins.accounts,
        ));
    }
    s.push_str("    if !found {\n        sol::log(\"unknown instruction\");\n        sol::log_u64(tag as u64, 0, 0, 0, 0);\n        return 100;\n    }\n");
    // An error an `#[error]` enum names is logged by name.
    for (name, code) in errors {
        s.push_str(&format!("    if r == {code} {{\n        sol::log(\"error: {name}\");\n    }}\n"));
    }
    s.push_str("    r\n}\n");
    if utf8 {
        s.push_str(UTF8_CHECK);
    }
    Ok(s)
}

/// An argument's type in the IDL.
fn arg_json(shape: &ArgShape) -> String {
    match shape {
        ArgShape::Int(t) => json_str(t.name()),
        ArgShape::Pubkey => json_str("pubkey"),
        ArgShape::ByteArray(n) => format!("{{ \"bytes\": {n} }}"),
        ArgShape::Bytes => json_str("bytes"),
        ArgShape::Str => json_str("string"),
        ArgShape::Option(i) => format!("{{ \"option\": {} }}", arg_json(i)),
        ArgShape::Vec(i) => format!("{{ \"vec\": {} }}", arg_json(i)),
        ArgShape::Struct(s) => format!("{{ \"defined\": {} }}", json_str(s)),
        ArgShape::Other => json_str("unknown"),
    }
}

fn collect_arg_structs(shape: &ArgShape, out: &mut Vec<String>) {
    match shape {
        ArgShape::Struct(s) if !out.contains(s) => out.push(s.clone()),
        ArgShape::Option(i) | ArgShape::Vec(i) => collect_arg_structs(i, out),
        _ => {}
    }
}

/// A JSON string literal.
fn json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A field or argument type as docs/IDL.md writes it.
fn json_type(t: crate::ast::FieldTy) -> String {
    use crate::ast::FieldTy;
    match t {
        FieldTy::Bytes(n) => format!("{{ \"bytes\": {n} }}"),
        FieldTy::Array(t, n) => format!("{{ \"array\": [{}, {n}] }}", json_str(t.name())),
        FieldTy::Scalar(Type::Struct(s, _)) => format!("{{ \"ref\": {} }}", json_str(s.rsplit("::").next().unwrap_or(s))),
        FieldTy::Scalar(t) => json_str(t.name()),
        FieldTy::Keys(n) => format!("{{ \"array\": [\"pubkey\", {n}] }}"),
        FieldTy::Structs(t, n, ..) => format!("{{ \"array\": [{}, {n}] }}", element_json(t)),
        FieldTy::Embed(t, ..) => element_json(t),
        FieldTy::List(t, n, ..) => format!("{{ \"list\": [{}, {n}] }}", element_json(t)),
    }
}

/// What a struct holds in place, an array's or a list's element, as the
/// IDL writes it: `"u64"`, `"pubkey"`, `{ "defined": "S" }`.
fn element_json(t: Type) -> String {
    match t {
        // By its path: two structs of one name in different modules are
        // different types with different layouts.
        Type::Struct(s, _) => format!("{{ \"defined\": {} }}", json_str(s)),
        Type::Bytes => "\"pubkey\"".to_string(),
        t => json_str(t.name()),
    }
}

/// The struct an `Account<T>` field's `T` resolves to, by its path from the
/// root: the type of the field in the struct generated for `st`.
pub fn data_type(program: &crate::ast::Program, st: &AccStruct, f: &AccField) -> Option<String> {
    program.items.iter().find_map(|i| match i {
        crate::ast::Item::Struct(s) if s.name == st.name => s.fields.iter().find(|x| x.name == f.name).and_then(|x| match x.ty {
            crate::ast::FieldTy::Scalar(Type::Struct(full, _)) => Some(full.to_string()),
            _ => None,
        }),
        _ => None,
    })
}

/// An instruction's `#[accounts]` struct: the one its first parameter's
/// type resolves to, by its path from the root.
pub fn instruction_struct<'a>(program: &'a crate::ast::Program, ins: &Instr) -> Option<&'a AccStruct> {
    let f = program.items.iter().find_map(|i| match i {
        crate::ast::Item::Fn(f) if f.name == ins.name => Some(f),
        _ => None,
    })?;
    let Type::Struct(full, _) = f.params.first()?.ty else { return None };
    program.interface.structs.iter().find(|s| s.name == full)
}

/// A declaration alone never loads an account. In a program with a custom
/// entry point, follow resolved calls so an unused helper does not count.
/// This is a call graph check, not a claim about every branch at runtime.
pub(crate) fn check_loading(program: &crate::ast::Program, warnings: &mut Vec<Error>) -> Result<(), Error> {
    use crate::ast::{ExprKind, Item};
    use std::collections::{HashMap, HashSet};

    let iface = &program.interface;
    let mut loaded = HashSet::new();
    for ins in &iface.instructions {
        let st = instruction_struct(program, ins).ok_or_else(|| {
            Error::at(ins.pos, format!("`{}` needs an `#[accounts]` struct as its first parameter", ins.name))
        })?;
        loaded.insert(st.name.as_str());
    }
    if iface.structs.is_empty() || loaded.len() == iface.structs.len() {
        return Ok(());
    }
    if iface.instructions.is_empty() {
        let mut functions = HashMap::new();
        let mut entry = "entrypoint";
        for item in &program.items {
            if let Item::Fn(f) = item {
                if f.attrs.iter().any(|attr| attr == "entrypoint") {
                    entry = &f.name;
                }
                functions.insert(f.name.as_str(), f);
            }
        }
        let mut pending = vec![entry];
        let mut seen = HashSet::new();
        while let Some(name) = pending.pop() {
            if !seen.insert(name) {
                continue;
            }
            let Some(f) = functions.get(name) else { continue };
            if let Some(group) = name.strip_suffix("__load") {
                loaded.insert(group);
            }
            crate::codegen::visit_block(&f.body, &mut |expr| {
                if let ExprKind::Call(path, _) = &expr.kind {
                    if let [callee] = path.as_slice() {
                        if let Some(next) = functions.get(callee.as_str()) {
                            pending.push(&next.name);
                        }
                    }
                }
            });
        }
    }
    for st in &iface.structs {
        if !loaded.contains(st.name.as_str()) {
            let pos = program.items.iter().find_map(|item| match item {
                Item::Struct(s) if s.name == st.name => Some(s.pos),
                _ => None,
            }).unwrap_or_default();
            let help = if iface.instructions.is_empty() {
                format!("call `{}::load(input)` from the entry point or use `#[instruction(N)]`", st.name)
            } else {
                format!("use `&{}` as the first parameter of an `#[instruction(N)]` handler", st.name)
            };
            warnings.push(Error::at(pos, format!("`#[accounts]` struct `{}` is never loaded, so its checks do not run", st.name)).help(help));
        } else if iface.instructions.is_empty() {
            // The dispatcher supplies argument seeds and runs __finish on
            // success. The manual loader has neither of these steps.
            for field in &st.fields {
                let feature = if field.close.is_some() {
                    "#[close]"
                } else if field.realloc.is_some() {
                    "#[realloc]"
                } else if field.payer.is_some() {
                    "#[init(payer = ..)]"
                } else if field.seeds.iter().flatten().any(|s| matches!(s, Seed::Arg(_))) {
                    "#[seeds(..)] with instruction arguments"
                } else {
                    continue;
                };
                return Err(Error::at(field.pos, format!("`{}` uses {feature}, which needs `#[instruction(N)]` dispatch", field.name)));
            }
        }
    }
    Ok(())
}

/// The value of a resolved `space`: a number, a constant, `T::SIZE`, and
/// `+`, `-`, `*` of them.
fn space_value(program: &crate::ast::Program, e: &crate::ast::Expr, depth: u32) -> Option<u64> {
    use crate::ast::{BinOp, ExprKind, Item};
    if depth > 32 {
        return None;
    }
    match &e.kind {
        ExprKind::Int(v, _) => u64::try_from(*v).ok(),
        ExprKind::Path(p) if p.len() == 1 => program.items.iter().find_map(|i| match i {
            Item::Const(c) if c.name == p[0] => space_value(program, &c.value, depth + 1),
            _ => None,
        }),
        ExprKind::Path(p) if p.len() == 2 && p[1] == "SIZE" => program.items.iter().find_map(|i| match i {
            Item::Struct(s) if s.name == p[0] => Some(s.layout().size),
            _ => None,
        }),
        ExprKind::Binary(op, l, r) => {
            let (a, b) = (space_value(program, l, depth + 1)?, space_value(program, r, depth + 1)?);
            match op {
                BinOp::Add => a.checked_add(b),
                BinOp::Sub => a.checked_sub(b),
                BinOp::Mul => a.checked_mul(b),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The `space` of field `k` of `st` (`#[init(payer)]` or `#[realloc]`),
/// and `8 + T::SIZE`, from the resolved `let` that loading has for it.
pub fn space_of(program: &crate::ast::Program, st: &AccStruct, k: usize) -> Option<Result<(u64, u64), Error>> {
    use crate::ast::{Item, Stmt};
    let f = &st.fields[k];
    let var = if f.payer.is_some() {
        format!("space{k}")
    } else if f.realloc.is_some() {
        format!("new{k}")
    } else {
        return None;
    };
    let load = format!("{}__try_load", st.name);
    let init = program.items.iter().find_map(|i| match i {
        Item::Fn(g) if g.name == load => g.body.stmts.iter().find_map(|s| match s {
            Stmt::Let { name, init, .. } if *name == var => Some(init.clone()),
            _ => None,
        }),
        _ => None,
    })?;
    let min = data_type(program, st, f).and_then(|t| {
        program.items.iter().find_map(|i| match i {
            Item::Struct(s) if s.name == t => Some(8 + s.layout().size),
            _ => None,
        })
    })?;
    Some(match space_value(program, &init, 0) {
        Some(v) => Ok((v, min)),
        None => Err(Error::at(f.pos, format!("`{}`: `space` is a number, a constant or `T::SIZE` arithmetic", f.name))),
    })
}

/// The checks of the interface that need the whole program, its modules
/// resolved.
pub fn check(program: &crate::ast::Program) -> Result<(), Error> {
    let iface = &program.interface;
    // With `#[instruction]`s the dispatcher loads the accounts; `S::load`
    // would load them again over the same memory.
    // Nor may the program call the loading's own parts, or make an
    // `#[accounts]` struct from an address (it would pass for checked
    // accounts).
    if !iface.instructions.is_empty() {
        let short = |s: &str| s.rsplit("::").next().unwrap_or(s).to_string();
        let accounts = |s: &str| iface.structs.iter().any(|st| st.name == s);
        let mut found: Option<(String, Pos)> = None;
        for item in &program.items {
            let crate::ast::Item::Fn(f) = item else { continue };
            // The generated functions: the dispatcher and the loading.
            if f.name.contains("__") || f.name == "entrypoint" {
                continue;
            }
            crate::codegen::visit_block(&f.body, &mut |e| {
                let crate::ast::ExprKind::Call(path, _) = &e.kind else { return };
                let Some(last) = path.last() else { return };
                let what = if let Some(s) = last.strip_suffix("__load").filter(|s| accounts(s)) {
                    format!("`{}::load` would load the accounts again over the ones the instructions get", short(s))
                } else if let Some(s) = last.strip_suffix("__try_load").filter(|s| accounts(s)) {
                    format!("`{}__try_load` is the instructions' own loading; calling it loads the accounts again", short(s))
                } else if last.ends_with("__rattle_walk") {
                    "`__rattle_walk` is the instructions' own loading; calling it walks the accounts again".to_string()
                } else if last == "at" && path.len() >= 2 && accounts(&path[..path.len() - 1].join("::")) {
                    format!("`{}::at`: an `#[accounts]` struct comes only from loading, with its checks", short(&path[path.len() - 2]))
                } else {
                    return;
                };
                if found.is_none() {
                    found = Some((what, e.pos));
                }
            });
        }
        if let Some((what, pos)) = found {
            return Err(Error::at(pos, what).help("an `#[instruction]` gets its accounts as its first parameter"));
        }
    }
    // A custom error, as the generated check resolved it, is a constant
    // whose value is a code of an `#[error]` enum, under the same variant
    // name (not a module or a plain enum that shadows one).
    {
        use crate::ast::{Block, ExprKind, Item, Stmt};
        fn lets(b: &Block, out: &mut Vec<(String, Pos)>) {
            for s in &b.stmts {
                match s {
                    Stmt::Let { name, init, pos, .. } if name == "e" => {
                        if let ExprKind::Path(p) = &init.kind {
                            out.push((p.join("::"), *pos));
                        }
                    }
                    Stmt::Expr(e) => {
                        if let ExprKind::If(_, then, _) = &e.kind {
                            lets(then, out);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut consts: Vec<(&str, u128)> = Vec::new();
        fn collect<'a>(items: &'a [Item], out: &mut Vec<(&'a str, u128)>) {
            for i in items {
                match i {
                    Item::Const(c) => {
                        if let ExprKind::Int(v, _) = c.value.kind {
                            out.push((&c.name, v));
                        }
                    }
                    Item::Mod(m) => collect(m.items.as_deref().unwrap_or(&[]), out),
                    _ => {}
                }
            }
        }
        collect(&program.items, &mut consts);
        for item in &program.items {
            let Item::Fn(f) = item else { continue };
            let Some(owner) = f.name.strip_suffix("__check") else { continue };
            let mut found = Vec::new();
            lets(&f.body, &mut found);
            for (full, _) in found {
                let mut parts = full.rsplit("::");
                let (variant, en) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                let value = consts.iter().find(|c| c.0 == full).map(|c| c.1);
                let ok = iface.error_enums.iter().any(|e| e == en)
                    && value.is_some_and(|v| iface.errors.iter().any(|e| e.0 == variant && e.1 as u128 == v));
                if !ok {
                    let st = iface.structs.iter().find(|s| s.name == owner || owner.ends_with(&format!("::{}", s.name)));
                    let pos = st
                        .and_then(|s| s.fields.iter().find(|f| f.has_one.iter().map(|h| &h.1).chain(f.constraints.iter().map(|c| &c.1)).flatten().any(|e| e.ends_with(variant))))
                        .map(|f| f.pos)
                        .unwrap_or(f.pos);
                    return Err(Error::at(pos, format!("`{full}` isn't a variant of an `#[error]` enum")));
                }
            }
        }
    }
    // `#[has_one(f)]`: `f` is 32 bytes. A custom error is an `#[error]`
    // enum's variant.
    for st in &iface.structs {
        for f in &st.fields {
            for err in f.has_one.iter().map(|h| &h.1).chain(f.constraints.iter().map(|c| &c.1)).flatten() {
                let mut parts = err.rsplit("::");
                let (variant, en) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                if !iface.error_enums.iter().any(|e| e == en) || !iface.errors.iter().any(|e| e.0 == variant) {
                    return Err(Error::at(f.pos, format!("`{}`: `{err}` isn't a variant of an `#[error]` enum", f.name)));
                }
            }
            if f.has_one.is_empty() {
                continue;
            }
            let def = data_type(program, st, f).and_then(|full| {
                program.items.iter().find_map(|i| match i {
                    crate::ast::Item::Struct(s) if s.name == full => Some(s),
                    _ => None,
                })
            });
            for (field, _) in &f.has_one {
                let ok = def.and_then(|d| d.fields.iter().find(|x| x.name == *field)).is_some_and(|x| x.ty == crate::ast::FieldTy::Bytes(32));
                if !ok {
                    return Err(Error::at(f.pos, format!("`{}`: `#[has_one({field})]` needs its data's `{field}` to be a key, `[u8; 32]` or `Pubkey`", f.name)));
                }
            }
        }
    }
    // Each event its own name, which its discriminator comes from.
    let mut seen: Vec<(&str, &str)> = Vec::new();
    for item in &program.items {
        let crate::ast::Item::Fn(f) = item else { continue };
        let Some((full, _)) = f.name.split_once("__emit__") else { continue };
        let short = full.rsplit("::").next().unwrap_or(full);
        if let Some((other, _)) = seen.iter().find(|s| s.1 == short && s.0 != full) {
            return Err(Error::at(f.pos, format!("`{full}` and `{other}` are both events named `{short}`, which would share a discriminator")).help("give one of them another name"));
        }
        seen.push((full, short));
    }
    // `emit!(E { .. })` names `E`'s fields, in order.
    let defined: Vec<&str> = program.items.iter().filter_map(|i| match i {
        crate::ast::Item::Fn(f) if f.name.contains("__emit__") => Some(f.name.as_str()),
        _ => None,
    }).collect();
    let mut bad: Option<(String, Pos)> = None;
    for item in &program.items {
        let crate::ast::Item::Fn(f) = item else { continue };
        crate::codegen::visit_block(&f.body, &mut |e| {
            let crate::ast::ExprKind::Call(path, _) = &e.kind else { return };
            let Some((ev, given)) = path.last().and_then(|n| n.split_once("__emit__")) else { return };
            if bad.is_some() || defined.contains(&path.last().unwrap().as_str()) {
                return;
            }
            let short = ev.rsplit("::").next().unwrap_or(ev);
            let want = defined.iter().find_map(|d| d.strip_prefix(&format!("{ev}__emit__")));
            bad = Some((
                match want {
                    Some(w) => format!("`emit!({short} {{ .. }})` gives `{}`; `{short}` has `{}`, in that order", given.replace("__", ", "), w.replace("__", ", ")),
                    None => format!("`{short}` isn't an `#[event]` struct"),
                },
                e.pos,
            ));
        });
    }
    if let Some((msg, pos)) = bad {
        return Err(Error::at(pos, msg));
    }
    // A `space` known when compiled, and in range.
    for st in &iface.structs {
        for (k, f) in st.fields.iter().enumerate() {
            let Some(space) = space_of(program, st, k) else { continue };
            let (v, min) = space?;
            let max = if f.payer.is_some() { 10240 } else { u64::MAX };
            if v < min || v > max {
                let range = if f.payer.is_some() { format!("from {min} to 10240") } else { format!("at least {min}") };
                return Err(Error::at(f.pos, format!("`{}`: `space` is {v}, not {range}", f.name)));
            }
        }
    }
    // An `Account<T>`'s `T` is plain data: no references, which would
    // point wherever the account's owner wrote, and not an `#[accounts]`
    // struct.
    for st in &iface.structs {
        for f in st.fields.iter().filter(|f| f.data.is_some()) {
            let Some(full) = data_type(program, st, f) else { continue };
            if iface.structs.iter().any(|s| s.name == full) {
                return Err(Error::at(f.pos, format!("`{}`: `Account<{}>` holds an `#[accounts]` struct", f.name, f.data.as_deref().unwrap_or(""))));
            }
            let def = program.items.iter().find_map(|i| match i {
                crate::ast::Item::Struct(s) if s.name == full => Some(s),
                _ => None,
            });
            if let Some(r) = def.and_then(|d| d.fields.iter().find(|x| matches!(x.ty, crate::ast::FieldTy::Scalar(Type::Struct(..))))) {
                return Err(Error::at(f.pos, format!("`{}`: `Account<{}>`'s field `{}` is a reference, which account data can't hold", f.name, f.data.as_deref().unwrap_or(""), r.name))
                    .help("keep an address as a `u64` or a key as `[u8; 32]`"));
            }
        }
    }
    // Each error code one meaning, across modules (a file's own enums are
    // checked as it is parsed); the IDL's message for a code is then its
    // only variant's.
    for (i, (name, code)) in iface.errors.iter().enumerate() {
        if let Some((other, _)) = iface.errors[..i].iter().find(|e| e.1 == *code) {
            return Err(Error::at(Pos::default(), format!("error code {code} is both `{other}` and `{name}`, in different `#[error]` enums"))
                .help("give each variant its own code"));
        }
    }
    // Each `Account<T>` type its own discriminator. The one a name gives
    // (Anchor's "account:T") is shared by structs of one name in different
    // modules, so those need their own.
    let named = |short: &str| {
        program.items.iter().filter(|i| matches!(i, crate::ast::Item::Struct(s) if s.name.rsplit("::").next() == Some(short))).count()
    };
    let mut discs: Vec<(u64, String)> = Vec::new();
    for (st, f) in iface.structs.iter().flat_map(|s| s.fields.iter().map(move |f| (s, f))) {
        let Some(d) = &f.data else { continue };
        let short = d.rsplit("::").next().unwrap_or(d);
        let shared = named(short) > 1;
        // The type by the struct its name resolves to.
        let ty = data_type(program, st, f).unwrap_or_else(|| d.clone());
        if shared && f.discriminator.is_none() {
            return Err(Error::at(
                f.pos,
                format!("`{}`: more than one struct is named `{short}`, and an `Account<{short}>`'s discriminator comes from the name", f.name),
            )
            .help("give each such account its own `#[discriminator(N)]`, or rename one of the structs"));
        }
        let value = f.discriminator.unwrap_or_else(|| discriminator(short));
        match discs.iter().find(|x| x.0 == value) {
            Some((_, other)) if *other != ty => {
                return Err(Error::at(f.pos, format!("`{other}` and `{ty}` would share the discriminator {value:#x}, so one could pose as the other")));
            }
            Some(_) => {}
            None => discs.push((value, ty)),
        }
    }
    // Each argument a struct's seeds use, with its type: one per struct.
    let mut arg_types: Vec<(String, String, Type)> = Vec::new();
    for ins in &iface.instructions {
        let Some(st) = instruction_struct(program, ins) else { continue };
        let used = arg_seeds(&st.fields);
        for a in &used {
            let Some(k) = ins.args.iter().position(|p| &p.0 == a) else {
                return Err(Error::at(ins.pos, format!("`{}`: the seeds of `{}` use `args.{a}`, which this instruction doesn't take", ins.name, st.name)));
            };
            let t = ins.args[k].1;
            if !ins.shapes.get(k).is_some_and(seedable) {
                return Err(Error::at(ins.pos, format!("`{}`: `{a}` is a `{}`, which can't be a seed", ins.name, t.name()))
                    .help("a seed is an integer, a `Pubkey`, `[u8; N]`, `&[u8]` or `&str`"));
            }
            if !listed_seed_args(ins).contains(&k) {
                return Err(Error::at(ins.pos, format!("`{}`: `{a}` is a seed, and only the first {MAX_ARG_SEEDS} arguments that can be seeds can be", ins.name)));
            }
            match arg_types.iter().find(|x| x.0 == st.name && &x.1 == a) {
                Some((_, _, t0)) if *t0 != t => {
                    return Err(Error::at(
                        ins.pos,
                        format!("`{}`: `args.{a}` in the seeds of `{}` is a `{}` here and a `{}` in another instruction; give it one type", ins.name, st.name, t.name(), t0.name()),
                    ));
                }
                Some(_) => {}
                None => arg_types.push((st.name.clone(), a.clone(), t)),
            }
        }
        if !used.is_empty() {
            // The same arguments the dispatcher lists, found by name hash.
            let listed: Vec<&(String, Type)> = listed_seed_args(ins).into_iter().map(|k| &ins.args[k]).collect();
            for (i, a) in listed.iter().enumerate() {
                if let Some(b) = listed[..i].iter().find(|b| arg_hash(&b.0) == arg_hash(&a.0)) {
                    return Err(Error::at(ins.pos, format!("`{}`: rename `{}` or `{}`: their names hash alike", ins.name, a.0, b.0)));
                }
            }
            // Two seeds of varying length side by side are ambiguous: "ab"
            // then "c" make the address "a" then "bc" make.
            let varying = |s: &Seed| match s {
                Seed::Arg(n) => ins.args.iter().position(|p| &p.0 == n).is_some_and(|k| matches!(ins.shapes.get(k), Some(ArgShape::Bytes | ArgShape::Str))),
                _ => false,
            };
            for f in &st.fields {
                for w in f.seeds.as_deref().unwrap_or(&[]).windows(2) {
                    if let (Seed::Arg(x), Seed::Arg(y)) = (&w[0], &w[1]) {
                        if varying(&w[0]) && varying(&w[1]) {
                            return Err(Error::at(ins.pos, format!("`{}`: `{x}` and `{y}` are seeds of varying length side by side in the seeds of `{}`, so two pairs of values can make one address", ins.name, f.name))
                                .help("put a seed of fixed size between them, or make one of them a fixed size (`[u8; N]`)"));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// The IDL of a program, as docs/IDL.md describes it.
pub fn idl(program: &crate::ast::Program, name: &str) -> String {
    use crate::ast::Item;
    let iface = &program.interface;
    // The struct a name refers to: as written, or qualified by a module.
    let find = |n: &str| {
        program.items.iter().find_map(|i| match i {
            Item::Struct(s) if s.name == n || s.name.ends_with(&format!("::{n}")) => Some(s),
            _ => None,
        })
    };
    let mut arg_structs: Vec<String> = Vec::new();
    let mut out = format!("{{\n  \"idl\": \"rattle/0.1\",\n  \"name\": {},\n  \"instructions\": [", json_str(name));
    // Each account type, resolved, with the discriminator its accounts are
    // checked for.
    let mut data_types: Vec<(String, u64)> = Vec::new();
    for (k, ins) in iface.instructions.iter().enumerate() {
        let fields = instruction_struct(program, ins).map(|s| s.fields.clone()).unwrap_or_default();
        out.push_str(if k == 0 { "\n" } else { ",\n" });
        out.push_str(&format!("    {{\n      \"name\": {},\n      \"discriminator\": {},\n      \"accounts\": [", json_str(&ins.name), ins.tag));
        for (j, f) in fields.iter().enumerate() {
            let mut parts = vec![
                format!("\"name\": {}", json_str(&f.name)),
                format!("\"signer\": {}", f.signer),
                format!("\"writable\": {}", f.writable),
            ];
            match &f.owner {
                Owner::Any => {}
                Owner::Program => parts.push("\"owner\": \"program\"".into()),
                Owner::Key(text, _) => parts.push(format!("\"owner\": {}", json_str(text))),
            }
            if let Some((text, _)) = &f.address {
                parts.push(format!("\"address\": {}", json_str(text)));
            }
            if let Some(d) = &f.data {
                let short = d.rsplit("::").next().unwrap_or(d).to_string();
                parts.push(format!("\"data\": {}", json_str(&short)));
                let st = instruction_struct(program, ins);
                let full = st.and_then(|st| data_type(program, st, f)).unwrap_or_else(|| d.clone());
                let value = f.discriminator.unwrap_or_else(|| discriminator(&short));
                if !data_types.contains(&(full.clone(), value)) {
                    data_types.push((full, value));
                }
            }
            if let Some(d) = f.discriminator {
                parts.push(format!("\"discriminator\": {d}"));
            }
            if f.init {
                parts.push("\"init\": true".into());
            }
            if let Some(d) = &f.close {
                parts.push(format!("\"close\": {}", json_str(d)));
            }
            if !f.has_one.is_empty() {
                let list: Vec<String> = f.has_one.iter().map(|h| json_str(&h.0)).collect();
                parts.push(format!("\"hasOne\": [{}]", list.join(", ")));
            }
            let space = instruction_struct(program, ins).and_then(|st| space_of(program, st, j)).and_then(|r| r.ok()).map(|v| v.0);
            if let Some((_, p, zero)) = &f.realloc {
                let mut r = vec![format!("\"payer\": {}", json_str(p))];
                if let Some(n) = space {
                    r.push(format!("\"space\": {n}"));
                }
                if *zero {
                    r.push("\"zero\": true".into());
                }
                parts.push(format!("\"realloc\": {{ {} }}", r.join(", ")));
            }
            if let Some(p) = &f.payer {
                parts.push(format!("\"payer\": {}", json_str(p)));
                if let Some(n) = space {
                    parts.push(format!("\"space\": {n}"));
                }
            }
            if let Some(seeds) = &f.seeds {
                let list = seeds
                    .iter()
                    .map(|s| match s {
                        Seed::Str(t) => format!("{{ \"const\": {} }}", json_str(t)),
                        Seed::Account(a) => format!("{{ \"account\": {} }}", json_str(a)),
                        Seed::Arg(a) => format!("{{ \"arg\": {} }}", json_str(a)),
                    })
                    .collect::<Vec<_>>();
                parts.push(format!("\"seeds\": [{}]", list.join(", ")));
            }
            if let Some(TokenCheck { mint, authority, allow_frozen }) = &f.token {
                let mut t = Vec::new();
                if *allow_frozen {
                    t.push("\"allowFrozen\": true".to_string());
                }
                if let Some(m) = mint {
                    t.push(format!("\"mint\": {}", json_str(m)));
                }
                if let Some(a) = authority {
                    t.push(format!("\"authority\": {}", json_str(a)));
                }
                parts.push(format!("\"token\": {{ {} }}", t.join(", ")).replace("{  }", "{}"));
            }
            if f.mint {
                parts.push("\"mint\": true".into());
            }
            if f.no_extensions {
                parts.push("\"noExtensions\": true".into());
            }
            out.push_str(if j == 0 { "\n" } else { ",\n" });
            out.push_str(&format!("        {{ {} }}", parts.join(", ")));
        }
        out.push_str(if fields.is_empty() { "],\n" } else { "\n      ],\n" });
        out.push_str("      \"args\": [");
        for (j, ((n, _), shape)) in ins.args.iter().zip(&ins.shapes).enumerate() {
            out.push_str(if j == 0 { "\n" } else { ",\n" });
            out.push_str(&format!("        {{ \"name\": {}, \"type\": {} }}", json_str(n), arg_json(shape)));
            collect_arg_structs(shape, &mut arg_structs);
        }
        out.push_str(if ins.args.is_empty() { "]\n    }" } else { "\n      ]\n    }" });
    }
    out.push_str(if iface.instructions.is_empty() { "],\n" } else { "\n  ],\n" });
    out.push_str("  \"accounts\": [");
    for (k, (d, value)) in data_types.iter().enumerate() {
        out.push_str(if k == 0 { "\n" } else { ",\n" });
        let short = d.rsplit("::").next().unwrap_or(d);
        let disc = value.to_le_bytes().map(|b| b.to_string()).join(", ");
        let exact = program.items.iter().find_map(|i| match i {
            Item::Struct(s) if s.name == *d => Some(s),
            _ => None,
        });
        let Some(s) = exact.or_else(|| find(d)) else {
            out.push_str(&format!("    {{ \"name\": {}, \"discriminator\": [{disc}] }}", json_str(short)));
            continue;
        };
        let layout = s.layout();
        out.push_str(&format!(
            "    {{\n      \"name\": {},\n      \"discriminator\": [{disc}],\n      \"size\": {},\n{}      \"fields\": [",
            json_str(short),
            layout.size,
            if s.packed { "      \"packed\": true,\n" } else { "" }
        ));
        for (j, (fname, off, ft)) in layout.fields.iter().enumerate() {
            out.push_str(if j == 0 { "\n" } else { ",\n" });
            let pubkey = s.fields.iter().any(|f| &f.name == fname && f.pubkey);
            let ty = if pubkey { json_str("pubkey") } else { json_type(*ft) };
            out.push_str(&format!("        {{ \"name\": {}, \"type\": {ty}, \"offset\": {off} }}", json_str(fname)));
        }
        out.push_str("\n      ]\n    }");
    }
    out.push_str(if data_types.is_empty() { "],\n" } else { "\n  ],\n" });
    // The structs account data holds in place (`[S; N]`, `List<S, N>`, a
    // field `S`), each once, with their `#[repr(C)]` layouts.
    let mut held: Vec<&crate::ast::StructDef> = Vec::new();
    let mut todo: Vec<&crate::ast::StructDef> = data_types.iter().filter_map(|(d, _)| {
        program.items.iter().find_map(|i| match i {
            Item::Struct(s) if s.name == *d => Some(s),
            _ => None,
        }).or_else(|| find(d))
    }).collect();
    while let Some(s) = todo.pop() {
        for f in &s.fields {
            let Some(name) = f.ty.held_struct() else { continue };
            if held.iter().any(|h| h.name == name) {
                continue;
            }
            if let Some(h) = program.items.iter().find_map(|i| match i {
                Item::Struct(s) if s.name == name => Some(s),
                _ => None,
            }) {
                held.push(h);
                todo.push(h);
            }
        }
    }
    held.sort_by(|a, b| a.name.cmp(&b.name));
    out.push_str("  \"layouts\": [");
    for (k, s) in held.iter().enumerate() {
        out.push_str(if k == 0 { "\n" } else { ",\n" });
        let layout = s.layout();
        let fields: Vec<String> = layout.fields.iter().map(|(fname, off, ft)| {
            let pubkey = s.fields.iter().any(|f| &f.name == fname && f.pubkey);
            let ty = if pubkey { json_str("pubkey") } else { json_type(*ft) };
            format!("{{ \"name\": {}, \"type\": {ty}, \"offset\": {off} }}", json_str(fname))
        }).collect();
        out.push_str(&format!(
            "    {{ \"name\": {}, \"size\": {}, \"align\": {}, {}\"fields\": [{}] }}",
            json_str(&s.name),
            layout.size,
            layout.align,
            if s.packed { "\"packed\": true, " } else { "" },
            fields.join(", ")
        ));
    }
    out.push_str(if held.is_empty() { "],\n" } else { "\n  ],\n" });
    out.push_str("  \"events\": [");
    let events: Vec<&crate::ast::StructDef> = program.items.iter().filter_map(|i| match i {
        Item::Struct(s) if program.items.iter().any(|g| matches!(g, Item::Fn(f) if f.name.strip_prefix(&s.name).is_some_and(|r| r.starts_with("__emit__")))) => Some(s),
        _ => None,
    }).collect();
    for (k, s) in events.iter().enumerate() {
        out.push_str(if k == 0 { "\n" } else { ",\n" });
        let short = s.name.rsplit("::").next().unwrap_or(&s.name);
        let disc = event_discriminator(short).to_le_bytes().map(|b| b.to_string()).join(", ");
        let fields: Vec<String> = s.fields.iter().map(|f| {
            let ty = if f.pubkey { json_str("pubkey") } else { json_type(f.ty) };
            format!("{{ \"name\": {}, \"type\": {ty} }}", json_str(&f.name))
        }).collect();
        out.push_str(&format!("    {{ \"name\": {}, \"discriminator\": [{disc}], \"fields\": [{}] }}", json_str(short), fields.join(", ")));
    }
    out.push_str(if events.is_empty() { "],\n" } else { "\n  ],\n" });
    out.push_str("  \"errors\": [");
    let mut errors: Vec<(String, u64, Option<String>)> =
        iface.errors.iter().map(|(n, c)| (n.clone(), *c, iface.error_msgs.iter().find(|m| m.0 == *c).map(|m| m.1.clone()))).collect();
    if !iface.structs.is_empty() {
        errors.extend(ERRORS.iter().map(|(c, n, m)| (n.to_string(), *c, Some(m.to_string()))));
    }
    errors.sort_by_key(|e| e.1);
    for (k, (n, c, m)) in errors.iter().enumerate() {
        out.push_str(if k == 0 { "\n" } else { ",\n" });
        let msg = m.as_ref().map(|m| format!(", \"msg\": {}", json_str(m))).unwrap_or_default();
        out.push_str(&format!("    {{ \"code\": {c}, \"name\": {}{msg} }}", json_str(n)));
    }
    out.push_str(if errors.is_empty() { "],\n" } else { "\n  ],\n" });
    // The structs instructions take as arguments, with their fields in
    // the order the instruction data packs them.
    out.push_str("  \"types\": [");
    for (k, name) in arg_structs.iter().enumerate() {
        out.push_str(if k == 0 { "\n" } else { ",\n" });
        let s = program.items.iter().find_map(|i| match i {
            Item::Struct(s) if s.name == *name => Some(s),
            _ => None,
        });
        let fields: Vec<String> = s.map(|s| s.fields.iter().map(|f| {
            let ty = if f.pubkey { json_str("pubkey") } else { json_type(f.ty) };
            format!("{{ \"name\": {}, \"type\": {ty} }}", json_str(&f.name))
        }).collect()).unwrap_or_default();
        out.push_str(&format!("    {{ \"name\": {}, \"fields\": [{}] }}", json_str(name), fields.join(", ")));
    }
    out.push_str(if arg_structs.is_empty() { "],\n" } else { "\n  ],\n" });
    out.push_str(
        "  \"encoding\": {\n    \"instruction\": \"discriminator as 1 byte, then each argument in order as Borsh encodes it: integers little-endian, packed with no padding\",\n    \"bool\": \"1 byte, 0 or 1\",\n    \"bytes\": \"a u32 length, then the bytes; a string's must be UTF-8\",\n    \"option\": \"1 byte, 0 (None) or 1 (Some, then the value)\",\n    \"vec\": \"a u32 count, then the elements\"\n  }\n}\n",
    );
    out
}
