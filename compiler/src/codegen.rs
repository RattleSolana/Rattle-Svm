//! Turns the syntax tree into sBPF v3 instructions.
//!
//! The code is deliberately simple, so that it is easy to check:
//!
//! * Every local variable and every temporary lives in its own 8-byte stack
//!   slot below the frame pointer r10. The VM gives each call a fresh frame.
//! * An expression leaves its value in r0 (and the length of a `&str` or
//!   `&[u8]` in r1). Binary operators park their left operand in a temporary
//!   slot while the right one is evaluated.
//! * Arguments go in r1..r5, one register per 64-bit word.
//! * Arithmetic is checked, as in Rattle's Rust dialect: an overflow, a
//!   division by zero, a shift that is too large or an index out of bounds
//!   logs where it happened and aborts the program. In plain Rattle these are
//!   proof obligations, so a proved program never reaches those checks.

use std::collections::HashMap;

use crate::ast::*;
use crate::error::{Error, Pos};
use crate::sbpf::{self, Insn, Reg, R0, R1, R10, R2, R3, R4, R5, R6, R7};
const R8: Reg = 8;
const R9: Reg = 9;

/// A compiled program, before it is put in an ELF file.
pub struct Output {
    pub text: Vec<Insn>,
    /// For each instruction (both halves of an `lddw`), the source place
    /// of the expression or statement it was compiled from.
    pub lines: Vec<Pos>,
    pub rodata: Vec<u8>,
    /// Each function's name and the index of its first instruction.
    pub functions: Vec<(String, usize)>,
    /// For each function (as `functions`), the parts of its stack frame
    /// that code can reach by address, as byte ranges `lo..hi` from r10:
    /// every `mov rX, r10` in it makes a pointer that, with the checks the
    /// code generator puts around its use, stays inside one of them. The
    /// optimizer keeps its other slots as private as a frame whose address
    /// never leaves it.
    pub exposed: Vec<Vec<(i16, i16)>>,
    /// Index of the entry point's first instruction.
    pub entry: usize,
}

/// What a builtin does.
#[derive(Clone, Copy)]
enum Builtin {
    Log,
    LogU64,
    Abort,
    /// Reads 1, 2, 4 or 8 bytes of memory.
    Load(u32),
    /// Writes 1, 2, 4 or 8 bytes of memory.
    Store(u32),
    Slot,
    /// A word of the rent sysvar: its byte offset, 0 or 8.
    Rent(i16),
    /// `rent_minimum(len)`, which expands to Rattle (`rent_minimum_expr`).
    RentMinimum,
    /// `walk_table()` and `generated_loading()`, which expand to Rattle
    /// (`walk_expr`).
    Walk(&'static str),
    /// `sha256(data, out)`: the digest of a `&[u8]` or `&str`, 32 bytes at `out`.
    Sha256,
    /// A syscall taking `args` u64 arguments; `returns` says whether its
    /// result (a status code, 0 for success) is the call's value.
    Syscall { name: &'static str, args: usize, returns: bool },
}

/// Every builtin's name, for `use sol::*`.
pub const BUILTIN_NAMES: [&str; 27] = [
    "log", "log_u64", "abort", "load_u8", "load_u16", "load_u32", "load_u64", "load_u128", "store_u8",
    "store_u16", "store_u32", "store_u64", "store_u128", "slot", "invoke_signed", "create_program_address",
    "try_find_program_address", "memcpy", "log_pubkey", "memcmp", "rent_lamports_per_byte_year",
    "rent_exemption_threshold_bits", "rent_minimum", "sha256", "log_data", "walk_table", "generated_loading",
];

fn builtin(name: &str) -> Option<Builtin> {
    let sys = |name, args, returns| Builtin::Syscall { name, args, returns };
    Some(match name {
        "log" => Builtin::Log,
        "log_u64" => Builtin::LogU64,
        "abort" => Builtin::Abort,
        "load_u8" => Builtin::Load(8),
        "load_u16" => Builtin::Load(16),
        "load_u32" => Builtin::Load(32),
        "load_u64" => Builtin::Load(64),
        "load_u128" => Builtin::Load(128),
        "store_u8" => Builtin::Store(8),
        "store_u16" => Builtin::Store(16),
        "store_u32" => Builtin::Store(32),
        "store_u64" => Builtin::Store(64),
        "store_u128" => Builtin::Store(128),
        "slot" => Builtin::Slot,
        "rent_lamports_per_byte_year" => Builtin::Rent(0),
        "rent_exemption_threshold_bits" => Builtin::Rent(8),
        "rent_minimum" => Builtin::RentMinimum,
        "walk_table" => Builtin::Walk("walk_table"),
        "generated_loading" => Builtin::Walk("generated_loading"),
        "sha256" => Builtin::Sha256,
        // (instruction, account infos, count, signer seeds, count) -> status
        "invoke_signed" => sys("sol_invoke_signed_c", 5, true),
        // (seeds, count, program id, address out) -> status
        "create_program_address" => sys("sol_create_program_address", 4, true),
        // (seeds, count, program id, address out, bump out) -> status
        "try_find_program_address" => sys("sol_try_find_program_address", 5, true),
        // (to, from, length)
        "memcpy" => sys("sol_memcpy_", 3, false),
        // (address of a 32-byte key)
        "log_pubkey" => sys("sol_log_pubkey", 1, false),
        // (a, b, length, result out: i32) ; 0 in *out when equal
        "memcmp" => sys("sol_memcmp_", 4, false),
        // (slices: { address, length }, count)
        "log_data" => sys("sol_log_data", 2, false),
        _ => return None,
    })
}

/// Which of a builtin's arguments are addresses it reads or writes, from
/// the signatures `builtin` lists; `None` for a name that isn't one. Every
/// name in `BUILTIN_NAMES` has an entry (a test holds them together), so a
/// check of constant addresses can't miss a new builtin's.
pub fn address_args(name: &str) -> Option<&'static [usize]> {
    Some(match name {
        "load_u8" | "load_u16" | "load_u32" | "load_u64" | "load_u128" => &[0],
        "store_u8" | "store_u16" | "store_u32" | "store_u64" | "store_u128" => &[0],
        // (instruction, account infos, count, signer seeds, count)
        "invoke_signed" => &[0, 1, 3],
        // (seeds, count, program id, address out)
        "create_program_address" => &[0, 2, 3],
        // (seeds, count, program id, address out, bump out)
        "try_find_program_address" => &[0, 2, 3, 4],
        // (to, from, length)
        "memcpy" => &[0, 1],
        // (a, b, length, result out)
        "memcmp" => &[0, 1, 3],
        "log_pubkey" => &[0],
        // (slices, count)
        "log_data" => &[0],
        // (data, out): the data is a slice; out takes 32 bytes.
        "sha256" => &[1],
        "log" | "log_u64" | "abort" | "slot" | "rent_lamports_per_byte_year" | "rent_exemption_threshold_bits" | "rent_minimum"
        | "walk_table" | "generated_loading" => &[],
        _ => return None,
    })
}

/// The unsigned type of a signed one's width: `u8` for an `i8`.
pub fn unsigned_of(t: Type) -> Type {
    width_type(t.bits())
}

fn width_type(bits: u32) -> Type {
    match bits {
        8 => Type::U8,
        16 => Type::U16,
        32 => Type::U32,
        128 => Type::U128,
        _ => Type::U64,
    }
}

/// The most words of arguments a function takes. The first five go in
/// registers; past five, the fifth register points at the rest.
/// The largest struct value, in bytes: a frame is 4 KiB.
const MAX_VALUE: u64 = 256;

/// The syscalls the code generator gives an address in a stack frame, and
/// how many bytes each reaches from it: the rent sysvar (24 bytes) and the
/// clock (40) it writes, the one (address, length) slice `sol_sha256`
/// reads. A test holds these to the runtime's own sizes.
pub const FRAME_SYSCALLS: [(&str, u64); 3] = [("sol_get_rent_sysvar", 24), ("sol_get_clock_sysvar", 40), ("sol_sha256", 16)];

const MAX_ARG_WORDS: usize = 32;

/// The module that holds rattlec's builtins, as `sol::log`.
const BUILTIN_MODULE: &str = "sol";

#[derive(Clone, Copy)]
enum Fixup {
    Jump(usize),
    Call(usize),
}

#[derive(Clone)]
struct Local {
    slot: usize,
    /// The value's type; for an array, its elements'.
    ty: Type,
    mutable: bool,
    /// For a local array, its length: element `i` is in the slots from
    /// `slot + i * ty.words()`.
    array: Option<u64>,
    /// For a reference (or something holding one): what it can point into
    /// (`origins`).
    origins: Vec<Origin>,
}

/// What a reference can point into, for the rule that none outlives what
/// it points at (Rust's E0515): a struct value in this frame (the scope
/// depth its local was declared at, and its name), or what a reference
/// parameter points at (its index).
#[derive(Clone, Debug, PartialEq)]
enum Origin {
    Frame(usize, String),
    Param(usize),
}

/// Whether a value of `t` holds an address: a reference, a slice or
/// string, or something holding one.
fn has_ref(t: Type) -> bool {
    match t {
        Type::Struct(..) | Type::Slice(_) | Type::Bytes | Type::Str | Type::List(_) => true,
        Type::Option(inner) => has_ref(*inner),
        Type::Tuple(ts) => ts.iter().any(|t| has_ref(*t)),
        _ => false,
    }
}

struct Signature {
    params: Vec<Type>,
    ret: Type,
}

pub fn compile(program: &Program) -> Result<Output, Error> {
    compile_inlining(program, HashMap::new())
}

/// Compiles with small functions inlined at their calls (see
/// `inline_candidates`). Meant for a program that already compiles with
/// `compile`, which reports its errors; this may still fail, for instance
/// when a caller's frame can't hold an inlined body, and the caller of
/// this then keeps the plain build.
pub fn compile_inlined(program: &Program) -> Result<Output, Error> {
    compile_inlining(program, inline_candidates(program))
}

fn compile_inlining(program: &Program, inline: HashMap<String, FnDef>) -> Result<Output, Error> {
    let mut g = Gen {
        text: Vec::new(),
        lines: Vec::new(),
        here: Pos::default(),
        fixups: Vec::new(),
        labels: Vec::new(),
        rodata: vec![0; 8], // nothing lives at address 0
        strings: HashMap::new(),
        fns: HashMap::new(),
        fn_index: HashMap::new(),
        fn_labels: Vec::new(),
        consts: HashMap::new(),
        imports: HashMap::new(),
        scopes: Vec::new(),
        typing: Default::default(),
        next_slot: 0,
        max_slot: 0,
        exposed: Vec::new(),
        ret_ptr: None,
        cur_fn: String::new(),
        escapes: HashMap::new(),
        flows: Vec::new(),
        frame_calls: Vec::new(),
        tails: HashMap::new(),
        loops: Vec::new(),
        want_option: None,
        ret: Type::Unit,
        helpers: Vec::new(),
        structs: HashMap::new(),
        inline,
        files: program.files.clone(),
    };

    // Constants may use each other in any order, as long as none needs itself.
    g.consts = eval_consts(program)?;
    for item in &program.items {
        if let Item::Struct(st) = item {
            if g.structs.contains_key(&st.name) || Type::from_name(&st.name).is_some() {
                return Err(Error::at(st.pos, format!("`{}` is defined twice", st.name)));
            }
            for (k, f) in st.fields.iter().enumerate() {
                if st.fields[..k].iter().any(|g| g.name == f.name) {
                    return Err(Error::at(f.pos, format!("`{}` has two fields named `{}`", st.name, f.name)));
                }
            }
            for f in &st.fields {
                if let FieldTy::Scalar(Type::Struct(name, _)) = f.ty {
                    if !program.items.iter().any(|i| matches!(i, Item::Struct(s) if s.name == name)) {
                        return Err(Error::at(f.pos, format!("unknown struct `{name}`")));
                    }
                }
            }
            let layout = st.layout();
            if layout.size > i16::MAX as u64 - 16 {
                return Err(Error::at(st.pos, format!("`{}` is larger than 32 KiB", st.name)));
            }
            g.structs.insert(st.name.clone(), layout);
        }
    }
    // Names first, so that functions can call each other in any order.
    let mut entry_name = None;
    for item in &program.items {
        match item {
            Item::Mod(m) => {
                return Err(Error::at(m.pos, "modules must be resolved first (rattlec::modules::load)"));
            }
            Item::Fn(f) => {
                if g.fns.contains_key(&f.name) {
                    return Err(Error::at(f.pos, format!("function `{}` is defined twice", f.name)));
                }
                for t in f.params.iter().map(|p| (p.ty, p.pos)).chain([(f.ret, f.pos)]) {
                    g.known_type(t.0, t.1)?;
                }
                let label = g.new_label();
                g.fn_index.insert(f.name.clone(), g.fn_labels.len());
                g.fn_labels.push(label);
                g.fns.insert(
                    f.name.clone(),
                    Signature { params: f.params.iter().map(|p| p.ty).collect(), ret: f.ret },
                );
                if f.attrs.iter().any(|a| a == "entrypoint") {
                    if entry_name.is_some() {
                        return Err(Error::at(f.pos, "only one function can be `#[entrypoint]`"));
                    }
                    entry_name = Some(f.name.clone());
                }
            }
            Item::Const(_) | Item::Struct(_) => {}
            Item::Use(paths, pos) => {
                for path in paths {
                    if path.first().map(String::as_str) != Some(BUILTIN_MODULE) {
                        return Err(Error::at(*pos, format!("unknown module in `use {}`", path.join("::"))));
                    }
                    let last = path.last().cloned().unwrap_or_default();
                    if last == "*" {
                        for name in BUILTIN_NAMES {
                            g.imports.insert(name.to_string(), name.to_string());
                        }
                    } else if builtin(&last).is_some() {
                        g.imports.insert(last.clone(), last);
                    } else {
                        return Err(Error::at(*pos, format!("`{BUILTIN_MODULE}` has no `{last}`")));
                    }
                }
            }
        }
    }
    let entry_name = entry_name
        .or_else(|| g.fns.contains_key("entrypoint").then(|| "entrypoint".to_string()))
        .ok_or_else(|| {
            let e = Error::at(Pos::default(), "no entry point: mark a function `#[entrypoint]`");
            if g.fns.contains_key("main") { e.help("Solana programs start at `entrypoint`: rename `main`, or mark it `#[entrypoint]`") } else { e }
        })?;

    // Each function on its own: an error in one doesn't stop the others
    // being checked, so a run reports up to `MAX_ERRORS`.
    let mut functions = Vec::new();
    let mut exposed = Vec::new();
    let mut errors = Vec::new();
    for item in &program.items {
        if let Item::Fn(f) = item {
            if f.name == entry_name {
                if let Err(e) = check_entry(f) {
                    errors.push(e);
                }
            }
            let start = g.text.len();
            let label = g.fn_labels[g.fn_index[&f.name]];
            g.place(label);
            if let Err(mut e) = g.function(f) {
                // In an instance of a generic function: which, and why.
                if let Some((t, at)) = &f.origin {
                    let ctx = format!("in `{}`, the instance of `{t}` made for the call at line {}", f.name, at.line);
                    e.help = Some(match e.help.take() {
                        Some(h) => format!("{h}; {ctx}"),
                        None => ctx,
                    });
                }
                errors.push(e);
                if errors.len() >= crate::error::MAX_ERRORS {
                    break;
                }
            }
            functions.push((f.name.clone(), start));
            exposed.push(std::mem::take(&mut g.exposed));
        }
    }
    // A reference into a frame given to a function that keeps it in memory,
    // where it would outlive the frame: what each function's parameters
    // reach, through the calls it makes, to a store.
    if g.checks() {
        let mut escaping: std::collections::HashSet<(String, usize)> = g.escapes.iter().flat_map(|(f, ks)| ks.iter().map(move |k| (f.clone(), *k))).collect();
        loop {
            let more: Vec<(String, usize)> = g.flows.iter().filter(|(f, k, to, j)| escaping.contains(&(to.clone(), *j)) && !escaping.contains(&(f.clone(), *k))).map(|(f, k, ..)| (f.clone(), *k)).collect();
            if more.is_empty() {
                break;
            }
            escaping.extend(more);
        }
        for (to, j, pos, n) in &g.frame_calls {
            if escaping.contains(&(to.clone(), *j)) && errors.len() < crate::error::MAX_ERRORS {
                errors.push(Error::at(*pos, format!("`{to}` can keep this reference in memory, where it would outlive `{n}`, a value in this frame"))
                    .help("keep the struct in memory (`S::at`) and pass a reference to that"));
            }
        }
    }
    if let Some(e) = Error::several(errors) {
        return Err(e);
    }
    // The u128 helpers the program used, each once, after its functions.
    let mut done = 0;
    while done < g.helpers.len() {
        let (helper, label) = g.helpers[done];
        functions.push((helper.symbol().to_string(), g.text.len()));
        exposed.push(Vec::new());
        g.place(label);
        // Runtime helpers belong to no source line.
        g.here = Pos::default();
        g.emit_helper(helper);
        done += 1;
    }
    let entry = functions.iter().find(|(n, _)| *n == entry_name).map(|(_, i)| *i).unwrap_or(0);
    g.resolve()?;
    Ok(Output { text: g.text, lines: g.lines, rodata: g.rodata, functions, exposed, entry })
}

/// The functions worth compiling into their callers: tiny (12 expressions
/// or fewer, so programs don't grow) or called once,
/// not the entry point, without `return` (a body runs to its end), taking
/// at most five words of arguments, and not calling themselves through any
/// chain of calls.
fn inline_candidates(program: &Program) -> HashMap<String, FnDef> {
    let fns: HashMap<&str, &FnDef> = program.items.iter().filter_map(|i| match i {
        // A function taking or returning a struct value keeps its frame:
        // its argument is a copy in the caller's, its result goes where
        // the caller says.
        Item::Fn(f) if matches!(f.ret, Type::Val(..)) || f.params.iter().any(|p| matches!(p.ty, Type::Val(..))) => None,
        Item::Fn(f) => Some((f.name.as_str(), f)),
        _ => None,
    }).collect();
    let calls_in = |f: &FnDef| {
        let mut v = Vec::new();
        visit_block(&f.body, &mut |e| {
            if let ExprKind::Call(path, _) = &e.kind {
                if path.len() == 1 && fns.contains_key(path[0].as_str()) {
                    v.push(path[0].clone());
                }
            }
        });
        v
    };
    let graph: HashMap<&str, Vec<String>> = fns.iter().map(|(n, f)| (*n, calls_in(f))).collect();
    let mut sites: HashMap<&str, usize> = HashMap::new();
    for callees in graph.values() {
        for c in callees {
            *sites.entry(c.as_str()).or_insert(0) += 1;
        }
    }
    let recursive = |name: &str| {
        let mut seen = std::collections::HashSet::new();
        let mut work: Vec<&str> = graph[name].iter().map(String::as_str).collect();
        while let Some(n) = work.pop() {
            if n == name {
                return true;
            }
            if seen.insert(n) {
                work.extend(graph[n].iter().map(String::as_str));
            }
        }
        false
    };
    let mut out = HashMap::new();
    for (name, f) in &fns {
        let entry = f.attrs.iter().any(|a| a == "entrypoint") || (*name == "entrypoint" && !fns.values().any(|g| g.attrs.iter().any(|a| a == "entrypoint")));
        let words: usize = f.params.iter().map(|p| p.ty.words()).sum();
        let mut size = 0;
        let mut returns = false;
        visit_block(&f.body, &mut |e| {
            size += 1;
            returns |= matches!(e.kind, ExprKind::Return(_));
        });
        let small = size <= 12 || sites.get(name).copied().unwrap_or(0) == 1;
        if !entry && !returns && words <= 5 && small && !recursive(name) {
            out.insert(name.to_string(), (*f).clone());
        }
    }
    out
}

/// Calls `f` on every expression in `b`, outermost first.
pub(crate) fn visit_block(b: &Block, f: &mut dyn FnMut(&Expr)) {
    for s in &b.stmts {
        match s {
            Stmt::Let { init, .. } => visit_expr(init, f),
            Stmt::Expr(e) => visit_expr(e, f),
        }
    }
    if let Some(e) = &b.tail {
        visit_expr(e, f);
    }
}

fn visit_expr(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    f(e);
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Bool(_) | ExprKind::Str(_) | ExprKind::Path(_) | ExprKind::Break | ExprKind::Continue => {}
        ExprKind::Unary(_, a) | ExprKind::Cast(a, _) | ExprKind::Field(a, _) => visit_expr(a, f),
        ExprKind::Binary(_, a, b) | ExprKind::Assign(a, _, b) | ExprKind::Index(a, b) => {
            visit_expr(a, f);
            visit_expr(b, f);
        }
        ExprKind::Call(_, args) | ExprKind::Generic(_, _, args) | ExprKind::Array(args) | ExprKind::Tuple(args) => args.iter().for_each(|a| visit_expr(a, f)),
        ExprKind::StructLit(_, fields) => fields.iter().for_each(|(_, a)| visit_expr(a, f)),
        ExprKind::Repeat(a, b) => {
            visit_expr(a, f);
            visit_expr(b, f);
        }
        ExprKind::MethodCall(r, _, args) => {
            visit_expr(r, f);
            args.iter().for_each(|a| visit_expr(a, f));
        }
        ExprKind::If(c, then, other) => {
            visit_expr(c, f);
            visit_block(then, f);
            if let Some(o) = other {
                visit_expr(o, f);
            }
        }
        ExprKind::While(c, body) => {
            visit_expr(c, f);
            visit_block(body, f);
        }
        ExprKind::Loop(body) | ExprKind::Block(body) => visit_block(body, f),
        ExprKind::Return(v) => {
            if let Some(v) = v {
                visit_expr(v, f);
            }
        }
    }
}

fn check_entry(f: &FnDef) -> Result<(), Error> {
    let ok_params = f.params.is_empty() || (f.params.len() == 1 && f.params[0].ty == Type::U64);
    if !ok_params || f.ret != Type::U64 {
        return Err(Error::at(
            f.pos,
            "the entry point must be `fn name(input: u64) -> u64` or `fn name() -> u64`; it returns 0 on success",
        ));
    }
    Ok(())
}

struct Gen {
    /// The type the context expects of the call being compiled, for
    /// `Some(..)`.
    want_option: Option<Type>,
    /// File names by `Pos::file`, for panic messages.
    files: Vec<String>,
    text: Vec<Insn>,
    /// Where each instruction comes from, and where the code being
    /// compiled now is.
    lines: Vec<Pos>,
    here: Pos,
    fixups: Vec<(usize, Fixup)>,
    /// Instruction index of each label, once placed.
    labels: Vec<Option<usize>>,
    rodata: Vec<u8>,
    strings: HashMap<Vec<u8>, u64>,
    fns: HashMap<String, Signature>,
    fn_index: HashMap<String, usize>,
    fn_labels: Vec<usize>,
    consts: HashMap<String, (u128, Type)>,
    /// Builtins brought into scope with `use sol::..`.
    imports: HashMap<String, String>,
    scopes: Vec<HashMap<String, Local>>,
    /// The types of the `let`s of the blocks `type_of` is inside, which
    /// aren't in `scopes` yet: innermost last.
    typing: std::cell::RefCell<Vec<(String, Type)>>,
    next_slot: usize,
    max_slot: usize,
    /// The current function's frame bytes that a pointer can reach
    /// (`frame_addr`), for the optimizer.
    exposed: Vec<(i16, i16)>,
    /// In a function returning a struct value: the slot holding the
    /// address its caller gave for it.
    ret_ptr: Option<usize>,
    /// The function being compiled.
    cur_fn: String,
    /// Each function's reference parameters it stores in memory.
    escapes: HashMap<String, Vec<usize>>,
    /// A function passing what its parameter points at on to another's:
    /// (from, its parameter, to, that one's).
    flows: Vec<(String, usize, String, usize)>,
    /// Calls given a reference into the caller's frame: the callee, its
    /// parameter, where, and the value pointed into.
    frame_calls: Vec<(String, usize, Pos, String)>,
    /// What each block's value points into (by the block's address in the
    /// program), worked out while the names declared in it are in scope:
    /// after, a local it ends with is gone.
    tails: HashMap<usize, Vec<Origin>>,
    /// For each enclosing loop: the labels of its end and of its next iteration.
    loops: Vec<(usize, usize)>,
    ret: Type,
    /// The u128 helpers called so far, with their labels.
    helpers: Vec<(Helper, usize)>,
    /// Each struct's layout, by name.
    structs: HashMap<String, Layout>,
    /// Functions whose calls compile to their bodies, by name.
    inline: HashMap<String, FnDef>,
}

/// Small functions that u128 multiplication and division call, emitted
/// once each, only when a program uses them. See `emit_helper`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Helper {
    /// 64 x 64 -> 128 bit product.
    MulWide,
    /// Checked 128 x 128 -> 128 bit product, with an overflow flag.
    Mul,
    /// 128 / 64 -> 64 bit quotient and remainder, when the quotient fits.
    DivWide,
    /// 128 / 128 -> 128 bit quotient and remainder.
    DivRem,
}

impl Helper {
    fn symbol(self) -> &'static str {
        match self {
            Helper::MulWide => "__rattle_mul_u64_wide",
            Helper::Mul => "__rattle_mul_u128",
            Helper::DivWide => "__rattle_div_u128_u64",
            Helper::DivRem => "__rattle_divrem_u128",
        }
    }
}

impl Gen {
    // ---------------------------------------------------------------- emitting

    fn emit(&mut self, opc: u8, dst: Reg, src: Reg, off: i16, imm: i32) {
        self.text.push(Insn::new(opc, dst, src, off, imm));
        self.lines.push(self.here);
    }

    fn new_label(&mut self) -> usize {
        self.labels.push(None);
        self.labels.len() - 1
    }

    fn place(&mut self, label: usize) {
        self.labels[label] = Some(self.text.len());
    }

    fn jump(&mut self, opc: u8, dst: Reg, src: Reg, imm: i32, label: usize) {
        self.fixups.push((self.text.len(), Fixup::Jump(label)));
        self.emit(opc, dst, src, 0, imm);
    }

    fn call_fn(&mut self, name: &str) {
        let label = self.fn_labels[self.fn_index[name]];
        self.fixups.push((self.text.len(), Fixup::Call(label)));
        self.emit(sbpf::CALL, 0, 1, 0, 0);
    }

    fn syscall(&mut self, name: &str) {
        self.emit(sbpf::CALL, 0, 0, 0, sbpf::syscall_id(name));
    }

    /// Loads any 64-bit constant into a register.
    fn load_imm(&mut self, reg: Reg, value: u64) {
        if value <= i32::MAX as u64 {
            self.emit(sbpf::MOV64_K, reg, 0, 0, value as i32);
        } else {
            self.emit(sbpf::LDDW, reg, 0, 0, value as u32 as i32);
            self.emit(0, 0, 0, 0, (value >> 32) as u32 as i32);
        }
    }

    fn resolve(&mut self) -> Result<(), Error> {
        for (at, fixup) in self.fixups.clone() {
            let label = match fixup {
                Fixup::Jump(l) | Fixup::Call(l) => l,
            };
            let target = self.labels[label].expect("every label is placed") as i64;
            let rel = target - (at as i64 + 1);
            match fixup {
                Fixup::Jump(_) => {
                    let off = i16::try_from(rel)
                        .map_err(|_| Error::at(Pos::default(), "a function is too long for a jump"))?;
                    self.text[at].off = off;
                }
                Fixup::Call(_) => self.text[at].imm = rel as i32,
            }
        }
        Ok(())
    }

    /// The address of a string in read-only data, adding it the first time.
    fn string(&mut self, bytes: &[u8]) -> u64 {
        if let Some(&addr) = self.strings.get(bytes) {
            return addr;
        }
        let addr = sbpf::MM_RODATA_START + self.rodata.len() as u64;
        self.rodata.extend_from_slice(bytes);
        while self.rodata.len() % 8 != 0 {
            self.rodata.push(0);
        }
        self.strings.insert(bytes.to_vec(), addr);
        addr
    }

    /// Logs "panicked at line:col: what" and aborts. Four instructions.
    fn panic_here(&mut self, pos: Pos, what: &str) {
        let msg = format!("panicked at {}: {what}", place(&self.files, pos));
        let addr = self.string(msg.as_bytes());
        self.emit(sbpf::MOV64_K, R1, 0, 0, addr as i32);
        self.emit(sbpf::MOV64_K, R2, 0, 0, msg.len() as i32);
        self.syscall("sol_log_");
        self.syscall("abort");
    }

    /// Jumps over a panic when `cond` holds: `if !cond { panic }`.
    fn check(&mut self, opc: u8, dst: Reg, src: Reg, imm: i32, pos: Pos, what: &str) {
        self.emit(opc, dst, src, 4, imm);
        self.panic_here(pos, what);
    }

    // ------------------------------------------------------------- stack slots

    fn slot_off(slot: usize) -> i16 {
        -(8 * (slot as i16 + 1))
    }

    fn alloc(&mut self, words: usize, pos: Pos) -> Result<usize, Error> {
        let slot = self.next_slot;
        self.next_slot += words;
        self.max_slot = self.max_slot.max(self.next_slot);
        if self.max_slot * 8 > sbpf::STACK_FRAME_SIZE as usize {
            return Err(self.frame_full(pos));
        }
        Ok(slot)
    }

    /// The error for a frame past 4 KiB: in an instruction's dispatcher,
    /// naming the padded arguments copied into it.
    fn frame_full(&self, pos: Pos) -> Error {
        // (order made, argument, struct, size)
        let mut copies: Vec<(u64, String, &'static str, u64)> = Vec::new();
        for scope in &self.scopes {
            for (name, l) in scope {
                if let (Some(rest), Type::Val(s, _)) = (name.strip_prefix(crate::accounts::STACKED), l.ty) {
                    let (arg, n) = rest.rsplit_once('_').unwrap_or((rest, "0"));
                    copies.push((n.parse().unwrap_or(0), arg.to_string(), s, self.structs.get(s).map_or(0, |l| l.size)));
                }
            }
        }
        if copies.is_empty() {
            return Error::at(pos, "this function needs more than its 4 KiB stack frame");
        }
        copies.sort();
        let total: u64 = copies.iter().map(|c| c.3).sum();
        let list: Vec<String> = copies.iter().map(|(_, a, s, n)| format!("`{a}` (a `{s}`, {n} bytes)")).collect();
        let mut names: Vec<String> = copies.iter().map(|c| format!("`{}`", c.2)).collect();
        names.sort();
        names.dedup();
        Error::at(pos, format!("this instruction's arguments with padding are copied into its dispatcher's 4 KiB stack frame, which they fill (at least {total} bytes: {})", list.join(", ")))
            .help(format!("mark {} `#[repr(C, packed)]`: an argument with no padding is read where it is, not copied", names.join(", ")))
    }

    /// Leaves in `reg` the address of slot `at`, in a function whose code
    /// reaches, through that address, only slots `from .. from + words`
    /// (the checks around its use keep it there). The only way the code
    /// generator lets a frame's address out: it records those slots for
    /// the optimizer (`Output::exposed`).
    fn frame_addr(&mut self, reg: Reg, at: usize, from: usize, words: usize) {
        debug_assert!(at >= from && at < from + words);
        let lo = Self::slot_off(from + words - 1);
        let hi = Self::slot_off(from) + 8;
        self.exposed.push((lo, hi));
        self.emit(sbpf::MOV64_X, reg, R10, 0, 0);
        self.emit(sbpf::ADD64_K, reg, 0, 0, Self::slot_off(at) as i32);
    }

    /// Calls a syscall given, in r1, the address of slot `at` of a region
    /// `from ..= at` made by `frame_addr`, and checks that the bytes the
    /// syscall reaches from there (`FRAME_SYSCALLS`) fit the region: past
    /// it they would be slots the optimizer keeps private.
    fn frame_syscall(&mut self, name: &str, at: usize, from: usize) {
        let size = FRAME_SYSCALLS.iter().find(|s| s.0 == name).map(|s| s.1);
        let room = 8 * (at - from + 1) as u64;
        assert!(size.is_some_and(|s| s <= room), "`{name}` reaches {size:?} bytes of a frame region of {room}");
        self.syscall(name);
    }

    fn store(&mut self, slot: usize, reg: Reg) {
        self.emit(sbpf::STXDW, R10, reg, Self::slot_off(slot), 0);
    }

    fn load(&mut self, reg: Reg, slot: usize) {
        self.emit(sbpf::LDXDW, reg, R10, Self::slot_off(slot), 0);
    }

    /// Stores the value in r0 (and r1 .. r3, for a wide one or a tuple)
    /// into slots starting at `slot`.
    fn store_value(&mut self, slot: usize, ty: Type) {
        for w in 0..ty.words() {
            self.store(slot + w, R0 + w as Reg);
        }
    }

    fn load_value(&mut self, slot: usize, ty: Type) {
        for w in 0..ty.words() {
            self.load(R0 + w as Reg, slot + w);
        }
    }

    // --------------------------------------------------------------- functions

    fn function(&mut self, f: &FnDef) -> Result<(), Error> {
        self.here = f.pos;
        self.scopes = vec![HashMap::new()];
        self.next_slot = 0;
        self.max_slot = 0;
        self.loops.clear();
        self.ret = f.ret;
        self.ret_ptr = None;
        for t in f.params.iter().map(|p| (p.ty, p.pos)).chain([(f.ret, f.pos)]) {
            self.known_type(t.0, t.1)?;
        }
        // A struct value comes back through an address the caller gives
        // first, in r1.
        let hidden = matches!(f.ret, Type::Val(..));
        let words: usize = f.params.iter().map(|p| p.ty.words()).sum::<usize>() + hidden as usize;
        if words > MAX_ARG_WORDS {
            return Err(Error::at(f.pos, format!("a function can take at most {MAX_ARG_WORDS} words of arguments")));
        }
        if f.ret.words() > 1 && !f.ret.is_wide() && !matches!(f.ret, Type::Tuple(_) | Type::Option(_) | Type::Slice(_) | Type::Str | Type::Bytes | Type::Val(..)) {
            return Err(Error::at(f.pos, format!("returning `{}` is not supported yet", f.ret.name())));
        }
        // Spill the arguments from r1..r5 into their slots. Past five words,
        // r5 points at the rest, in the caller's frame (see `args`).
        let mut word = 0;
        if hidden {
            let slot = self.alloc(1, f.pos)?;
            self.store(slot, R1);
            self.ret_ptr = Some(slot);
            word = 1;
        }
        self.cur_fn = f.name.clone();
        for (k, p) in f.params.iter().enumerate() {
            let origins = if has_ref(p.ty) { vec![Origin::Param(k)] } else { Vec::new() };
            let slot = self.alloc(p.ty.words(), p.pos)?;
            for w in 0..p.ty.words() {
                if words <= 5 || word < 4 {
                    self.store(slot + w, R1 + word as Reg);
                } else {
                    self.emit(sbpf::LDXDW, R0, R5, -8 * (word as i16 - 4), 0);
                    self.store(slot + w, R0);
                }
                word += 1;
            }
            self.scopes[0].insert(p.name.clone(), Local { slot, ty: p.ty, mutable: p.mutable, array: None, origins });
        }
        let ty = self.block(&f.body, Some(f.ret))?;
        if let (Type::Val(s, _), Type::Val(..)) = (f.ret, ty) {
            if f.ret.accepts(ty) {
                self.return_value(s, f.body.pos)?;
            }
        }
        if !f.ret.accepts(ty) && ty != Type::Unit {
            return Err(Error::at(f.body.pos, format!("`{}` returns `{}` but its body gives `{}`", f.name, f.ret.name(), ty.name())));
        }
        if ty == Type::Unit && f.ret != Type::Unit && !ends_in_return(&f.body) {
            let e = Error::at(f.body.pos, format!("`{}` must return a `{}`", f.name, f.ret.name()));
            let semicolon = f.body.tail.is_none() && matches!(f.body.stmts.last(), Some(Stmt::Expr(_)));
            return Err(if semicolon { e.help("remove the `;` after the last expression to return its value") } else { e });
        }
        self.here = f.pos;
        self.emit(sbpf::EXIT, 0, 0, 0, 0);
        Ok(())
    }

    /// The type of a block's value, with its `let`s in view.
    fn block_type(&self, b: &Block) -> Option<Type> {
        let Some(tail) = &b.tail else { return Some(Type::Unit) };
        let mark = self.typing.borrow().len();
        for s in &b.stmts {
            if let Stmt::Let { name, ty, init, .. } = s {
                let t = ty.or_else(|| self.type_of(init));
                if let Some(t) = t {
                    self.typing.borrow_mut().push((name.clone(), t));
                }
            }
        }
        let t = self.type_of(tail);
        self.typing.borrow_mut().truncate(mark);
        t
    }

    fn lookup(&self, name: &str) -> Option<&Local> {
        self.scopes.iter().rev().find_map(|s| s.get(name))
    }

    fn block(&mut self, b: &Block, expected: Option<Type>) -> Result<Type, Error> {
        self.scopes.push(HashMap::new());
        let saved = self.next_slot;
        for s in &b.stmts {
            self.stmt(s)?;
        }
        let ty = match &b.tail {
            Some(e) => self.expr(e, expected)?,
            None => Type::Unit,
        };
        // What its value points into, while its own names are in scope.
        // (Every block, so a temporary one's address, reused, finds this.)
        let o = match &b.tail {
            Some(e) if has_ref(ty) => self.origins(e),
            _ => Vec::new(),
        };
        self.tails.insert(b as *const Block as usize, o);
        // A reference to a value declared in this block can't leave it: its
        // slots are reused; nor one into the frame leave the function's body.
        let depth = self.scopes.len() - 1;
        if let (Some(e), true) = (&b.tail, depth == 1 && has_ref(ty)) {
            self.no_frame_refs(e, e.pos)?;
        }
        if let (Some(e), true) = (&b.tail, depth > 1 && has_ref(ty) && self.checks()) {
            for o in self.origins(e) {
                if let Origin::Frame(d, name) = o {
                    if d >= depth {
                        return Err(Error::at(e.pos, format!("this points into `{name}`, which doesn't live past this block"))
                            .help(format!("declare `{name}` before the block, or give the value, not a reference to it")));
                    }
                }
            }
        }
        self.scopes.pop();
        self.next_slot = saved;
        Ok(ty)
    }

    fn stmt(&mut self, s: &Stmt) -> Result<(), Error> {
        let saved = self.here;
        if let Stmt::Let { pos, .. } = s {
            self.here = *pos;
        }
        let r = self.stmt_at(s);
        self.here = saved;
        r
    }

    fn stmt_at(&mut self, s: &Stmt) -> Result<(), Error> {
        match s {
            Stmt::Let { name, mutable, ty, init, pos } if matches!(init.kind, ExprKind::Array(_) | ExprKind::Repeat(..)) => {
                self.let_array(name, *mutable, *ty, init, *pos)?;
            }
            Stmt::Let { name, mutable, ty, init, pos } => {
                if let Some(want) = ty {
                    self.known_type(*want, *pos)?;
                }
                // A struct value: a region of this frame, and a slot with
                // its address.
                if let Some(Type::Val(s, _)) = ty.or_else(|| self.type_of(init)) {
                    let ptr = self.val_region(s, *pos)?;
                    self.value_into(init, s, ptr)?;
                    self.scopes.last_mut().unwrap().insert(name.clone(), Local { slot: ptr, ty: Type::Val(s, *mutable), mutable: *mutable, array: None, origins: Vec::new() });
                    return Ok(());
                }
                let mut t = self.expr(init, *ty)?;
                if let Some(want) = ty {
                    if !want.accepts(t) {
                        return Err(Error::at(*pos, format!("`{name}` is `{}` but is given a `{}`", want.name(), t.name())));
                    }
                    t = *want;
                }
                if t == Type::Unit {
                    return Err(Error::at(*pos, format!("`{name}` would hold no value")));
                }
                if let Type::Val(s, _) = t {
                    return Err(Error::at(*pos, format!("`{name}` holds a `{s}`: write its type, `let {name}: {s} = ..`")));
                }
                let origins = if has_ref(t) { self.origins(init) } else { Vec::new() };
                let slot = self.alloc(t.words(), *pos)?;
                self.store_value(slot, t);
                self.scopes.last_mut().unwrap().insert(name.clone(), Local { slot, ty: t, mutable: *mutable, array: None, origins });
            }
            Stmt::Expr(e) => {
                self.expr(e, None)?;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------- expressions

    /// The type an expression has, without generating code, when it doesn't
    /// depend on the context. Unsuffixed integer literals have none.
    fn type_of(&self, e: &Expr) -> Option<Type> {
        match &e.kind {
            ExprKind::Int(_, t) => *t,
            ExprKind::Bool(_) => Some(Type::Bool),
            ExprKind::Str(_) => Some(Type::Str),
            ExprKind::Path(p) if p.len() == 1 => {
                let pending = self.typing.borrow().iter().rev().find(|l| l.0 == p[0]).map(|l| l.1);
                pending.or_else(|| self.lookup(&p[0]).map(|l| l.ty)).or_else(|| self.consts.get(&p[0]).map(|c| c.1))
            }
            ExprKind::Path(p) if p.len() == 2 && self.structs.contains_key(&p[0]) => Some(Type::U64),
            ExprKind::Path(p) => Type::assoc_const(p).map(|c| c.1),
            ExprKind::Call(p, args) if p.len() == 1 && p[0] == "Some" && !self.fns.contains_key("Some") => {
                self.type_of(args.first()?).map(Type::option)
            }
            ExprKind::Call(p, _) if p.len() == 2 && p[1] == "slice_at" => self.slice_element(&p[0]).map(Type::slice),
            ExprKind::Call(p, _) if p.len() == 2 && p[0] == "sol" && p[1] == "__addr" => Some(Type::U64),
            ExprKind::Call(p, _) if p.last().is_some_and(|l| l == "__str_unchecked") => Some(Type::Str),
            ExprKind::MethodCall(recv, name, _) if matches!(name.as_str(), "is_some" | "is_none" | "is_empty") => {
                let _ = recv;
                Some(Type::Bool)
            }
            ExprKind::MethodCall(recv, name, _) if matches!(name.as_str(), "unwrap" | "expect" | "__some" | "unwrap_or") => {
                match self.type_of(recv)? {
                    Type::Option(t) => Some(*t),
                    _ => None,
                }
            }
            ExprKind::Index(base, _) if matches!(self.type_of(base), Some(Type::Slice(_))) => {
                let Some(Type::Slice(t)) = self.type_of(base) else { unreachable!() };
                Some(*t)
            }
            ExprKind::Field(base, name) => {
                let t = self.type_of(base)?;
                if let Type::Tuple(_) = t {
                    return t.element(name.parse().ok()?).map(|e| e.0);
                }
                self.field_of(t, name, Pos::default()).ok().map(|(_, f)| f.value_in(field_mut(t)))
            }
            ExprKind::Tuple(elems) => {
                let ts: Option<Vec<Type>> = elems.iter().map(|e| self.type_of(e)).collect();
                ts.map(Type::tuple)
            }
            ExprKind::Unary(UnOp::Deref, x) => match self.type_of(x)? {
                Type::Struct(s, _) => Some(Type::Val(s, false)),
                _ => None,
            },
            ExprKind::Unary(UnOp::Ref(true), x) => match self.type_of(x)? {
                Type::Val(s, _) | Type::Struct(s, _) => Some(Type::Struct(s, true)),
                _ => None,
            },
            ExprKind::Unary(_, x) => self.type_of(x),
            ExprKind::StructLit(name, _) => Some(Type::Val(Box::leak(name.clone().into_boxed_str()), false)),
            ExprKind::Binary(op, l, r) => {
                if op.is_comparison() || matches!(op, BinOp::And | BinOp::Or) {
                    Some(Type::Bool)
                } else if matches!(op, BinOp::Shl | BinOp::Shr) {
                    self.type_of(l)
                } else {
                    self.type_of(l).or_else(|| self.type_of(r))
                }
            }
            ExprKind::Assign(..) => Some(Type::Unit),
            ExprKind::Call(path, _) if path.len() == 2 && path[1] == "zeroed" && self.structs.contains_key(&path[0]) => {
                Some(Type::Val(Box::leak(path[0].clone().into_boxed_str()), false))
            }
            ExprKind::Call(path, _) if path.len() == 2 && self.structs.contains_key(&path[0]) => {
                Some(Type::struct_ref(&path[0], true))
            }
            ExprKind::Call(path, _) => {
                let name = path.last()?;
                match name.as_str() {
                    _ if self.fns.contains_key(name) => self.fns.get(name).map(|s| val_rvalue(s.ret)),
                    _ => match builtin(name) {
                        Some(Builtin::Load(bits)) => Some(width_type(bits)),
                        Some(Builtin::Slot | Builtin::Rent(_) | Builtin::RentMinimum | Builtin::Walk("walk_table")) | Some(Builtin::Syscall { returns: true, .. }) => Some(Type::U64),
                        Some(Builtin::Walk(_)) => Some(Type::Bool),
                        _ => Some(Type::Unit),
                    },
                }
            }
            ExprKind::MethodCall(recv, name, _) if matches!(self.type_of(recv), Some(Type::List(_))) => {
                let Some(Type::List(l)) = self.type_of(recv) else { unreachable!() };
                crate::parser::list_result(l, name)
            }
            ExprKind::Index(base, _) if matches!(self.type_of(base), Some(Type::List(_))) => {
                let Some(Type::List(l)) = self.type_of(base) else { unreachable!() };
                crate::parser::list_result(l, "__index")
            }
            ExprKind::MethodCall(recv, name, _) => match name.as_str() {
                "len" | "as_ptr" => Some(Type::U64),
                "unsigned_abs" => self.type_of(recv).map(unsigned_of),
                _ => self.type_of(recv),
            },
            ExprKind::Index(base, _) => Some(self.array_field(base).or_else(|| self.local_array(base).map(|a| (a.0, a.1))).map_or(Type::U8, |a| a.0)),
            ExprKind::Cast(_, t) => Some(*t),
            ExprKind::If(_, then, _) => self.block_type(then),
            ExprKind::Block(b) => self.block_type(b),
            _ => Some(Type::Unit),
        }
    }

    /// Generates code that leaves the expression's value in r0 (and r1).
    fn expr(&mut self, e: &Expr, expected: Option<Type>) -> Result<Type, Error> {
        let saved = self.here;
        self.here = e.pos;
        let r = self.expr_at(e, expected);
        self.here = saved;
        r
    }

    fn expr_at(&mut self, e: &Expr, expected: Option<Type>) -> Result<Type, Error> {
        let pos = e.pos;
        match &e.kind {
            // `mono` makes each a call of an instance.
            ExprKind::Generic(p, ..) => Err(Error::at(pos, format!("internal: `{}::<..>` wasn't made concrete (rattlec::modules::load does)", p.join("::")))),
            ExprKind::Int(v, suffix) => {
                let ty = suffix.or(expected.filter(|t| t.is_int())).unwrap_or(Type::U64);
                if *v > ty.max() {
                    return Err(Error::at(pos, format!("`{v}` doesn't fit `{}`", ty.name())));
                }
                self.load_int(*v, ty);
                Ok(ty)
            }
            ExprKind::Bool(b) => {
                self.emit(sbpf::MOV64_K, R0, 0, 0, *b as i32);
                Ok(Type::Bool)
            }
            ExprKind::Str(s) => {
                let addr = self.string(s);
                self.load_imm(R0, addr);
                self.load_imm(R1, s.len() as u64);
                Ok(if expected == Some(Type::Bytes) { Type::Bytes } else { Type::Str })
            }
            ExprKind::Path(path) => {
                if path.len() == 1 {
                    if let Some(l) = self.lookup(&path[0]).cloned() {
                        if let Some(n) = l.array {
                            return Err(Error::at(pos, format!("`{}` is an array, `[{}; {n}]`; use its elements, `{0}[i]`", path[0], l.ty.name())));
                        }
                        self.load_value(l.slot, l.ty);
                        return Ok(l.ty);
                    }
                    if let Some(&(v, ty)) = self.consts.get(&path[0]) {
                        self.load_int(v, ty);
                        return Ok(ty);
                    }
                }
                if let Some((v, ty)) = Type::assoc_const(path) {
                    self.load_int(v, ty);
                    return Ok(ty);
                }
                if path.len() == 1 && path[0] == "None" {
                    let Some(t @ Type::Option(_)) = expected else {
                        return Err(Error::at(pos, "`None` of what? its type isn't known here").help("write the type: `let x: Option<u64> = None;`"));
                    };
                    for w in 0..t.words() {
                        self.emit(sbpf::MOV64_K, R0 + w as Reg, 0, 0, 0);
                    }
                    return Ok(t);
                }
                if let (2, Some(layout)) = (path.len(), self.structs.get(&path[0])) {
                    if path[1] == "SIZE" {
                        let size = layout.size;
                        self.load_imm(R0, size);
                        return Ok(Type::U64);
                    }
                }
                let help = if path.len() == 1 { self.name_help(&path[0], false) } else { None };
                Err(Error::at(pos, format!("unknown name `{}`", path.join("::"))).maybe_help(help))
            }
            ExprKind::Unary(op, x) => self.unary(*op, x, expected, pos),
            ExprKind::Binary(op, l, r) => self.binary(*op, l, r, expected, pos),
            ExprKind::Assign(place, Some(op), value) if !matches!(place.kind, ExprKind::Path(_)) => {
                match crate::ast::compound_assign(place, *op, value, &|e| self.type_of(e)) {
                    Some(block) => self.expr(&block, Some(Type::Unit)),
                    None => self.assign(place, Some(*op), value, pos),
                }
            }
            ExprKind::Assign(place, op, value) => self.assign(place, *op, value, pos),
            ExprKind::Call(path, args) => {
                self.want_option = expected;
                self.call(path, args, pos)
            }
            ExprKind::MethodCall(recv, name, args) if matches!(self.type_of(recv), Some(Type::List(_))) => {
                let Some(Type::List(l)) = self.type_of(recv) else { unreachable!() };
                self.list(l, name, recv, args, pos)
            }
            ExprKind::MethodCall(recv, name, args) => self.method(recv, name, args, expected, pos),
            ExprKind::Field(base, name) if matches!(self.type_of(base), Some(Type::Tuple(_))) => {
                // A tuple's element: from its local's slots, or from the
                // registers the tuple arrives in.
                let bt = self.type_of(base).unwrap();
                let i: usize = name.parse().map_err(|_| Error::at(pos, format!("a tuple's elements are `.0`, `.1` and so on, not `.{name}`")))?;
                let (et, off) = bt.element(i).ok_or_else(|| Error::at(pos, format!("`{}` has no element {i}", bt.name())))?;
                if let ExprKind::Path(p) = &base.kind {
                    if let Some(l) = self.lookup(&p[0]).cloned() {
                        self.load_value(l.slot + off, et);
                        return Ok(et);
                    }
                }
                self.expr(base, None)?;
                for w in 0..et.words() {
                    if off > 0 {
                        self.emit(sbpf::MOV64_X, R0 + w as Reg, R0 + (off + w) as Reg, 0, 0);
                    }
                }
                Ok(et)
            }
            ExprKind::Tuple(elems) => {
                let want = match expected {
                    Some(Type::Tuple(ts)) if ts.len() == elems.len() => Some(ts),
                    _ => None,
                };
                let start = self.next_slot;
                let mut parts = Vec::new();
                for (i, e) in elems.iter().enumerate() {
                    let t = self.expr(e, want.map(|w| w[i]))?;
                    if !(t.is_int() || matches!(t, Type::Bool | Type::Struct(..))) {
                        return Err(Error::at(e.pos, format!("a tuple holds integers, `bool`s and struct references, not `{}`", t.name())));
                    }
                    let slot = self.alloc(t.words(), e.pos)?;
                    self.store_value(slot, t);
                    parts.push((t, slot));
                }
                let t = Type::tuple(parts.iter().map(|p| p.0).collect());
                if t.words() > 4 {
                    return Err(Error::at(pos, format!("`{}` is more than 4 words", t.name())));
                }
                let mut w = 0;
                for (pt, slot) in parts {
                    for k in 0..pt.words() {
                        self.load(R0 + w as Reg, slot + k);
                        w += 1;
                    }
                }
                self.next_slot = start;
                Ok(t)
            }
            ExprKind::Field(base, name) => self.read_field(base, name, pos),
            ExprKind::StructLit(name, _) => {
                let s = self.struct_name(name, pos)?;
                let ptr = self.val_region(s, pos)?;
                self.value_into(e, s, ptr)?;
                self.load(R0, ptr);
                Ok(Type::Val(s, false))
            }
            ExprKind::Array(_) | ExprKind::Repeat(..) => Err(Error::at(pos, "an array value can only start a `let`: `let a = [0u64; 4];`")),
            ExprKind::Index(base, idx) if self.local_array(base).is_some() => {
                let (t, n, slot, _) = self.local_array(base).unwrap();
                self.local_element(slot, t, n, idx, pos)?;
                if t.is_wide() {
                    self.emit(sbpf::LDXDW, R1, R0, -8, 0);
                }
                self.emit(sbpf::LDXDW, R0, R0, 0, 0);
                Ok(t)
            }
            ExprKind::Index(base, idx) if self.array_field(base).is_some() => {
                let (t, slot) = self.element_address(base, idx, pos)?;
                match t {
                    t if t.is_wide() => {
                        self.emit(sbpf::LDXDW, R1, R0, 8, 0);
                        self.emit(sbpf::LDXDW, R0, R0, 0, 0);
                    }
                    Type::Bool => {
                        self.emit(sbpf::LDXB, R0, R0, 0, 0);
                        self.emit(sbpf::JEQ_K, R0, 0, 1, 0);
                        self.emit(sbpf::MOV64_K, R0, 0, 0, 1);
                    }
                    t => {
                        self.emit(load_opc(t.bits()), R0, R0, 0, 0);
                        self.sign_extend(R0, t);
                    }
                }
                self.next_slot = slot;
                Ok(t)
            }
            ExprKind::Index(base, idx) if matches!(self.type_of(base), Some(Type::Slice(_))) => self.slice_index(base, idx, pos),
            ExprKind::Index(base, idx) if matches!(self.type_of(base), Some(Type::List(_))) => {
                let Some(Type::List(l)) = self.type_of(base) else { unreachable!() };
                self.list(l, "__index", base, std::slice::from_ref(idx), pos)
            }
            ExprKind::Index(base, idx) => {
                let bt = self.expr(base, None)?;
                if bt != Type::Bytes && bt != Type::Str {
                    return Err(Error::at(pos, format!("can't index a `{}`", bt.name())));
                }
                let slot = self.alloc(2, pos)?;
                self.store_value(slot, bt);
                let it = self.expr(idx, Some(Type::U64))?;
                if it != Type::U64 {
                    return Err(Error::at(idx.pos, "an index must be a `usize`"));
                }
                self.load(R1, slot); // pointer
                self.load(R2, slot + 1); // length
                self.check(sbpf::JGT_X, R2, R0, 0, pos, "index out of bounds");
                self.emit(sbpf::ADD64_X, R1, R0, 0, 0);
                self.emit(sbpf::LDXB, R0, R1, 0, 0);
                self.next_slot = slot;
                Ok(Type::U8)
            }
            ExprKind::Cast(x, to) => {
                let from = self.expr(x, None)?;
                // A struct reference casts to its address.
                let int_or_bool = |t: Type| t.is_int() || t == Type::Bool || (matches!(t, Type::Struct(..)) && *to == Type::U64);
                if !to.is_int() || !int_or_bool(from) {
                    return Err(Error::at(pos, format!("can't cast `{}` to `{}`", from.name(), to.name())));
                }
                if to.is_wide() {
                    // The high word: the sign's copies, or zeros.
                    if from.is_signed() && !from.is_wide() {
                        self.emit(sbpf::MOV64_X, R1, R0, 0, 0);
                        self.emit(sbpf::ARSH64_K, R1, 0, 0, 63);
                    } else if !from.is_wide() {
                        self.emit(sbpf::MOV64_K, R1, 0, 0, 0);
                    }
                } else if to.bits() < 64 {
                    // From a 128-bit integer, the low word: r0. Then the
                    // target's width: sign-extended or cut.
                    let from_bits = if from == Type::Bool { 1 } else { from.bits() };
                    if to.is_signed() {
                        if from_bits >= to.bits() && from != *to {
                            self.sign_extend(R0, *to);
                        }
                    } else if from_bits > to.bits() || from.is_signed() {
                        self.truncate(R0, *to);
                    }
                }
                Ok(*to)
            }
            ExprKind::If(cond, then, els) => self.if_expr(cond, then, els.as_deref(), expected, pos),
            ExprKind::While(cond, body) => {
                let (top, end) = (self.new_label(), self.new_label());
                self.place(top);
                self.carried(Some(cond), body);
                self.condition(cond)?;
                self.jump(sbpf::JEQ_K, R0, 0, 0, end);
                self.loops.push((end, top));
                self.block(body, None)?;
                self.loops.pop();
                self.jump(sbpf::JA, 0, 0, 0, top);
                self.place(end);
                Ok(Type::Unit)
            }
            ExprKind::Loop(body) => {
                let (top, end) = (self.new_label(), self.new_label());
                self.place(top);
                self.carried(None, body);
                self.loops.push((end, top));
                self.block(body, None)?;
                self.loops.pop();
                self.jump(sbpf::JA, 0, 0, 0, top);
                self.place(end);
                Ok(Type::Unit)
            }
            ExprKind::Block(b) => self.block(b, expected),
            ExprKind::Break | ExprKind::Continue => {
                let Some(&(end, top)) = self.loops.last() else {
                    return Err(Error::at(pos, "`break` or `continue` outside a loop"));
                };
                let target = if matches!(e.kind, ExprKind::Break) { end } else { top };
                self.jump(sbpf::JA, 0, 0, 0, target);
                Ok(Type::Unit)
            }
            ExprKind::Return(value) => {
                let want = self.ret;
                let ty = match value {
                    Some(v) => self.expr(v, Some(want))?,
                    None => Type::Unit,
                };
                if !want.accepts(ty) {
                    return Err(Error::at(pos, format!("returns `{}` where `{}` is expected", ty.name(), want.name())));
                }
                if let Type::Val(s, _) = want {
                    self.return_value(s, pos)?;
                }
                if let (Some(v), true) = (value, has_ref(want)) {
                    self.no_frame_refs(v, pos)?;
                }
                self.emit(sbpf::EXIT, 0, 0, 0, 0);
                Ok(Type::Unit)
            }
        }
    }

    /// Evaluates a condition, which must be a `bool`, into r0.
    fn condition(&mut self, cond: &Expr) -> Result<(), Error> {
        if matches!(cond.kind, ExprKind::Assign(_, None, _)) {
            return Err(Error::at(cond.pos, "a condition must be a `bool`, not an assignment").help("`=` assigns; to compare, write `==`"));
        }
        let t = self.expr(cond, Some(Type::Bool))?;
        if t != Type::Bool {
            let e = Error::at(cond.pos, format!("a condition must be a `bool`, not `{}`", t.name()));
            return Err(if matches!(cond.kind, ExprKind::Assign(_, None, _)) {
                e.help("`=` assigns; to compare, write `==`")
            } else if t.is_int() {
                e.help("compare it: `x != 0`")
            } else {
                e
            });
        }
        Ok(())
    }

    fn if_expr(
        &mut self,
        cond: &Expr,
        then: &Block,
        els: Option<&Expr>,
        expected: Option<Type>,
        pos: Pos,
    ) -> Result<Type, Error> {
        let (other, end) = (self.new_label(), self.new_label());
        self.condition(cond)?;
        self.jump(sbpf::JEQ_K, R0, 0, 0, other);
        let t1 = self.block(then, expected)?;
        self.jump(sbpf::JA, 0, 0, 0, end);
        self.place(other);
        let t2 = match els {
            // The `then` branch's type decides the `else` branch's, as in
            // Rust: `if c { 5u8 } else { 0 }` is a `u8` in any context.
            Some(e) => self.expr(e, Some(t1).filter(|t| *t != Type::Unit).or(expected))?,
            None => Type::Unit,
        };
        self.place(end);
        // Two struct values: a copy of either is taken, whatever their
        // names allow.
        let (t1, t2) = (val_rvalue(t1), val_rvalue(t2));
        if els.is_some() && t1 != t2 && !ends_in_return(then) {
            let e = Error::at(pos, format!("`if` gives `{}` but `else` gives `{}`", t1.name(), t2.name()));
            return Err(match (t1, t2) {
                (Type::Val(a, _), Type::Struct(b, _)) | (Type::Struct(b, _), Type::Val(a, _)) if a == b => {
                    e.help(format!("read the `{a}` the reference points at with `*`"))
                }
                _ => e,
            });
        }
        Ok(if els.is_some() { t1 } else { Type::Unit })
    }

    fn unary(&mut self, op: UnOp, x: &Expr, expected: Option<Type>, pos: Pos) -> Result<Type, Error> {
        // A negative literal: `-128i8` fits where `128i8` doesn't.
        if let (UnOp::Neg, ExprKind::Int(v, suffix)) = (op, &x.kind) {
            let ty = suffix.or(expected.filter(|t| t.is_int())).unwrap_or(Type::U64);
            if ty.is_signed() {
                if *v > ty.max() + 1 {
                    return Err(Error::at(pos, format!("`-{v}` doesn't fit `{}`", ty.name())));
                }
                self.load_int((*v as i128).wrapping_neg() as u128, ty);
                return Ok(ty);
            }
        }
        if op == UnOp::Deref {
            return match self.expr(x, None)? {
                // The bytes it points at: whoever takes the value copies them.
                Type::Struct(s, _) => Ok(Type::Val(s, false)),
                t => Err(Error::at(pos, format!("`*` reads a struct through a reference, not a `{}`", t.name()))),
            };
        }
        if op == UnOp::Ref(true) {
            let place = matches!(&x.kind, ExprKind::Path(p) if p.len() == 1);
            return match self.expr(x, None)? {
                Type::Val(s, true) if place => Ok(Type::Struct(s, true)),
                Type::Val(s, false) if place => {
                    let ExprKind::Path(p) = &x.kind else { unreachable!() };
                    Err(Error::at(pos, format!("`{}` is not `mut`", p[0])).help(format!("declare it `let mut {}: {s} = ..`", p[0])))
                }
                Type::Val(..) => Err(Error::at(pos, "`&mut` takes a variable, a field or a reference")),
                t @ Type::Struct(_, true) => Ok(t),
                Type::Struct(s, false) => Err(Error::at(pos, format!("this is a `&{s}`, which can't change what it points at"))),
                t => Err(Error::at(pos, format!("`&mut` takes a struct value or reference, not a `{}`", t.name()))),
            };
        }
        let ty = self.expr(x, expected)?;
        match (op, ty) {
            (UnOp::Not, Type::Bool) => self.emit(sbpf::XOR64_K, R0, 0, 0, 1),
            (UnOp::Not, t) if t.is_wide() => {
                self.emit(sbpf::XOR64_K, R0, 0, 0, -1);
                self.emit(sbpf::XOR64_K, R1, 0, 0, -1);
            }
            (UnOp::Not, t) if t.is_int() => {
                self.emit(sbpf::XOR64_K, R0, 0, 0, -1);
                if !t.is_signed() {
                    self.truncate(R0, t);
                }
            }
            (UnOp::Neg, Type::I128) => {
                // -i128::MIN overflows: the high word 2^63, the low one 0.
                let ok = self.new_label();
                self.jump(sbpf::JNE_K, R0, 0, 0, ok);
                self.load_imm(R3, 1 << 63);
                self.check(sbpf::JNE_X, R1, R3, 0, pos, "attempt to negate with overflow");
                self.place(ok);
                self.neg128(R0, R1);
            }
            (UnOp::Neg, t) if t.is_signed() => {
                self.load_imm(R3, t.min_value() as u64);
                self.check(sbpf::JNE_X, R0, R3, 0, pos, "attempt to negate with overflow");
                self.emit(sbpf::MUL64_K, R0, 0, 0, -1);
            }
            (UnOp::Neg, t) => {
                let e = Error::at(pos, format!("`{}` is unsigned and can't be negated", t.name()));
                return Err(if matches!(x.kind, ExprKind::Int(_, None)) { e.help("give the literal a signed type: `-5i64`") } else { e });
            }
            _ => return Err(Error::at(pos, format!("`!` doesn't apply to `{}`", ty.name()))),
        }
        Ok(ty)
    }

    /// Sign-extends a register's low `ty.bits()` bits, for an `i8` to `i32`;
    /// nothing for any other type.
    fn sign_extend(&mut self, reg: Reg, ty: Type) {
        let shift = 64 - ty.bits() as i32;
        if ty.is_signed() && shift > 0 {
            self.emit(sbpf::LSH64_K, reg, 0, 0, shift);
            self.emit(sbpf::ARSH64_K, reg, 0, 0, shift);
        }
    }

    /// A register's value cut to a type's width: sign-extended for a
    /// signed type, its low bits for an unsigned one.
    fn normalize(&mut self, reg: Reg, ty: Type) {
        if ty.is_signed() {
            self.sign_extend(reg, ty);
        } else {
            self.truncate(reg, ty);
        }
    }

    /// `reg = -reg` for a register pair holding a 128-bit integer.
    fn neg128(&mut self, lo: Reg, hi: Reg) {
        self.emit(sbpf::MUL64_K, lo, 0, 0, -1);
        self.emit(sbpf::XOR64_K, hi, 0, 0, -1);
        self.emit(sbpf::JNE_K, lo, 0, 1, 0);
        self.emit(sbpf::ADD64_K, hi, 0, 0, 1);
    }

    /// `reg = |reg|` for a 64-bit signed value, as an unsigned one.
    fn abs64(&mut self, reg: Reg) {
        self.emit(sbpf::JSGE_K, reg, 0, 1, 0);
        self.emit(sbpf::MUL64_K, reg, 0, 0, -1);
    }

    /// `reg = |reg|` for a 128-bit signed value, as an unsigned one.
    fn abs128(&mut self, lo: Reg, hi: Reg) {
        self.emit(sbpf::JSGE_K, hi, 0, 4, 0);
        self.neg128(lo, hi);
    }

    /// Keeps the low `ty.bits()` bits of a register.
    fn truncate(&mut self, reg: Reg, ty: Type) {
        let shift = 64 - ty.bits() as i32;
        if shift > 0 {
            self.emit(sbpf::LSH64_K, reg, 0, 0, shift);
            self.emit(sbpf::RSH64_K, reg, 0, 0, shift);
        }
    }

    fn binary(&mut self, op: BinOp, l: &Expr, r: &Expr, expected: Option<Type>, pos: Pos) -> Result<Type, Error> {
        if matches!(op, BinOp::And | BinOp::Or) {
            // Short-circuit: the right side runs only if it decides the result.
            let end = self.new_label();
            self.condition(l)?;
            let skip_if = if op == BinOp::And { sbpf::JEQ_K } else { sbpf::JNE_K };
            self.jump(skip_if, R0, 0, 0, end);
            self.condition(r)?;
            self.place(end);
            return Ok(Type::Bool);
        }
        // The operands' type: from either side, then from the context.
        let operand = if matches!(op, BinOp::Shl | BinOp::Shr) {
            self.type_of(l).or(if op.is_comparison() { None } else { expected })
        } else {
            self.type_of(l)
                .or_else(|| self.type_of(r))
                .or(if op.is_comparison() { None } else { expected })
        }
        .unwrap_or(Type::U64);
        let lt = self.expr(l, Some(operand))?;
        if lt.is_wide() {
            let both_u64 = self.below_2_64(l) && self.below_2_64(r);
            return self.binary128(op, lt, r, both_u64, pos);
        }
        let slot = self.alloc(1, pos)?;
        self.store(slot, R0);
        let rhs_ty = if matches!(op, BinOp::Shl | BinOp::Shr) { None } else { Some(lt) };
        let rt = self.expr(r, rhs_ty.or(Some(Type::U32)))?;
        if rt.is_wide() && matches!(op, BinOp::Shl | BinOp::Shr) {
            // A 128-bit shift amount: its high word must be zero.
            let what = if op == BinOp::Shl { "attempt to shift left with overflow" } else { "attempt to shift right with overflow" };
            self.check(sbpf::JEQ_K, R1, 0, 0, pos, what);
        }
        self.emit(sbpf::MOV64_X, R2, R0, 0, 0);
        self.load(R1, slot);
        self.next_slot = slot;

        if op.is_comparison() {
            if lt != rt || !(lt.is_int() || lt == Type::Bool) {
                return Err(Error::at(pos, format!("can't compare `{}` with `{}`", lt.name(), rt.name())));
            }
            let s = lt.is_signed();
            let opc = match op {
                BinOp::Eq => sbpf::JEQ_X,
                BinOp::Ne => sbpf::JNE_X,
                BinOp::Lt if s => sbpf::JSLT_X,
                BinOp::Le if s => sbpf::JSLE_X,
                BinOp::Gt if s => sbpf::JSGT_X,
                _ if s => sbpf::JSGE_X,
                BinOp::Lt => sbpf::JLT_X,
                BinOp::Le => sbpf::JLE_X,
                BinOp::Gt => sbpf::JGT_X,
                _ => sbpf::JGE_X,
            };
            self.emit(sbpf::MOV64_K, R0, 0, 0, 1);
            self.emit(opc, R1, R2, 1, 0);
            self.emit(sbpf::MOV64_K, R0, 0, 0, 0);
            return Ok(Type::Bool);
        }
        let bitwise = matches!(op, BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor);
        if matches!(op, BinOp::Shl | BinOp::Shr) {
            if !lt.is_int() || !rt.is_int() {
                return Err(Error::at(pos, "shifts need integers"));
            }
        } else if lt != rt || !(lt.is_int() || (bitwise && lt == Type::Bool)) {
            return Err(Error::at(pos, format!("can't apply `{op:?}` to `{}` and `{}`", lt.name(), rt.name()))
                .help(format!("convert one side with `as`, such as `x as {}`", if lt.bits() >= rt.bits() { lt.name() } else { rt.name() })));
        }
        if lt.is_signed() {
            self.arith_signed(op, lt, pos);
        } else {
            self.arith(op, lt, pos);
        }
        self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
        Ok(lt)
    }

    /// Panics unless r1, a sign-extended result, fits a narrow signed type.
    fn check_fits_signed(&mut self, ty: Type, pos: Pos, what: &str) {
        self.emit(sbpf::MOV64_X, R3, R1, 0, 0);
        self.sign_extend(R3, ty);
        self.check(sbpf::JEQ_X, R3, R1, 0, pos, what);
    }

    /// `r1 = r1 op r2` for a signed `ty` up to 64 bits, sign-extended, with
    /// Rust's checks. May use r0, r3, r4 and r5. sBPF v3 has no signed
    /// division or high multiplication, so those work on magnitudes.
    fn arith_signed(&mut self, op: BinOp, ty: Type, pos: Pos) {
        let narrow = ty.bits() < 64;
        let min = ty.min_value() as u64;
        match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul if narrow => {
                // Exact in 64 bits: the operands are below 2^31 in size.
                let (opc, what) = match op {
                    BinOp::Add => (sbpf::ADD64_X, "attempt to add with overflow"),
                    BinOp::Sub => (sbpf::SUB64_X, "attempt to subtract with overflow"),
                    _ => (sbpf::MUL64_X, "attempt to multiply with overflow"),
                };
                self.emit(opc, R1, R2, 0, 0);
                self.check_fits_signed(ty, pos, what);
            }
            BinOp::Add => {
                // Overflow: both operands' signs differ from the sum's.
                self.emit(sbpf::MOV64_X, R3, R1, 0, 0);
                self.emit(sbpf::ADD64_X, R1, R2, 0, 0);
                self.emit(sbpf::MOV64_X, R4, R3, 0, 0);
                self.emit(sbpf::XOR64_X, R4, R1, 0, 0);
                self.emit(sbpf::MOV64_X, R3, R2, 0, 0);
                self.emit(sbpf::XOR64_X, R3, R1, 0, 0);
                self.emit(sbpf::AND64_X, R3, R4, 0, 0);
                self.check(sbpf::JSGE_K, R3, 0, 0, pos, "attempt to add with overflow");
            }
            BinOp::Sub => {
                // Overflow: the operands' signs differ, and the result's
                // differs from the left one's.
                self.emit(sbpf::MOV64_X, R3, R1, 0, 0);
                self.emit(sbpf::XOR64_X, R3, R2, 0, 0);
                self.emit(sbpf::MOV64_X, R4, R1, 0, 0);
                self.emit(sbpf::SUB64_X, R1, R2, 0, 0);
                self.emit(sbpf::XOR64_X, R4, R1, 0, 0);
                self.emit(sbpf::AND64_X, R3, R4, 0, 0);
                self.check(sbpf::JSGE_K, R3, 0, 0, pos, "attempt to subtract with overflow");
            }
            BinOp::Mul => {
                let what = "attempt to multiply with overflow";
                self.emit(sbpf::MOV64_X, R5, R1, 0, 0);
                self.emit(sbpf::XOR64_X, R5, R2, 0, 0);
                self.abs64(R1);
                self.abs64(R2);
                // The magnitudes' product, checked as for a u64.
                self.emit(sbpf::MOV64_X, R3, R1, 0, 0);
                self.emit(sbpf::MUL64_X, R3, R2, 0, 0);
                self.emit(sbpf::JEQ_K, R1, 0, 7, 0);
                self.emit(sbpf::MOV64_X, R4, R3, 0, 0);
                self.emit(sbpf::DIV64_X, R4, R1, 0, 0);
                self.check(sbpf::JEQ_X, R4, R2, 0, pos, what);
                // At most 2^63 - 1, or 2^63 when negative.
                let (neg, done) = (self.new_label(), self.new_label());
                self.load_imm(R4, 1 << 63);
                self.emit(sbpf::MOV64_X, R1, R3, 0, 0);
                self.jump(sbpf::JSLT_K, R5, 0, 0, neg);
                self.check(sbpf::JLT_X, R1, R4, 0, pos, what);
                self.jump(sbpf::JA, 0, 0, 0, done);
                self.place(neg);
                self.check(sbpf::JLE_X, R1, R4, 0, pos, what);
                self.emit(sbpf::MUL64_K, R1, 0, 0, -1);
                self.place(done);
            }
            BinOp::Div | BinOp::Rem => {
                let (zero, over) = if op == BinOp::Div {
                    ("attempt to divide by zero", "attempt to divide with overflow")
                } else {
                    ("attempt to calculate the remainder with a divisor of zero", "attempt to calculate the remainder with overflow")
                };
                self.check(sbpf::JNE_K, R2, 0, 0, pos, zero);
                // MIN / -1 overflows.
                let ok = self.new_label();
                self.jump(sbpf::JNE_K, R2, 0, -1, ok);
                self.load_imm(R3, min);
                self.check(sbpf::JNE_X, R1, R3, 0, pos, over);
                self.place(ok);
                // The quotient's sign is the operands' signs combined; the
                // remainder's, the dividend's.
                self.emit(sbpf::MOV64_X, R5, R1, 0, 0);
                if op == BinOp::Div {
                    self.emit(sbpf::XOR64_X, R5, R2, 0, 0);
                }
                self.abs64(R1);
                self.abs64(R2);
                self.emit(if op == BinOp::Div { sbpf::DIV64_X } else { sbpf::MOD64_X }, R1, R2, 0, 0);
                self.abs64_sign(R1, R5);
            }
            BinOp::BitAnd => self.emit(sbpf::AND64_X, R1, R2, 0, 0),
            BinOp::BitOr => self.emit(sbpf::OR64_X, R1, R2, 0, 0),
            BinOp::BitXor => self.emit(sbpf::XOR64_X, R1, R2, 0, 0),
            BinOp::Shl | BinOp::Shr => {
                let what = if op == BinOp::Shl { "attempt to shift left with overflow" } else { "attempt to shift right with overflow" };
                // A negative amount is a large one, as unsigned.
                self.load_imm(R3, ty.bits() as u64);
                self.check(sbpf::JLT_X, R2, R3, 0, pos, what);
                if op == BinOp::Shl {
                    self.emit(sbpf::LSH64_X, R1, R2, 0, 0);
                    self.sign_extend(R1, ty);
                } else {
                    self.emit(sbpf::ARSH64_X, R1, R2, 0, 0);
                }
            }
            _ => unreachable!("comparisons and logic are handled by the caller"),
        }
    }

    /// `reg = -reg` when `sign` is negative.
    fn abs64_sign(&mut self, reg: Reg, sign: Reg) {
        self.emit(sbpf::JSGE_K, sign, 0, 1, 0);
        self.emit(sbpf::MUL64_K, reg, 0, 0, -1);
    }

    /// `r1 = r1 op r2` for a `ty`, with Rattle's checks. May use r3 and r4.
    fn arith(&mut self, op: BinOp, ty: Type, pos: Pos) {
        let narrow = ty.bits() < 64;
        match op {
            BinOp::Add => {
                self.emit(sbpf::ADD64_X, R1, R2, 0, 0);
                if narrow {
                    self.load_imm(R3, ty.max() as u64);
                    self.check(sbpf::JLE_X, R1, R3, 0, pos, "attempt to add with overflow");
                } else {
                    // A wrapped sum is smaller than either operand.
                    self.check(sbpf::JGE_X, R1, R2, 0, pos, "attempt to add with overflow");
                }
            }
            BinOp::Sub => {
                self.check(sbpf::JGE_X, R1, R2, 0, pos, "attempt to subtract with overflow");
                self.emit(sbpf::SUB64_X, R1, R2, 0, 0);
            }
            BinOp::Mul => {
                if narrow {
                    // Two operands below 2^32 can't overflow 64 bits.
                    self.emit(sbpf::MUL64_X, R1, R2, 0, 0);
                    self.load_imm(R3, ty.max() as u64);
                    self.check(sbpf::JLE_X, R1, R3, 0, pos, "attempt to multiply with overflow");
                } else {
                    // r3 = r1 * r2 overflowed iff r1 != 0 and r3 / r1 != r2.
                    self.emit(sbpf::MOV64_X, R3, R1, 0, 0);
                    self.emit(sbpf::MUL64_X, R3, R2, 0, 0);
                    self.emit(sbpf::JEQ_K, R1, 0, 7, 0);
                    self.emit(sbpf::MOV64_X, R4, R3, 0, 0);
                    self.emit(sbpf::DIV64_X, R4, R1, 0, 0);
                    self.check(sbpf::JEQ_X, R4, R2, 0, pos, "attempt to multiply with overflow");
                    self.emit(sbpf::MOV64_X, R1, R3, 0, 0);
                }
            }
            BinOp::Div | BinOp::Rem => {
                let what = if op == BinOp::Div { "attempt to divide by zero" } else { "attempt to calculate the remainder with a divisor of zero" };
                self.check(sbpf::JNE_K, R2, 0, 0, pos, what);
                let opc = if op == BinOp::Div { sbpf::DIV64_X } else { sbpf::MOD64_X };
                self.emit(opc, R1, R2, 0, 0);
            }
            BinOp::BitAnd => self.emit(sbpf::AND64_X, R1, R2, 0, 0),
            BinOp::BitOr => self.emit(sbpf::OR64_X, R1, R2, 0, 0),
            BinOp::BitXor => self.emit(sbpf::XOR64_X, R1, R2, 0, 0),
            BinOp::Shl | BinOp::Shr => {
                let what = if op == BinOp::Shl { "attempt to shift left with overflow" } else { "attempt to shift right with overflow" };
                self.load_imm(R3, ty.bits() as u64);
                self.check(sbpf::JLT_X, R2, R3, 0, pos, what);
                let opc = if op == BinOp::Shl { sbpf::LSH64_X } else { sbpf::RSH64_X };
                self.emit(opc, R1, R2, 0, 0);
                if op == BinOp::Shl {
                    self.truncate(R1, ty);
                }
            }
            _ => unreachable!("comparisons and logic are handled by the caller"),
        }
    }

    /// `r1 = r1 op r2`, wrapping at the type's width, as `wrapping_*` does.
    fn wrapping(&mut self, op: BinOp, ty: Type) {
        let opc = match op {
            BinOp::Add => sbpf::ADD64_X,
            BinOp::Sub => sbpf::SUB64_X,
            _ => sbpf::MUL64_X,
        };
        self.emit(opc, R1, R2, 0, 0);
        self.normalize(R1, ty);
    }

    fn assign(&mut self, place: &Expr, op: Option<BinOp>, value: &Expr, pos: Pos) -> Result<Type, Error> {
        // A struct value copied over a variable, a field holding one, or
        // what a `&mut` points at: the value first, into a copy, so that it
        // can read the place it replaces.
        let target = match (&place.kind, self.type_of(place)) {
            (ExprKind::Unary(UnOp::Deref, r), _) => Some(Some(r.as_ref())),
            (ExprKind::Field(..), Some(Type::Struct(..))) if self.embedded(place) => Some(None),
            (ExprKind::Path(p), Some(Type::Val(..))) if p.len() == 1 && self.lookup(&p[0]).is_some() => Some(None),
            _ => None,
        };
        if let Some(deref) = target {
            if op.is_some() {
                return Err(Error::at(pos, "a struct value can only be assigned with `=`"));
            }
            let s = match self.type_of(deref.unwrap_or(place)) {
                Some(Type::Struct(s, _) | Type::Val(s, _)) => s,
                _ => return Err(Error::at(pos, "`*` assigns through a struct reference")),
            };
            let mark = self.next_slot;
            let size = self.val_size(s, pos)?;
            let tmp = self.val_region(s, pos)?;
            self.value_into(value, s, tmp)?;
            match self.expr(deref.unwrap_or(place), None)? {
                Type::Struct(_, true) | Type::Val(_, true) => {}
                Type::Val(..) => {
                    let ExprKind::Path(p) = &place.kind else { unreachable!() };
                    return Err(Error::at(pos, format!("`{}` is not `mut`", p[0])).help(format!("declare it `let mut {}`", p[0])));
                }
                _ => return Err(Error::at(pos, format!("writing a `{s}` here needs a `&mut {s}`"))),
            }
            self.emit(sbpf::MOV64_X, R1, R0, 0, 0);
            self.load(R2, tmp);
            self.copy_bytes(size);
            self.next_slot = mark;
            return Ok(Type::Unit);
        }
        // A tuple's element, in a local's slots.
        if let ExprKind::Field(base, name) = &place.kind {
            if let Some(bt @ Type::Tuple(_)) = self.type_of(base) {
                let local = match &base.kind {
                    ExprKind::Path(p) if p.len() == 1 => self.lookup(&p[0]).cloned().map(|l| (l, p)),
                    _ => None,
                };
                let Some((local, p)) = local else {
                    return Err(Error::at(pos, "can only assign to an element of a tuple variable"));
                };
                let i: usize = name.parse().map_err(|_| Error::at(pos, format!("a tuple's elements are `.0`, `.1` and so on, not `.{name}`")))?;
                let (et, off) = bt.element(i).ok_or_else(|| Error::at(pos, format!("`{}` has no element {i}", bt.name())))?;
                if !local.mutable {
                    return Err(Error::at(pos, format!("`{}` is not `mut`", p[0])).help(format!("declare it `let mut {}`", p[0])));
                }
                let e = match op {
                    None => value.clone(),
                    Some(op) => Expr { kind: ExprKind::Binary(op, Box::new(place.clone()), Box::new(value.clone())), pos },
                };
                let t = self.expr(&e, Some(et))?;
                if !et.accepts(t) {
                    return Err(Error::at(pos, format!("`{}.{i}` is `{}` but is given a `{}`", p[0], et.name(), t.name())));
                }
                self.store_value(local.slot + off, et);
                if has_ref(et) {
                    self.holds(&p[0], value, pos)?;
                }
                return Ok(Type::Unit);
            }
        }
        if let ExprKind::Field(base, name) = &place.kind {
            return self.write_field(place, base, name, op, value, pos);
        }
        if let ExprKind::Index(array, idx) = &place.kind {
            if let Some(Type::List(l)) = self.type_of(array) {
                let value = match op {
                    None => value.clone(),
                    Some(op) => Expr { kind: ExprKind::Binary(op, Box::new(place.clone()), Box::new(value.clone())), pos },
                };
                return self.list(l, "__set", array, &[(**idx).clone(), value], pos);
            }
            if let Some((vt, n, slot, mutable)) = self.local_array(array) {
                let ExprKind::Path(p) = &array.kind else { unreachable!("a local") };
                if !mutable {
                    return Err(Error::at(pos, format!("`{}` is not `mut`", p[0])).help(format!("declare it `let mut {}`", p[0])));
                }
                let t = match op {
                    None => self.expr(value, Some(vt))?,
                    Some(op) => {
                        let combined = Expr { kind: ExprKind::Binary(op, Box::new(place.clone()), Box::new(value.clone())), pos };
                        self.expr(&combined, Some(vt))?
                    }
                };
                if !vt.accepts(t) {
                    return Err(Error::at(pos, format!("`{}` holds `{}`s but is given a `{}`", p[0], vt.name(), t.name())));
                }
                let tmp = self.alloc(2, pos)?;
                self.store_value(tmp, vt);
                self.local_element(slot, vt, n, idx, pos)?;
                self.load(R3, tmp);
                self.emit(sbpf::STXDW, R0, R3, 0, 0);
                if vt.is_wide() {
                    self.load(R4, tmp + 1);
                    self.emit(sbpf::STXDW, R0, R4, -8, 0);
                }
                self.next_slot = tmp;
                return Ok(Type::Unit);
            }
            return self.write_element(place, array, idx, op, value, pos);
        }
        let ExprKind::Path(path) = &place.kind else {
            return Err(Error::at(pos, "can only assign to a variable or a struct's field"));
        };
        let local = match (path.len(), self.lookup(&path[0]).cloned()) {
            (1, Some(l)) => l,
            _ => {
                let help = if path.len() == 1 { self.name_help(&path[0], false) } else { None };
                return Err(Error::at(pos, format!("unknown variable `{}`", path.join("::"))).maybe_help(help));
            }
        };
        if local.array.is_some() {
            return Err(Error::at(pos, format!("`{}` is an array; assign its elements, `{0}[i] = ..`", path[0])));
        }
        if !local.mutable {
            return Err(Error::at(pos, format!("`{}` is not `mut`", path[0]))
                .help(format!("declare it `let mut {}` to change it (a parameter: `mut {0}: ..`)", path[0])));
        }
        match op {
            None => {
                let t = self.expr(value, Some(local.ty))?;
                if !local.ty.accepts(t) {
                    return Err(Error::at(pos, format!("`{}` is `{}` but is given a `{}`", path[0], local.ty.name(), t.name())));
                }
                self.store_value(local.slot, t);
                if has_ref(local.ty) {
                    self.holds(&path[0], value, pos)?;
                }
            }
            Some(op) => {
                let combined = Expr {
                    kind: ExprKind::Binary(op, Box::new(place.clone()), Box::new(value.clone())),
                    pos,
                };
                let t = self.expr(&combined, Some(local.ty))?;
                self.store_value(local.slot, t);
            }
        }
        Ok(Type::Unit)
    }

    /// Evaluates arguments into temporaries, then loads them into r1..r5.
    fn args(&mut self, args: &[Expr], types: &[Option<Type>], pos: Pos) -> Result<Vec<Type>, Error> {
        self.args_with(args, types, None, pos)
    }

    /// `args`, with `hidden`, a slot holding a word, passed before them:
    /// the address a struct value is returned to. A struct value is passed
    /// as the address of a copy in this frame; a struct value where a
    /// reference is expected, as the address of its own bytes.
    fn args_with(&mut self, args: &[Expr], types: &[Option<Type>], hidden: Option<usize>, pos: Pos) -> Result<Vec<Type>, Error> {
        let mut slots = Vec::new();
        let mut tys = Vec::new();
        // Copies (and values read in place) must outlive the call, and an
        // inlined body's slots come after these.
        let mut keep = false;
        for (a, want) in args.iter().zip(types) {
            let t = match want {
                Some(Type::Val(s, _)) => {
                    keep = true;
                    let ptr = self.val_region(s, a.pos)?;
                    self.value_into(a, s, ptr)?;
                    self.load(R0, ptr);
                    Type::Val(s, false)
                }
                Some(Type::Struct(s, m)) if matches!(self.type_of(a), Some(Type::Val(..))) => {
                    keep = true;
                    if *m {
                        return Err(Error::at(a.pos, format!("this needs a `&mut {s}`: pass `&mut` and a `let mut` variable")));
                    }
                    match self.expr(a, None)? {
                        Type::Val(v, _) if v == *s => Type::struct_ref(s, false),
                        t => return Err(Error::at(a.pos, format!("expected `&{s}`, found `{}`", t.name()))),
                    }
                }
                _ => {
                    let t = self.expr(a, *want)?;
                    if let Type::Val(s, _) = t {
                        let e = Error::at(a.pos, format!("a `{s}` value can't go here"));
                        return Err(match want {
                            Some(w) => e.help(format!("expected `{}`", w.name())),
                            None => e,
                        });
                    }
                    t
                }
            };
            if let Some(w) = want {
                if !w.accepts(t) {
                    return Err(Error::at(a.pos, format!("expected `{}`, found `{}`", w.name(), t.name())));
                }
            }
            let slot = self.alloc(t.words().max(1), a.pos)?;
            self.store_value(slot, t);
            slots.push(slot);
            tys.push(t);
        }
        let first_arg = slots.first().copied();
        if let Some(h) = hidden {
            slots.insert(0, h);
            tys.insert(0, Type::U64);
        }
        let words: usize = tys.iter().map(|t| t.words()).sum();
        if words > MAX_ARG_WORDS {
            return Err(Error::at(pos, format!("a call can pass at most {MAX_ARG_WORDS} words of arguments")));
        }
        // Up to five words go in r1..r5. Past that, words 4.. go in a block
        // of this frame, the first at the highest address, and r5 points
        // at it: the callee reads word 4 + k at r5 - 8k.
        let extra = if words > 5 { Some(self.alloc(words - 4, pos)?) } else { None };
        let mut word = 0;
        for (slot, t) in slots.iter().zip(&tys) {
            for w in 0..t.words() {
                match extra {
                    Some(block) if word >= 4 => {
                        self.load(R0, slot + w);
                        self.store(block + word - 4, R0);
                    }
                    _ => self.load(R1 + word as Reg, slot + w),
                }
                word += 1;
            }
        }
        if let Some(block) = extra {
            self.frame_addr(R5, block, block, words - 4);
        }
        match first_arg {
            Some(first) if !keep => self.next_slot = first,
            _ => {}
        }
        if hidden.is_some() {
            tys.remove(0);
        }
        Ok(tys)
    }

    fn call(&mut self, path: &[String], args: &[Expr], pos: Pos) -> Result<Type, Error> {
        let name = path.last().unwrap();
        if path.len() == 1 && name == "Some" && !self.fns.contains_key("Some") {
            if args.len() != 1 {
                return Err(Error::at(pos, "`Some` holds one value"));
            }
            let want = match self.want_option {
                Some(Type::Option(t)) => Some(*t),
                _ => None,
            };
            let t = self.expr(&args[0], want)?;
            let t = match want {
                Some(w) if w.accepts(t) => w,
                _ => t,
            };
            let ot = Type::option(t);
            if matches!(t, Type::Unit | Type::Tuple(_) | Type::Option(_) | Type::Val(..)) || ot.words() > 4 {
                return Err(Error::at(pos, format!("`Option<{}>` is not supported", t.name())));
            }
            // The value moves up a register; r0 says `Some`.
            for w in (0..t.words()).rev() {
                self.emit(sbpf::MOV64_X, R0 + w as Reg + 1, R0 + w as Reg, 0, 0);
            }
            self.emit(sbpf::MOV64_K, R0, 0, 0, 1);
            return Ok(ot);
        }
        // `T::slice_at(address, len)`: a `&[T]` of `len` elements at `address`.
        if path.len() == 2 && path[1] == "slice_at" {
            let Some(elem) = self.slice_element(&path[0]) else {
                return Err(Error::at(pos, format!("`{}::slice_at`: `{}` isn't an integer, `bool`, `Pubkey` or struct type", path[0], path[0])));
            };
            if args.len() != 2 {
                return Err(Error::at(pos, format!("`{}::slice_at` takes an address and a length", path[0])));
            }
            let size = self.element_size(elem);
            if size == 0 {
                return Err(Error::at(pos, format!("`{}` has no fields, so a slice of them would have no size", path[0])));
            }
            // Indexing multiplies by the size as a 32-bit immediate.
            if size >= 1 << 31 {
                return Err(Error::at(pos, format!("`{}` is too big to be an element", path[0])));
            }
            let slot = self.alloc(1, pos)?;
            for (k, a) in args.iter().enumerate() {
                let t = self.expr(a, Some(Type::U64))?;
                if t != Type::U64 {
                    return Err(Error::at(a.pos, "an address and a length are `u64`s"));
                }
                if k == 0 {
                    self.store(slot, R0);
                }
            }
            self.emit(sbpf::MOV64_X, R2, R0, 0, 0);
            self.load(R1, slot);
            self.next_slot = slot;
            // The elements must end where the address space does.
            if size > 1 {
                self.load_imm(R3, u64::MAX / size);
                self.check(sbpf::JLE_X, R2, R3, 0, pos, "slice too long");
            }
            self.emit(sbpf::MOV64_X, R3, R2, 0, 0);
            if size > 1 {
                self.emit(sbpf::MUL64_K, R3, 0, 0, size as i32);
            }
            self.emit(sbpf::ADD64_X, R3, R1, 0, 0);
            self.check(sbpf::JGE_X, R3, R1, 0, pos, "slice too long");
            self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
            self.emit(sbpf::MOV64_X, R1, R2, 0, 0);
            return Ok(Type::slice(elem));
        }
        // For a list's methods (`list_expr`): stops the program with the
        // message unless the condition holds, and a list's address.
        if path.len() == 2 && path[0] == "sol" && name == "__assert" {
            let msg = match args {
                [_, Expr { kind: ExprKind::Str(m), .. }] => m,
                _ => return Err(Error::at(pos, "`sol` has no `__assert`")),
            };
            self.expr(&args[0], Some(Type::Bool))?;
            let msg = String::from_utf8_lossy(msg).into_owned();
            self.check(sbpf::JNE_K, R0, 0, 0, pos, &msg);
            return Ok(Type::Unit);
        }
        if path.len() == 2 && path[0] == "sol" && name == "__addr" {
            let [list] = args else { return Err(Error::at(pos, "`sol` has no `__addr`")) };
            self.expr(list, None)?;
            return Ok(Type::U64);
        }
        // The bytes of a `&[u8]` as a `&str`, unchecked: for generated code
        // that has checked them.
        if name == "__str_unchecked" {
            let t = self.expr(&args[0], Some(Type::Bytes))?;
            if t != Type::Bytes {
                return Err(Error::at(pos, "`__str_unchecked` takes a `&[u8]`"));
            }
            return Ok(Type::Str);
        }
        // `S::zeroed()`: a struct value, all its bytes 0.
        if path.len() == 2 && path[1] == "zeroed" && self.structs.contains_key(&path[0]) {
            if !args.is_empty() {
                return Err(Error::at(pos, format!("`{}::zeroed` takes no arguments", path[0])));
            }
            let s = self.struct_name(&path[0], pos)?;
            let size = self.val_size(s, pos)?;
            let ptr = self.val_region(s, pos)?;
            self.load(R1, ptr);
            self.zero_bytes(size);
            self.load(R0, ptr);
            return Ok(Type::Val(s, false));
        }
        // `S::at(address)`: a `&mut S` over the bytes at `address`.
        if path.len() == 2 && self.structs.contains_key(&path[0]) {
            if path[1] != "at" {
                return Err(Error::at(pos, format!("`{}` has no `{}`; `{}::at(address)` makes a reference", path[0], path[1], path[0])));
            }
            if args.len() != 1 {
                return Err(Error::at(pos, format!("`{}::at` takes an address", path[0])));
            }
            let t = self.expr(&args[0], Some(Type::U64))?;
            if t != Type::U64 {
                return Err(Error::at(args[0].pos, "an address must be a `u64`"));
            }
            return Ok(Type::struct_ref(&path[0], true));
        }
        // A builtin: `sol::log(..)`, or `log(..)` after `use sol::log`.
        let is_builtin = (path.len() == 2 && path[0] == BUILTIN_MODULE)
            || (path.len() == 1 && self.imports.contains_key(name) && !self.fns.contains_key(name));
        if is_builtin {
            let b = builtin(name).ok_or_else(|| {
                Error::at(pos, format!("`{BUILTIN_MODULE}` has no `{name}`")).maybe_help(crate::error::did_you_mean(name, BUILTIN_NAMES))
            })?;
            return self.call_builtin(b, args, pos);
        }
        if path.len() != 1 {
            return Err(Error::at(pos, format!("unknown function `{}`", path.join("::"))));
        }
        let sig = self.fns.get(name).ok_or_else(|| Error::at(pos, format!("unknown function `{name}`")).maybe_help(self.name_help(name, true)))?;
        let (params, ret) = (sig.params.clone(), sig.ret);
        if params.len() != args.len() {
            return Err(Error::at(pos, format!("`{name}` takes {} arguments but is given {}", params.len(), args.len())));
        }
        let wants: Vec<Option<Type>> = params.iter().map(|t| Some(*t)).collect();
        // A struct value comes back in a region of this frame, whose
        // address goes first.
        let hidden = match ret {
            Type::Val(s, _) => Some(self.val_region(s, pos)?),
            _ => None,
        };
        self.args_with(args, &wants, hidden, pos)?;
        if self.checks() {
            for (j, (a, want)) in args.iter().zip(&params).enumerate() {
                if !has_ref(*want) {
                    continue;
                }
                for o in self.arg_origins(a) {
                    match o {
                        Origin::Frame(_, n) => self.frame_calls.push((name.to_string(), j, a.pos, n)),
                        Origin::Param(k) => self.flows.push((self.cur_fn.clone(), k, name.to_string(), j)),
                    }
                }
            }
        }
        if let Some(f) = self.inline.get(name).cloned() {
            return self.inline_body(&f);
        }
        self.call_fn(name);
        if let Some(ptr) = hidden {
            self.load(R0, ptr);
        }
        Ok(val_rvalue(ret))
    }

    /// The body of `f` in place of a call to it, its arguments already in
    /// r1..r5: as `function` does, it stores them in slots (of this frame)
    /// and runs the body in a scope of its own, which sees only its
    /// parameters, leaving the result in r0 (and r1) as a return would.
    fn inline_body(&mut self, f: &FnDef) -> Result<Type, Error> {
        let scopes = std::mem::replace(&mut self.scopes, vec![HashMap::new()]);
        let loops = std::mem::take(&mut self.loops);
        let ret = std::mem::replace(&mut self.ret, f.ret);
        let next_slot = self.next_slot;
        let result = (|| {
            let mut word = 0;
            for p in &f.params {
                // Inlining follows a build that checked the references.
                let origins = Vec::new();
                let slot = self.alloc(p.ty.words(), p.pos)?;
                for w in 0..p.ty.words() {
                    self.store(slot + w, R1 + word as Reg);
                    word += 1;
                }
                self.scopes[0].insert(p.name.clone(), Local { slot, ty: p.ty, mutable: p.mutable, array: None, origins });
            }
            self.block(&f.body, Some(f.ret))
        })();
        self.scopes = scopes;
        self.loops = loops;
        self.ret = ret;
        self.next_slot = next_slot;
        result?;
        Ok(f.ret)
    }

    fn call_builtin(&mut self, b: Builtin, args: &[Expr], pos: Pos) -> Result<Type, Error> {
        let (wants, syscall): (Vec<Option<Type>>, &str) = match b {
            Builtin::Log => (vec![None], "sol_log_"),
            Builtin::LogU64 => (vec![Some(Type::U64); 5], "sol_log_64_"),
            Builtin::Abort => (vec![], "abort"),
            Builtin::Load(bits) => {
                // Reads memory, such as the input region; the VM checks the address.
                if args.len() != 1 {
                    return Err(Error::at(pos, "this builtin takes 1 argument"));
                }
                let t = self.expr(&args[0], Some(Type::U64))?;
                if t != Type::U64 {
                    return Err(Error::at(args[0].pos, "an address must be a `u64`"));
                }
                let opc = match bits {
                    8 => sbpf::LDXB,
                    16 => sbpf::LDXH,
                    32 => sbpf::LDXW,
                    _ => sbpf::LDXDW,
                };
                if bits == 128 {
                    // Little-endian: the low word first.
                    self.emit(sbpf::LDXDW, R1, R0, 8, 0);
                }
                self.emit(opc, R0, R0, 0, 0);
                return Ok(width_type(bits));
            }
            Builtin::Rent(off) => {
                // The rent sysvar is 24 bytes: lamports per byte-year, the
                // exemption threshold (an f64) and the burn percentage.
                if !args.is_empty() {
                    return Err(Error::at(pos, "the rent sysvar's words take no arguments"));
                }
                let base = self.alloc(3, pos)?;
                self.frame_addr(R1, base + 2, base, 3);
                self.frame_syscall("sol_get_rent_sysvar", base + 2, base);
                self.load(R0, base + 2 - (off as usize / 8));
                self.next_slot = base;
                return Ok(Type::U64);
            }
            Builtin::Sha256 => {
                if args.len() != 2 {
                    return Err(Error::at(pos, "`sha256` takes the bytes and the address of 32 bytes for the digest"));
                }
                // sol_sha256 takes an array of (address, length) slices.
                let base = self.alloc(2, pos)?;
                let t = self.expr(&args[0], Some(Type::Bytes))?;
                if !matches!(t, Type::Bytes | Type::Str) {
                    return Err(Error::at(args[0].pos, format!("`sha256` hashes a `&[u8]` or `&str`, not a `{}`", t.name())));
                }
                self.store(base + 1, R0);
                self.store(base, R1);
                let t = self.expr(&args[1], Some(Type::U64))?;
                if t != Type::U64 {
                    return Err(Error::at(args[1].pos, "the digest's address must be a `u64`"));
                }
                self.emit(sbpf::MOV64_X, R3, R0, 0, 0);
                self.frame_addr(R1, base + 1, base, 2);
                self.emit(sbpf::MOV64_K, R2, 0, 0, 1);
                self.frame_syscall("sol_sha256", base + 1, base);
                self.next_slot = base;
                return Ok(Type::Unit);
            }
            Builtin::Walk(name) => {
                if !args.is_empty() {
                    return Err(Error::at(pos, format!("`{name}` takes no arguments")));
                }
                let e = crate::parser::walk_expr(name, pos)?;
                return self.expr(&e, None);
            }
            Builtin::RentMinimum => {
                if args.len() != 1 {
                    return Err(Error::at(pos, "`rent_minimum` takes an account's data length"));
                }
                let e = crate::parser::rent_minimum_expr(args[0].clone())?;
                let t = self.expr(&e, Some(Type::U64))?;
                return Ok(t);
            }
            Builtin::Slot => {
                // The clock sysvar is 40 bytes; its first word is the slot.
                // Read it into five stack slots, whose lowest address is the
                // struct's start.
                if !args.is_empty() {
                    return Err(Error::at(pos, "`slot` takes no arguments"));
                }
                let base = self.alloc(5, pos)?;
                self.frame_addr(R1, base + 4, base, 5);
                self.frame_syscall("sol_get_clock_sysvar", base + 4, base);
                self.load(R0, base + 4);
                self.next_slot = base;
                return Ok(Type::U64);
            }
            Builtin::Syscall { name, args: count, returns } => {
                if args.len() != count {
                    return Err(Error::at(pos, format!("this builtin takes {count} arguments")));
                }
                self.args(args, &vec![Some(Type::U64); count], pos)?;
                self.syscall(name);
                return Ok(if returns { Type::U64 } else { Type::Unit });
            }
            Builtin::Store(bits) => {
                // Writes memory; the VM refuses writes to read-only regions.
                let value_ty = width_type(bits);
                if args.len() != 2 {
                    return Err(Error::at(pos, "this builtin takes 2 arguments"));
                }
                self.args(args, &[Some(Type::U64), Some(value_ty)], pos)?;
                let opc = match bits {
                    8 => sbpf::STXB,
                    16 => sbpf::STXH,
                    32 => sbpf::STXW,
                    _ => sbpf::STXDW,
                };
                self.emit(opc, R1, R2, 0, 0);
                if bits == 128 {
                    self.emit(sbpf::STXDW, R1, R3, 8, 0);
                }
                return Ok(Type::Unit);
            }
        };
        if args.len() != wants.len() {
            return Err(Error::at(pos, format!("this builtin takes {} arguments", wants.len())));
        }
        let tys = self.args(args, &wants, pos)?;
        if matches!(b, Builtin::Log) && !matches!(tys[0], Type::Str | Type::Bytes) {
            return Err(Error::at(pos, "`log` takes a `&str` or `&[u8]`"));
        }
        self.syscall(syscall);
        Ok(Type::Unit)
    }

    fn method(&mut self, recv: &Expr, name: &str, args: &[Expr], expected: Option<Type>, pos: Pos) -> Result<Type, Error> {
        match name {
            "abs" | "unsigned_abs" if args.is_empty() => {
                let want = self.type_of(recv).or(expected.filter(|_| name == "abs"));
                let t = self.expr(recv, want)?;
                if !t.is_signed() {
                    return Err(Error::at(pos, format!("`{name}` is for signed integers, and this is a `{}`", t.name())));
                }
                if name == "abs" {
                    // |MIN| doesn't fit.
                    if t.is_wide() {
                        let ok = self.new_label();
                        self.jump(sbpf::JNE_K, R0, 0, 0, ok);
                        self.load_imm(R3, 1 << 63);
                        self.check(sbpf::JNE_X, R1, R3, 0, pos, "attempt to negate with overflow");
                        self.place(ok);
                    } else {
                        self.load_imm(R3, t.min_value() as u64);
                        self.check(sbpf::JNE_X, R0, R3, 0, pos, "attempt to negate with overflow");
                    }
                }
                if t.is_wide() {
                    self.abs128(R0, R1);
                } else {
                    self.abs64(R0);
                }
                Ok(if name == "abs" { t } else { unsigned_of(t) })
            }
            "as_ptr" if args.is_empty() => {
                // The address of a string's or slice's first byte.
                let t = self.expr(recv, None)?;
                if !matches!(t, Type::Str | Type::Bytes | Type::Slice(_)) {
                    return Err(Error::at(pos, format!("`{}` has no `as_ptr`", t.name())));
                }
                Ok(Type::U64)
            }
            "len" if args.is_empty() && self.local_array(recv).is_some() => {
                let n = self.local_array(recv).unwrap().1;
                self.load_imm(R0, n);
                Ok(Type::U64)
            }
            "len" if args.is_empty() && self.array_field(recv).is_some() => {
                let (_, n) = self.array_field(recv).unwrap();
                self.load_imm(R0, n);
                Ok(Type::U64)
            }
            "is_some" | "is_none" | "unwrap" | "__some" | "expect" | "unwrap_or" if matches!(self.type_of(recv), Some(Type::Option(_))) => {
                self.option_method(recv, name, args, pos)
            }
            "is_empty" if args.is_empty() => {
                let t = self.expr(recv, None)?;
                if !matches!(t, Type::Str | Type::Bytes | Type::Slice(_)) {
                    return Err(Error::at(pos, format!("`{}` has no `is_empty`", t.name())));
                }
                self.emit(sbpf::MOV64_K, R0, 0, 0, 1);
                self.emit(sbpf::JEQ_K, R1, 0, 1, 0);
                self.emit(sbpf::MOV64_K, R0, 0, 0, 0);
                Ok(Type::Bool)
            }
            "len" if args.is_empty() && matches!(self.type_of(recv), Some(Type::Slice(_))) => {
                self.expr(recv, None)?;
                self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
                Ok(Type::U64)
            }
            "len" if args.is_empty() => {
                let t = self.expr(recv, None)?;
                if !matches!(t, Type::Str | Type::Bytes) {
                    return Err(Error::at(pos, format!("`{}` has no `len`", t.name())));
                }
                self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
                Ok(Type::U64)
            }
            "wrapping_add" | "wrapping_sub" | "wrapping_mul" | "min" | "max" if args.len() == 1 => {
                let ty = self.type_of(recv).or_else(|| self.type_of(&args[0])).or(expected).unwrap_or(Type::U64);
                let t = self.expr(recv, Some(ty))?;
                if t.is_wide() {
                    return self.method128(name, t, &args[0], pos);
                }
                let slot = self.alloc(1, pos)?;
                self.store(slot, R0);
                let u = self.expr(&args[0], Some(t))?;
                if t != u || !t.is_int() {
                    return Err(Error::at(pos, format!("`{name}` needs two integers of the same type")));
                }
                self.emit(sbpf::MOV64_X, R2, R0, 0, 0);
                self.load(R1, slot);
                self.next_slot = slot;
                match name {
                    "wrapping_add" => self.wrapping(BinOp::Add, t),
                    "wrapping_sub" => self.wrapping(BinOp::Sub, t),
                    "wrapping_mul" => self.wrapping(BinOp::Mul, t),
                    "min" => {
                        self.emit(if t.is_signed() { sbpf::JSLE_X } else { sbpf::JLE_X }, R1, R2, 1, 0);
                        self.emit(sbpf::MOV64_X, R1, R2, 0, 0);
                    }
                    _ => {
                        self.emit(if t.is_signed() { sbpf::JSGE_X } else { sbpf::JGE_X }, R1, R2, 1, 0);
                        self.emit(sbpf::MOV64_X, R1, R2, 0, 0);
                    }
                }
                self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
                Ok(t)
            }
            _ => Err(Error::at(pos, format!("method `{name}` is not supported yet")).maybe_help(crate::error::did_you_mean(
                name,
                ["len", "as_ptr", "wrapping_add", "wrapping_sub", "wrapping_mul", "min", "max", "abs", "unsigned_abs"],
            ))),
        }
    }
}

// ---------------------------------------------------------------- errors

impl Gen {
    /// A suggestion for an unknown name: the import a builtin needs, or the
    /// closest name in scope.
    fn name_help(&self, name: &str, call: bool) -> Option<String> {
        if call && builtin(name).is_some() {
            return Some(format!("`{name}` is a builtin: add `use {BUILTIN_MODULE}::{name};` or write `{BUILTIN_MODULE}::{name}`"));
        }
        let mut names: Vec<&str> = self.scopes.iter().flat_map(|s| s.keys().map(String::as_str)).collect();
        names.extend(self.consts.keys().map(String::as_str));
        if call {
            names.extend(self.fns.keys().map(String::as_str));
            names.extend(BUILTIN_NAMES);
        }
        crate::error::did_you_mean(name, names)
    }
}

// ---------------------------------------------------------------- structs

impl Gen {
    /// Checks a type names only structs that exist.
    fn known_type(&self, t: Type, pos: Pos) -> Result<(), Error> {
        match t {
            Type::Struct(name, _) if !self.structs.contains_key(name) => {
                Err(Error::at(pos, format!("unknown struct `{name}`")))
            }
            Type::Val(name, _) => self.val_size(name, pos).map(|_| ()),
            _ => Ok(()),
        }
    }

    // ------------------------------------------------- references into frames

    /// Whether the reference rules are checked: in the plain build (an
    /// inlined one follows it, and needn't).
    fn checks(&self) -> bool {
        self.inline.is_empty()
    }

    /// The scope depth `name` was declared at.
    fn depth_of(&self, name: &str) -> usize {
        self.scopes.iter().rposition(|s| s.contains_key(name)).unwrap_or(0)
    }

    /// What the value of `e`, of a type holding an address, can point into.
    fn origins(&self, e: &Expr) -> Vec<Origin> {
        let mut out = Vec::new();
        self.origins_into(e, &mut out);
        out
    }

    fn origins_into(&self, e: &Expr, out: &mut Vec<Origin>) {
        let add = |o: Origin, out: &mut Vec<Origin>| {
            if !out.contains(&o) {
                out.push(o);
            }
        };
        match &e.kind {
            ExprKind::Path(p) if p.len() == 1 => {
                if let Some(l) = self.lookup(&p[0]) {
                    for o in &l.origins {
                        add(o.clone(), out);
                    }
                }
            }
            ExprKind::Unary(UnOp::Ref(_), x) => self.place_origins(x, out),
            ExprKind::Field(b, _) if matches!(self.type_of(b), Some(Type::Val(..))) => self.place_origins(b, out),
            ExprKind::Field(b, _) | ExprKind::Index(b, _) => self.origins_into(b, out),
            ExprKind::MethodCall(r, _, args) => {
                if matches!(self.type_of(r), Some(Type::Val(..))) {
                    self.place_origins(r, out);
                } else {
                    self.origins_into(r, out);
                }
                for a in args {
                    self.origins_into(a, out);
                }
            }
            ExprKind::Call(_, args) | ExprKind::Tuple(args) => {
                for a in args {
                    for o in self.arg_origins(a) {
                        add(o, out);
                    }
                }
            }
            ExprKind::If(_, then, els) => {
                self.block_origins(then, out);
                if let Some(e) = els {
                    self.origins_into(e, out);
                }
            }
            ExprKind::Block(b) => self.block_origins(b, out),
            _ => {}
        }
    }

    /// Before a loop is compiled: what its variables can point into on any
    /// pass, not just the first. Each assignment in it, and each `let`, is
    /// followed again until none adds anything, so a read before the
    /// assignment that, on the previous pass, gave it a reference into the
    /// frame knows of it. There is no cap on the passes: each one that
    /// goes on adds an origin to a variable or a block, of which there are
    /// finitely many, so it ends.
    fn carried(&mut self, cond: Option<&Expr>, body: &Block) {
        if !self.checks() {
            return;
        }
        // Only what outlives a look at the loop is carried round it: the
        // stand-ins for its own `let`s start again each time.
        let outer = self.scopes.len();
        while self.carry_loop(cond, body) < outer {}
    }

    /// One look at a loop: its inner loops looked at until what they
    /// carry settles. The lowest scope that grew, or `usize::MAX`.
    fn carry_loop(&mut self, cond: Option<&Expr>, body: &Block) -> usize {
        let mut grew = usize::MAX;
        if let Some(c) = cond {
            grew = grew.min(self.carry_expr(c));
        }
        grew.min(self.carry_block(body))
    }

    /// An inner loop, looked at until it settles.
    fn carry_inner(&mut self, cond: Option<&Expr>, body: &Block) -> usize {
        let inside = self.scopes.len();
        let mut grew = usize::MAX;
        loop {
            let g = self.carry_loop(cond, body);
            grew = grew.min(g);
            if g >= inside {
                return grew;
            }
        }
    }

    fn carry_block(&mut self, b: &Block) -> usize {
        self.scopes.push(HashMap::new());
        let mut grew = usize::MAX;
        for s in &b.stmts {
            match s {
                Stmt::Let { name, mutable, ty, init, .. } => {
                    grew = grew.min(self.carry_expr(init));
                    let t = ty.or_else(|| self.type_of(init)).unwrap_or(Type::U64);
                    let origins = if has_ref(t) || ty.is_none() { self.origins(init) } else { Vec::new() };
                    // Standing in for the local while this looks; no code.
                    self.scopes.last_mut().unwrap().insert(name.clone(), Local { slot: 0, ty: t, mutable: *mutable, array: None, origins });
                }
                Stmt::Expr(e) => grew = grew.min(self.carry_expr(e)),
            }
        }
        if let Some(e) = &b.tail {
            grew = grew.min(self.carry_expr(e));
            let o = self.origins(e);
            let have = self.tails.entry(b as *const Block as usize).or_default();
            for x in o {
                if !have.contains(&x) {
                    have.push(x);
                    // Kept by the block, so outlives every loop.
                    grew = 0;
                }
            }
        }
        self.scopes.pop();
        grew
    }

    /// Follows the assignments in `e`: the lowest scope holding a variable
    /// that now points into more, or `usize::MAX`.
    fn carry_expr(&mut self, e: &Expr) -> usize {
        let mut grew = usize::MAX;
        match &e.kind {
            ExprKind::Assign(place, None, v) => {
                grew = grew.min(self.carry_expr(v));
                let name = match &place.kind {
                    ExprKind::Path(p) if p.len() == 1 => Some(p[0].clone()),
                    // A tuple's element.
                    ExprKind::Field(b, _) => match &b.kind {
                        ExprKind::Path(p) if p.len() == 1 && matches!(self.lookup(&p[0]).map(|l| l.ty), Some(Type::Tuple(_))) => Some(p[0].clone()),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(n) = name {
                    let o = self.origins(v);
                    if let Some((i, l)) = self.scopes.iter_mut().enumerate().rev().find_map(|(i, s)| s.get_mut(&n).map(|l| (i, l))) {
                        for x in o {
                            if !l.origins.contains(&x) {
                                l.origins.push(x);
                                grew = grew.min(i);
                            }
                        }
                    }
                }
                grew = grew.min(self.carry_expr(place));
            }
            ExprKind::Block(b) => grew = grew.min(self.carry_block(b)),
            ExprKind::Loop(b) => grew = grew.min(self.carry_inner(None, b)),
            ExprKind::While(c, b) => grew = grew.min(self.carry_inner(Some(c), b)),
            ExprKind::If(c, then, els) => {
                grew = grew.min(self.carry_expr(c));
                grew = grew.min(self.carry_block(then));
                if let Some(x) = els {
                    grew = grew.min(self.carry_expr(x));
                }
            }
            ExprKind::Unary(_, x) | ExprKind::Field(x, _) | ExprKind::Cast(x, _) => grew = grew.min(self.carry_expr(x)),
            ExprKind::Binary(_, a, b) | ExprKind::Assign(a, Some(_), b) | ExprKind::Index(a, b) | ExprKind::Repeat(a, b) => {
                grew = grew.min(self.carry_expr(a));
                grew = grew.min(self.carry_expr(b));
            }
            ExprKind::Call(_, args) | ExprKind::Array(args) | ExprKind::Tuple(args) => {
                for a in args {
                    grew = grew.min(self.carry_expr(a));
                }
            }
            ExprKind::MethodCall(r, _, args) => {
                grew = grew.min(self.carry_expr(r));
                for a in args {
                    grew = grew.min(self.carry_expr(a));
                }
            }
            ExprKind::StructLit(_, fields) => {
                for (_, a) in fields {
                    grew = grew.min(self.carry_expr(a));
                }
            }
            ExprKind::Return(Some(x)) => grew = grew.min(self.carry_expr(x)),
            _ => {}
        }
        grew
    }

    /// What a block's value points into: as `block` found it, with the
    /// block's own names in scope.
    fn block_origins(&self, b: &Block, out: &mut Vec<Origin>) {
        match self.tails.get(&(b as *const Block as usize)) {
            Some(os) => {
                for o in os {
                    if !out.contains(o) {
                        out.push(o.clone());
                    }
                }
            }
            // Not compiled yet: what its tail names, from here.
            None => {
                if let Some(t) = &b.tail {
                    self.origins_into(t, out);
                }
            }
        }
    }

    /// What an argument points into: a struct value passed where a
    /// reference is expected passes its own bytes.
    fn arg_origins(&self, a: &Expr) -> Vec<Origin> {
        let mut out = Vec::new();
        if matches!(self.type_of(a), Some(Type::Val(..))) {
            self.place_origins(a, &mut out);
        } else {
            self.origins_into(a, &mut out);
        }
        out
    }

    /// What the place `x` is in: a struct value of this frame, or what a
    /// reference it is reached through points into.
    fn place_origins(&self, x: &Expr, out: &mut Vec<Origin>) {
        match &x.kind {
            ExprKind::Path(p) if p.len() == 1 && matches!(self.lookup(&p[0]).map(|l| l.ty), Some(Type::Val(..))) => {
                let o = Origin::Frame(self.depth_of(&p[0]), p[0].clone());
                if !out.contains(&o) {
                    out.push(o);
                }
            }
            ExprKind::Field(b, _) if matches!(self.type_of(b), Some(Type::Val(..))) => self.place_origins(b, out),
            ExprKind::Unary(UnOp::Deref, r) => self.origins_into(r, out),
            _ => self.origins_into(x, out),
        }
    }

    /// `e`, a reference, is returned from the function: it can't point
    /// into its frame.
    fn no_frame_refs(&self, e: &Expr, pos: Pos) -> Result<(), Error> {
        if !self.checks() {
            return Ok(());
        }
        for o in self.origins(e) {
            if let Origin::Frame(_, name) = o {
                return Err(Error::at(pos, format!("returns a reference into `{name}`, a value in this function's frame, which is gone when it returns"))
                    .help("return the value itself, or take a reference to memory from the caller"));
            }
        }
        Ok(())
    }

    /// The local `name` is given `value`, which holds a reference: it can't
    /// outlive what that points at, and now holds what it points into.
    fn holds(&mut self, name: &str, value: &Expr, pos: Pos) -> Result<(), Error> {
        if !self.checks() {
            return Ok(());
        }
        let depth = self.depth_of(name);
        let origins = self.origins(value);
        for o in &origins {
            if let Origin::Frame(d, n) = o {
                if *d > depth {
                    return Err(Error::at(pos, format!("`{name}` outlives `{n}`, which this points into")).help(format!("declare `{n}` before `{name}`")));
                }
            }
        }
        if let Some(l) = self.scopes.iter_mut().rev().find_map(|s| s.get_mut(name)) {
            for o in origins {
                if !l.origins.contains(&o) {
                    l.origins.push(o);
                }
            }
        }
        Ok(())
    }

    /// `value`, a reference, is stored in memory, which outlives any frame:
    /// it can't point into this one, and a parameter it comes from is kept.
    fn stored(&mut self, value: &Expr, pos: Pos) -> Result<(), Error> {
        if !self.checks() {
            return Ok(());
        }
        for o in self.origins(value) {
            match o {
                Origin::Frame(_, n) => {
                    return Err(Error::at(pos, format!("this stores a reference into `{n}`, a value in this frame, in memory, where it would outlive it"))
                        .help("keep the struct in memory (`S::at`) to store a reference to it"));
                }
                Origin::Param(k) => self.escapes.entry(self.cur_fn.clone()).or_default().push(k),
            }
        }
        Ok(())
    }

    // ----------------------------------------------------------- struct values

    /// Whether `e` is a field holding a struct in place (not a reference
    /// to one): its bytes are a value.
    fn embedded(&self, e: &Expr) -> bool {
        let ExprKind::Field(base, name) = &e.kind else { return false };
        let Some(bt) = self.type_of(base) else { return false };
        matches!(self.field_of(bt, name, e.pos), Ok((_, FieldTy::Embed(..))))
    }

    /// The struct named `name`, by the name its layout is kept under.
    fn struct_name(&self, name: &str, pos: Pos) -> Result<&'static str, Error> {
        if !self.structs.contains_key(name) {
            let e = Error::at(pos, format!("unknown struct `{name}`"));
            return Err(e.maybe_help(crate::error::did_you_mean(name, self.structs.keys().map(String::as_str))));
        }
        Ok(Box::leak(name.to_string().into_boxed_str()))
    }

    /// A struct value's size in bytes: it must have one, and fit a frame
    /// comfortably.
    fn val_size(&self, s: &str, pos: Pos) -> Result<u64, Error> {
        let layout = self.structs.get(s).ok_or_else(|| {
            let e = Error::at(pos, format!("unknown type `{s}`"));
            e.maybe_help(crate::error::did_you_mean(s, self.structs.keys().map(String::as_str)))
        })?;
        if layout.size == 0 {
            return Err(Error::at(pos, format!("`{s}` has no fields, so a value of it would hold nothing")));
        }
        if layout.size > MAX_VALUE {
            return Err(Error::at(pos, format!("a `{s}` is {} bytes; a struct value is at most {MAX_VALUE}", layout.size))
                .help(format!("keep it in memory and use a reference, `&{s}`")));
        }
        Ok(layout.size)
    }

    /// A region of this frame for a `s` value, and a slot holding its
    /// address, which this gives.
    fn val_region(&mut self, s: &str, pos: Pos) -> Result<usize, Error> {
        let words = self.val_size(s, pos)?.div_ceil(8) as usize;
        let region = self.alloc(words, pos)?;
        let ptr = self.alloc(1, pos)?;
        // Its first byte is at the lowest address, its last slot's.
        self.frame_addr(R0, region + words - 1, region, words);
        self.store(ptr, R0);
        Ok(ptr)
    }

    /// Copies `size` bytes from the address in r2 to the address in r1,
    /// exactly those bytes (a value in account data may end where the
    /// account does). Uses r0..r5.
    fn copy_bytes(&mut self, size: u64) {
        if size > 64 {
            self.load_imm(R3, size);
            self.syscall("sol_memcpy_");
            return;
        }
        let mut off = 0u64;
        for (w, ld, st) in [(8, sbpf::LDXDW, sbpf::STXDW), (4, sbpf::LDXW, sbpf::STXW), (2, sbpf::LDXH, sbpf::STXH), (1, sbpf::LDXB, sbpf::STXB)] {
            while size - off >= w {
                self.emit(ld, R3, R2, off as i16, 0);
                self.emit(st, R1, R3, off as i16, 0);
                off += w;
            }
        }
    }

    /// Zeroes `size` bytes at the address in r1.
    fn zero_bytes(&mut self, size: u64) {
        self.emit(sbpf::MOV64_K, R3, 0, 0, 0);
        let mut off = 0u64;
        for (w, st) in [(8, sbpf::STXDW), (4, sbpf::STXW), (2, sbpf::STXH), (1, sbpf::STXB)] {
            while size - off >= w {
                self.emit(st, R1, R3, off as i16, 0);
                off += w;
            }
        }
    }

    /// Copies the struct value in r0 (an address) to the address the
    /// caller gave, and returns that address.
    fn return_value(&mut self, s: &str, pos: Pos) -> Result<(), Error> {
        let size = self.val_size(s, pos)?;
        let ptr = self.ret_ptr.ok_or_else(|| Error::at(pos, "a struct value is returned only from a function"))?;
        self.emit(sbpf::MOV64_X, R2, R0, 0, 0);
        self.load(R1, ptr);
        self.copy_bytes(size);
        self.load(R0, ptr);
        Ok(())
    }

    /// Evaluates `e`, a `s` value, into the bytes at the address in slot
    /// `dst`, which nothing `e` reads can reach (a new region).
    fn value_into(&mut self, e: &Expr, s: &'static str, dst: usize) -> Result<(), Error> {
        let size = self.val_size(s, e.pos)?;
        let mismatch = |got: &str| Error::at(e.pos, format!("expected `{s}`, found `{got}`"));
        match &e.kind {
            ExprKind::StructLit(name, fields) => {
                if name != s {
                    return Err(mismatch(name));
                }
                self.struct_lit(s, fields, dst, e.pos)
            }
            ExprKind::Call(p, args) if p.len() == 2 && p[1] == "zeroed" && self.structs.contains_key(&p[0]) => {
                if p[0] != s {
                    return Err(mismatch(&p[0]));
                }
                if !args.is_empty() {
                    return Err(Error::at(e.pos, format!("`{s}::zeroed` takes no arguments")));
                }
                self.load(R1, dst);
                self.zero_bytes(size);
                Ok(())
            }
            _ => {
                let saved = self.here;
                self.here = e.pos;
                let t = self.expr(e, Some(Type::Val(s, false)))?;
                match t {
                    Type::Val(got, _) if got == s => {}
                    // A field holding a struct in place: its bytes, copied.
                    Type::Struct(got, _) if got == s && self.embedded(e) => {}
                    Type::Struct(got, _) if got == s => {
                        return Err(mismatch(t.name()).help("read the value it points at with `*`"));
                    }
                    t => return Err(mismatch(t.name())),
                }
                self.emit(sbpf::MOV64_X, R2, R0, 0, 0);
                self.load(R1, dst);
                self.copy_bytes(size);
                self.here = saved;
                Ok(())
            }
        }
    }

    /// `S { a: x, .. }` into the bytes at the address in slot `dst`: each
    /// field in the order written.
    fn struct_lit(&mut self, s: &'static str, fields: &[(String, Expr)], dst: usize, pos: Pos) -> Result<(), Error> {
        let layout = self.structs.get(s).cloned().ok_or_else(|| Error::at(pos, format!("unknown struct `{s}`")))?;
        for (name, ..) in &layout.fields {
            if !fields.iter().any(|f| &f.0 == name) {
                return Err(Error::at(pos, format!("`{s} {{ .. }}` doesn't give `{name}`")).help(format!("give every field, or start from `{s}::zeroed()`")));
            }
        }
        // Padding (and an embedded struct's) is zero, never what the frame
        // held before: a copy takes it into memory, account data included.
        let covered: u64 = layout.fields.iter().map(|f| f.2.size()).sum();
        if covered < layout.size {
            self.load(R1, dst);
            self.zero_bytes(layout.size);
        }
        for (name, fe) in fields {
            let (off, ft) = self.field_of(Type::Struct(s, true), name, fe.pos)?;
            let saved = self.here;
            self.here = fe.pos;
            match ft {
                FieldTy::Scalar(vt) => {
                    let t = self.expr(fe, Some(vt))?;
                    if !vt.accepts(t) {
                        return Err(Error::at(fe.pos, format!("`{name}` is `{}` but is given a `{}`", vt.name(), t.name())));
                    }
                    if has_ref(vt) {
                        self.stored(fe, fe.pos)?;
                    }
                    self.load(R2, dst);
                    let off = off as i16;
                    match vt {
                        t if t.is_wide() => {
                            self.emit(sbpf::STXDW, R2, R0, off, 0);
                            self.emit(sbpf::STXDW, R2, R1, off + 8, 0);
                        }
                        Type::Bool => self.emit(sbpf::STXB, R2, R0, off, 0),
                        t => self.emit(store_opc(t.bits()), R2, R0, off, 0),
                    }
                }
                FieldTy::Embed(Type::Struct(inner, _), ..) => {
                    let sub = self.alloc(1, fe.pos)?;
                    self.load(R0, dst);
                    self.emit(sbpf::ADD64_K, R0, 0, 0, off as i32);
                    self.store(sub, R0);
                    self.value_into(fe, inner, sub)?;
                    self.next_slot = sub;
                }
                FieldTy::Bytes(n) => {
                    let t = self.expr(fe, Some(Type::Bytes))?;
                    if t != Type::Bytes {
                        return Err(Error::at(fe.pos, format!("`{name}` is {n} bytes, given a `{}`", t.name())));
                    }
                    self.load_imm(R3, n);
                    self.check(sbpf::JEQ_X, R1, R3, 0, fe.pos, "a field of bytes is given another length");
                    self.emit(sbpf::MOV64_X, R2, R0, 0, 0);
                    self.load(R1, dst);
                    self.emit(sbpf::ADD64_K, R1, 0, 0, off as i32);
                    self.copy_bytes(n);
                }
                _ => {
                    return Err(Error::at(fe.pos, format!("`{s} {{ .. }}` can't give `{name}`, a `{}`", ft.written()))
                        .help(format!("start from `{s}::zeroed()` and set its elements")));
                }
            }
            self.here = saved;
        }
        Ok(())
    }

    /// The element type of `name::slice_at`: an integer type, `bool`,
    /// `Pubkey` (`Bytes`) or a struct (read through `&S`).
    fn slice_element(&self, name: &str) -> Option<Type> {
        if let Some(t) = Type::from_name(name) {
            return Some(t);
        }
        if name == "Pubkey" {
            return Some(Type::Bytes);
        }
        self.structs.contains_key(name).then(|| Type::struct_ref(name, false))
    }

    /// The size of a slice's element.
    fn element_size(&self, t: Type) -> u64 {
        match t {
            Type::Bool => 1,
            Type::Bytes => 32,
            Type::Struct(s, _) => self.structs.get(s).map_or(0, |l| l.size),
            t => t.bits() as u64 / 8,
        }
    }

    /// A list's method, or `l[i]` (`__index`) or `l[i] = v` (`__set`), as
    /// `parser::list_expr` writes it in Rattle.
    fn list(&mut self, l: &crate::ast::ListTy, method: &str, recv: &Expr, args: &[Expr], pos: Pos) -> Result<Type, Error> {
        let e = crate::parser::list_expr(l, method, recv.clone(), args, pos)?;
        self.expr(&e, None)?;
        // A struct element is `&mut` when the list is.
        Ok(crate::parser::list_result(l, method).expect("a list method's type"))
    }

    /// `s[i]` for a `&[T]`: checks `i`, then reads the element.
    fn slice_index(&mut self, base: &Expr, idx: &Expr, pos: Pos) -> Result<Type, Error> {
        let Type::Slice(elem) = self.expr(base, None)? else { unreachable!() };
        let elem = *elem;
        let slot = self.alloc(2, pos)?;
        self.store_value(slot, Type::Bytes);
        let it = self.expr(idx, Some(Type::U64))?;
        if it != Type::U64 {
            return Err(Error::at(idx.pos, "an index must be a `usize`"));
        }
        self.load(R1, slot);
        self.load(R2, slot + 1);
        self.next_slot = slot;
        self.check(sbpf::JGT_X, R2, R0, 0, pos, "index out of bounds");
        let size = self.element_size(elem);
        if size > 1 {
            self.emit(sbpf::MUL64_K, R0, 0, 0, size as i32);
        }
        self.emit(sbpf::ADD64_X, R1, R0, 0, 0);
        match elem {
            Type::Struct(..) => self.emit(sbpf::MOV64_X, R0, R1, 0, 0),
            Type::Bytes => {
                self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
                self.load_imm(R1, 32);
            }
            Type::Bool => {
                self.emit(sbpf::LDXB, R0, R1, 0, 0);
                self.emit(sbpf::JEQ_K, R0, 0, 1, 0);
                self.emit(sbpf::MOV64_K, R0, 0, 0, 1);
            }
            t if t.is_wide() => {
                self.emit(sbpf::LDXDW, R0, R1, 0, 0);
                self.emit(sbpf::LDXDW, R1, R1, 8, 0);
            }
            t => {
                self.emit(load_opc(t.bits()), R0, R1, 0, 0);
                self.sign_extend(R0, t);
            }
        }
        Ok(elem)
    }

    /// `is_some`, `is_none`, `unwrap`, `expect`, `unwrap_or` and (for `if
    /// let`) `__some`, the value unchecked, on an `Option`.
    fn option_method(&mut self, recv: &Expr, name: &str, args: &[Expr], pos: Pos) -> Result<Type, Error> {
        let ot = self.expr(recv, None)?;
        let Type::Option(inner) = ot else { unreachable!() };
        let inner = *inner;
        let takes = if matches!(name, "expect" | "unwrap_or") { 1 } else { 0 };
        if args.len() != takes {
            return Err(Error::at(pos, format!("`{name}` takes {takes} argument{}", if takes == 1 { "" } else { "s" })));
        }
        let down = |g: &mut Self| {
            for w in 0..inner.words() {
                g.emit(sbpf::MOV64_X, R0 + w as Reg, R0 + w as Reg + 1, 0, 0);
            }
        };
        match name {
            "is_some" => Ok(Type::Bool),
            "is_none" => {
                self.emit(sbpf::XOR64_K, R0, 0, 0, 1);
                Ok(Type::Bool)
            }
            "__some" => {
                down(self);
                Ok(inner)
            }
            "unwrap" | "expect" => {
                let what = if name == "expect" {
                    match &args[0].kind {
                        ExprKind::Str(s) => String::from_utf8(s.clone()).map_err(|_| Error::at(args[0].pos, "the message must be UTF-8"))?,
                        _ => return Err(Error::at(args[0].pos, "`expect` takes a string literal")),
                    }
                } else {
                    "called `Option::unwrap()` on a `None` value".to_string()
                };
                let what: &'static str = Box::leak(what.into_boxed_str());
                self.check(sbpf::JNE_K, R0, 0, 0, pos, what);
                down(self);
                Ok(inner)
            }
            _ => {
                // unwrap_or(d): `d` is evaluated either way, as in Rust.
                let slot = self.alloc(ot.words(), pos)?;
                self.store_value(slot, ot);
                let dt = self.expr(&args[0], Some(inner))?;
                if !inner.accepts(dt) {
                    return Err(Error::at(args[0].pos, format!("`unwrap_or` needs a `{}`, not a `{}`", inner.name(), dt.name())));
                }
                let end = self.new_label();
                self.emit(sbpf::LDXDW, R5, R10, Self::slot_off(slot), 0);
                self.jump(sbpf::JEQ_K, R5, 0, 0, end);
                for w in 0..inner.words() {
                    self.load(R0 + w as Reg, slot + 1 + w);
                }
                self.place(end);
                self.next_slot = slot;
                Ok(inner)
            }
        }
    }

    /// A field's offset and type, for a reference of type `t`.
    fn field_of(&self, t: Type, name: &str, pos: Pos) -> Result<(u64, FieldTy), Error> {
        let (Type::Struct(s, _) | Type::Val(s, _)) = t else {
            return Err(Error::at(pos, format!("`{}` has no fields", t.name())));
        };
        let layout = self.structs.get(s).ok_or_else(|| Error::at(pos, format!("unknown struct `{s}`")))?;
        layout
            .fields
            .iter()
            .find(|f| f.0 == name)
            .map(|f| (f.1, f.2))
            .ok_or_else(|| {
                Error::at(pos, format!("`{s}` has no field `{name}`"))
                    .maybe_help(crate::error::did_you_mean(name, layout.fields.iter().map(|f| f.0.as_str())))
            })
    }

    /// `base.name`: reads the field into r0 (and r1).
    fn read_field(&mut self, base: &Expr, name: &str, pos: Pos) -> Result<Type, Error> {
        let bt = self.expr(base, None)?;
        let (off, ft) = self.field_of(bt, name, pos)?;
        let off = off as i16;
        match ft {
            FieldTy::Scalar(t) if t.is_wide() => {
                self.emit(sbpf::LDXDW, R1, R0, off + 8, 0);
                self.emit(sbpf::LDXDW, R0, R0, off, 0);
            }
            FieldTy::Scalar(Type::Bool) => {
                // Any non-zero byte reads as `true`.
                self.emit(sbpf::LDXB, R0, R0, off, 0);
                self.emit(sbpf::JEQ_K, R0, 0, 1, 0);
                self.emit(sbpf::MOV64_K, R0, 0, 0, 1);
            }
            FieldTy::Scalar(t) => {
                self.emit(load_opc(t.bits()), R0, R0, off, 0);
                self.sign_extend(R0, t);
            }
            FieldTy::Bytes(n) => {
                self.emit(sbpf::ADD64_K, R0, 0, 0, off as i32);
                self.load_imm(R1, n);
            }
            FieldTy::Array(t, n) => {
                return Err(Error::at(pos, format!("`{name}` is an array of {n} `{}`s: use its elements, `{name}[i]`, or `{name}.len()`", t.name())));
            }
            FieldTy::Keys(n) | FieldTy::Structs(_, n, ..) => {
                self.emit(sbpf::ADD64_K, R0, 0, 0, off as i32);
                self.load_imm(R1, n);
            }
            FieldTy::Embed(..) => self.emit(sbpf::ADD64_K, R0, 0, 0, off as i32),
            FieldTy::List(..) => self.emit(sbpf::ADD64_K, R0, 0, 0, off as i32),
        }
        Ok(ft.value_in(field_mut(bt)))
    }

    /// For a local array's name: its element type, length, first slot
    /// and whether it is `mut`.
    fn local_array(&self, e: &Expr) -> Option<(Type, u64, usize, bool)> {
        let ExprKind::Path(p) = &e.kind else { return None };
        let l = if p.len() == 1 { self.lookup(&p[0])? } else { return None };
        Some((l.ty, l.array?, l.slot, l.mutable))
    }

    /// Leaves in r0 the address of a local array's element `idx` (its low
    /// word; a high word is 8 bytes below), after checking the index.
    fn local_element(&mut self, slot: usize, t: Type, n: u64, idx: &Expr, pos: Pos) -> Result<(), Error> {
        let it = self.expr(idx, Some(Type::U64))?;
        if it != Type::U64 {
            return Err(Error::at(idx.pos, "an index must be a `usize`"));
        }
        self.load_imm(R2, n);
        self.check(sbpf::JGT_X, R2, R0, 0, pos, "index out of bounds");
        self.emit(sbpf::LSH64_K, R0, 0, 0, if t.is_wide() { 4 } else { 3 });
        // The check above keeps the element inside the array.
        let words = n as usize * t.words();
        self.frame_addr(R1, slot, slot, words);
        self.emit(sbpf::SUB64_X, R1, R0, 0, 0);
        self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
        Ok(())
    }

    /// `let a = [x, y, z];` or `let a = [x; n];`: the elements in slots of
    /// this frame, each a word (two for a 128-bit integer).
    fn let_array(&mut self, name: &str, mutable: bool, ty: Option<Type>, init: &Expr, pos: Pos) -> Result<(), Error> {
        if let Some(t) = ty {
            self.known_type(t, pos)?;
        }
        let first = match &init.kind {
            ExprKind::Array(v) => &v[0],
            ExprKind::Repeat(x, _) => x,
            _ => unreachable!("an array"),
        };
        let want = ty.or_else(|| match &init.kind {
            ExprKind::Array(v) => v.iter().find_map(|e| self.type_of(e)),
            _ => None,
        });
        let t = self.expr(first, want)?;
        if !(t.is_int() || t == Type::Bool) || want.is_some_and(|w| !w.accepts(t)) {
            return Err(Error::at(first.pos, format!("an array holds integers or `bool`s, all of one type; this is a `{}`", t.name())));
        }
        let w = t.words() as u64;
        match &init.kind {
            ExprKind::Array(v) => {
                let slot = self.alloc(v.len() * w as usize, pos)?;
                self.store_value(slot, t);
                for (i, e) in v.iter().enumerate().skip(1) {
                    let u = self.expr(e, Some(t))?;
                    if !t.accepts(u) {
                        return Err(Error::at(e.pos, format!("`{name}` holds `{}`s but is given a `{}`", t.name(), u.name())));
                    }
                    self.store_value(slot + i * w as usize, t);
                }
                self.scopes.last_mut().unwrap().insert(name.to_string(), Local { slot, ty: t, mutable, array: Some(v.len() as u64), origins: Vec::new() });
            }
            ExprKind::Repeat(_, count) => {
                let n = const_eval(count, &self.consts, Type::U64)?;
                if n == 0 || n > 512 {
                    return Err(Error::at(count.pos, "an array has 1 to 512 elements, and must fit the 4 KiB stack frame"));
                }
                let n = n as u64;
                let slot = self.alloc((n * w) as usize, pos)?;
                if n <= 8 {
                    for i in 0..n {
                        self.store_value(slot + (i * w) as usize, t);
                    }
                } else {
                    // A loop down the slots, `r2` the element, `r3` the count.
                    self.frame_addr(R2, slot, slot, (n * w) as usize);
                    self.load_imm(R3, n);
                    let top = self.new_label();
                    self.place(top);
                    self.emit(sbpf::STXDW, R2, R0, 0, 0);
                    if w == 2 {
                        self.emit(sbpf::STXDW, R2, R1, -8, 0);
                    }
                    self.emit(sbpf::SUB64_K, R2, 0, 0, 8 * w as i32);
                    self.emit(sbpf::SUB64_K, R3, 0, 0, 1);
                    self.jump(sbpf::JNE_K, R3, 0, 0, top);
                }
                self.scopes.last_mut().unwrap().insert(name.to_string(), Local { slot, ty: t, mutable, array: Some(n), origins: Vec::new() });
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    /// For `s.f` where `f` is an array field (`[u8; N]` or `[T; N]`), its
    /// element type and length.
    fn array_field(&self, e: &Expr) -> Option<(Type, u64)> {
        let ExprKind::Field(base, name) = &e.kind else { return None };
        let (_, ft) = self.field_of(self.type_of(base)?, name, e.pos).ok()?;
        match ft {
            FieldTy::Array(..) => ft.element(),
            // `[u8; N]` fields are also `&[u8]` values; by element only
            // where that matters, in writes.
            _ => None,
        }
    }

    /// Leaves in r0 the address of `array[idx]`, for an array field, after
    /// checking the index; returns the element type and the first free slot
    /// before it ran.
    fn element_address(&mut self, array: &Expr, idx: &Expr, pos: Pos) -> Result<(Type, usize), Error> {
        let ExprKind::Field(base, name) = &array.kind else { unreachable!("an array field") };
        let bt = self.expr(base, None)?;
        let (off, ft) = self.field_of(bt, name, pos)?;
        let (t, n) = ft.element().ok_or_else(|| Error::at(pos, format!("`{name}` isn't an array")))?;
        let slot = self.alloc(1, pos)?;
        self.store(slot, R0);
        let it = self.expr(idx, Some(Type::U64))?;
        if it != Type::U64 {
            return Err(Error::at(idx.pos, "an index must be a `usize`"));
        }
        self.load_imm(R2, n);
        self.check(sbpf::JGT_X, R2, R0, 0, pos, "index out of bounds");
        let size = FieldTy::Scalar(t).size();
        if size > 1 {
            self.emit(sbpf::LSH64_K, R0, 0, 0, size.trailing_zeros() as i32);
        }
        self.load(R1, slot);
        self.emit(sbpf::ADD64_X, R0, R1, 0, 0);
        if off != 0 {
            self.emit(sbpf::ADD64_K, R0, 0, 0, off as i32);
        }
        Ok((t, slot))
    }

    /// `s.f[i] = value`, or `s.f[i] op= value`, for an array field.
    fn write_element(&mut self, place: &Expr, array: &Expr, idx: &Expr, op: Option<BinOp>, value: &Expr, pos: Pos) -> Result<Type, Error> {
        let ExprKind::Field(base, name) = &array.kind else {
            return Err(Error::at(pos, "can only assign to an element of a struct's array field"));
        };
        let bt = self.type_of(base).ok_or_else(|| Error::at(pos, "can't tell what this field belongs to"))?;
        let (_, ft) = self.field_of(bt, name, pos)?;
        let Some((vt, _)) = ft.element() else {
            return Err(Error::at(pos, format!("`{name}` isn't an array")));
        };
        if let Type::Struct(s, false) = bt {
            return Err(Error::at(pos, format!("writing a field needs a `&mut {s}`, not a `&{s}`")));
        }
        if let Type::Val(s, false) = bt {
            let e = Error::at(pos, format!("this `{s}` can't change"));
            return Err(match &base.kind {
                ExprKind::Path(p) if p.len() == 1 => e.help(format!("declare it `let mut {}`", p[0])),
                _ => e,
            });
        }
        let t = match op {
            None => self.expr(value, Some(vt))?,
            Some(op) => {
                let combined = Expr { kind: ExprKind::Binary(op, Box::new(place.clone()), Box::new(value.clone())), pos };
                self.expr(&combined, Some(vt))?
            }
        };
        if !vt.accepts(t) {
            return Err(Error::at(pos, format!("`{name}` holds `{}`s but is given a `{}`", vt.name(), t.name())));
        }
        let slot = self.alloc(2, pos)?;
        self.store_value(slot, vt);
        self.element_address(array, idx, pos)?;
        self.load(R3, slot);
        match vt {
            t if t.is_wide() => {
                self.load(R4, slot + 1);
                self.emit(sbpf::STXDW, R0, R3, 0, 0);
                self.emit(sbpf::STXDW, R0, R4, 8, 0);
            }
            Type::Bool => self.emit(sbpf::STXB, R0, R3, 0, 0),
            t => self.emit(store_opc(t.bits()), R0, R3, 0, 0),
        }
        self.next_slot = slot;
        Ok(Type::Unit)
    }

    /// `base.name = value`, or `base.name op= value`.
    fn write_field(
        &mut self,
        place: &Expr,
        base: &Expr,
        name: &str,
        op: Option<BinOp>,
        value: &Expr,
        pos: Pos,
    ) -> Result<Type, Error> {
        let bt = self.type_of(base).ok_or_else(|| Error::at(pos, "can't tell what this field belongs to"))?;
        let (off, ft) = self.field_of(bt, name, pos)?;
        if let Type::Struct(s, false) = bt {
            return Err(Error::at(pos, format!("writing a field needs a `&mut {s}`, not a `&{s}`")));
        }
        if let Type::Val(s, false) = bt {
            let e = Error::at(pos, format!("this `{s}` can't change"));
            return Err(match &base.kind {
                ExprKind::Path(p) if p.len() == 1 => e.help(format!("declare it `let mut {}`", p[0])),
                _ => e,
            });
        }
        let FieldTy::Scalar(vt) = ft else {
            return Err(Error::at(pos, format!("`{name}` is an array; write its bytes with `memcpy` or `store_u8`")));
        };
        let t = match op {
            None => self.expr(value, Some(vt))?,
            Some(op) => {
                let combined = Expr { kind: ExprKind::Binary(op, Box::new(place.clone()), Box::new(value.clone())), pos };
                self.expr(&combined, Some(vt))?
            }
        };
        if !vt.accepts(t) {
            return Err(Error::at(pos, format!("`{name}` is `{}` but is given a `{}`", vt.name(), t.name())));
        }
        if has_ref(vt) {
            self.stored(value, pos)?;
        }
        let slot = self.alloc(2, pos)?;
        self.store_value(slot, vt);
        self.expr(base, None)?;
        self.emit(sbpf::MOV64_X, R2, R0, 0, 0);
        self.load(R3, slot);
        let off = off as i16;
        match vt {
            t if t.is_wide() => {
                self.load(R4, slot + 1);
                self.emit(sbpf::STXDW, R2, R3, off, 0);
                self.emit(sbpf::STXDW, R2, R4, off + 8, 0);
            }
            Type::Bool => self.emit(sbpf::STXB, R2, R3, off, 0),
            t => self.emit(store_opc(t.bits()), R2, R3, off, 0),
        }
        self.next_slot = slot;
        Ok(Type::Unit)
    }
}

/// Whether a field reached through a reference of type `t` can be
/// written: through a `&mut`.
pub fn field_mut(t: Type) -> bool {
    matches!(t, Type::Struct(_, true) | Type::Val(_, true))
}

/// A struct value a call gives: a copy no name holds, which can't change.
fn val_rvalue(t: Type) -> Type {
    match t {
        Type::Val(s, _) => Type::Val(s, false),
        t => t,
    }
}

thread_local! {
    static MASK_POSITIONS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// While on, panic messages say `?:?` for where, so that programs that
/// differ only in layout (as `fmt` changes it) compile to the same bytes.
/// For tests.
#[doc(hidden)]
pub fn mask_positions(on: bool) {
    MASK_POSITIONS.with(|m| m.set(on));
}

/// Where a panic is, as its message says: `line:col` in the root file,
/// `name:line:col` in another.
pub fn place(files: &[String], pos: Pos) -> String {
    if MASK_POSITIONS.with(|m| m.get()) {
        return "?:?".to_string();
    }
    match files.get(pos.file as usize) {
        Some(name) if pos.file != 0 => format!("{name}:{}:{}", pos.line, pos.col),
        _ => format!("{}:{}", pos.line, pos.col),
    }
}

fn load_opc(bits: u32) -> u8 {
    match bits {
        8 => sbpf::LDXB,
        16 => sbpf::LDXH,
        32 => sbpf::LDXW,
        _ => sbpf::LDXDW,
    }
}

fn store_opc(bits: u32) -> u8 {
    match bits {
        8 => sbpf::STXB,
        16 => sbpf::STXH,
        32 => sbpf::STXW,
        _ => sbpf::STXDW,
    }
}

// ------------------------------------------------------------------- u128
//
// A u128 is two words: the low one in r0 and the high one in r1 (in a
// slot pair, the low word first; in memory, little-endian). Addition,
// subtraction, comparisons, bitwise operators and shifts are inlined.
// Multiplication and division call small helpers, emitted once each and
// only when a program uses them:
//
// * `MulWide` multiplies two u64 into a u128 from four 32 x 32 -> 64 bit
//   partial products (sBPF v3 has no high-multiply instruction).
// * `Mul` is checked 128 x 128 multiplication: unless both high words are
//   set (an overflow), the product is `al*bl + (al*bh + ah*bl) << 64` with
//   one cross term, whose own overflow and final carry are checked.
// * `DivWide` divides a u128 by a u64 when the quotient fits a u64: Knuth's
//   algorithm D on 32-bit digits, as `divlu` in Hacker's Delight (9-3). It
//   normalises the divisor so its top bit is set, then estimates each of
//   the two quotient digits from the top digits and corrects it at most
//   twice.
// * `DivRem` divides u128 by u128: one native division when both fit a
//   u64; a native division of the high word and one `DivWide` when the
//   divisor fits a u64; otherwise the quotient fits a u64 and comes from
//   one `DivWide` of the shifted operands, corrected by one (Hacker's
//   Delight, 9-5).
//
// So a 128-bit division costs tens of instructions, not a 128-step loop.

impl Gen {
    /// Loads an integer constant of `ty` into r0 (and r1 for a u128).
    fn load_int(&mut self, v: u128, ty: Type) {
        self.load_imm(R0, v as u64);
        if ty.is_wide() {
            self.load_imm(R1, (v >> 64) as u64);
        }
    }

    fn call_helper(&mut self, helper: Helper) {
        let label = match self.helpers.iter().find(|(h, _)| *h == helper) {
            Some(&(_, label)) => label,
            None => {
                let label = self.new_label();
                self.helpers.push((helper, label));
                label
            }
        };
        self.fixups.push((self.text.len(), Fixup::Call(label)));
        self.emit(sbpf::CALL, 0, 1, 0, 0);
    }

    /// `left op right` where the left operand, a u128 or an i128 (`ty`), is
    /// in r0 and r1.
    /// Whether `e` is a value below 2^64 as the code shows it: an unsigned
    /// integer of at most 64 bits cast to a wider one, or a literal.
    fn below_2_64(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Cast(x, _) => self.type_of(x).is_some_and(|t| t.is_int() && !t.is_signed() && !t.is_wide()),
            ExprKind::Int(v, _) => *v <= u64::MAX as u128,
            _ => false,
        }
    }

    /// `both_u64`: both operands are below 2^64 (see `below_2_64`).
    fn binary128(&mut self, op: BinOp, ty: Type, r: &Expr, both_u64: bool, pos: Pos) -> Result<Type, Error> {
        let shift = matches!(op, BinOp::Shl | BinOp::Shr);
        let slot = self.alloc(2, pos)?;
        self.store_value(slot, ty);
        let rt = self.expr(r, Some(if shift { Type::U32 } else { ty }))?;
        // a = (r1, r2), b = (r3, r4)
        self.emit(sbpf::MOV64_X, R3, R0, 0, 0);
        if rt.is_wide() {
            self.emit(sbpf::MOV64_X, R4, R1, 0, 0);
        } else if rt.is_signed() {
            // A negative shift amount: a large one.
            self.emit(sbpf::MOV64_X, R4, R0, 0, 0);
            self.emit(sbpf::ARSH64_K, R4, 0, 0, 63);
        } else {
            self.emit(sbpf::MOV64_K, R4, 0, 0, 0);
        }
        self.load(R1, slot);
        self.load(R2, slot + 1);
        self.next_slot = slot;
        if shift {
            if !rt.is_int() {
                return Err(Error::at(pos, "shifts need integers"));
            }
        } else if rt != ty {
            let what = if op.is_comparison() { "compare" } else { "combine" };
            return Err(Error::at(pos, format!("can't {what} `{}` with `{}`", ty.name(), rt.name())));
        }
        if op.is_comparison() {
            self.cmp128(op, ty.is_signed());
            return Ok(Type::Bool);
        }
        if ty.is_signed() && !matches!(op, BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl) {
            self.signed128(op, pos)?;
            return Ok(ty);
        }
        match op {
            BinOp::Add => {
                self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
                self.emit(sbpf::ADD64_X, R0, R3, 0, 0);
                self.emit(sbpf::MOV64_K, R5, 0, 0, 0); // carry
                self.emit(sbpf::JGE_X, R0, R1, 1, 0);
                self.emit(sbpf::MOV64_K, R5, 0, 0, 1);
                self.emit(sbpf::ADD64_X, R2, R4, 0, 0);
                self.check(sbpf::JGE_X, R2, R4, 0, pos, "attempt to add with overflow");
                self.emit(sbpf::ADD64_X, R2, R5, 0, 0);
                self.check(sbpf::JGE_X, R2, R5, 0, pos, "attempt to add with overflow");
                self.emit(sbpf::MOV64_X, R1, R2, 0, 0);
            }
            BinOp::Sub => {
                // a >= b, or panic.
                let (ok, fail) = (self.new_label(), self.new_label());
                self.jump(sbpf::JGT_X, R2, R4, 0, ok);
                self.jump(sbpf::JNE_X, R2, R4, 0, fail);
                self.jump(sbpf::JGE_X, R1, R3, 0, ok);
                self.place(fail);
                self.panic_here(pos, "attempt to subtract with overflow");
                self.place(ok);
                self.sub128_into_r0_r1();
            }
            // Two factors below 2^64: their product fits, in one wide
            // multiplication.
            BinOp::Mul if both_u64 && ty == Type::U128 => {
                self.emit(sbpf::MOV64_X, R2, R3, 0, 0);
                self.call_helper(Helper::MulWide);
            }
            BinOp::Mul => {
                self.call_helper(Helper::Mul);
                self.check(sbpf::JEQ_K, R2, 0, 0, pos, "attempt to multiply with overflow");
            }
            BinOp::Div | BinOp::Rem => {
                let what = if op == BinOp::Div {
                    "attempt to divide by zero"
                } else {
                    "attempt to calculate the remainder with a divisor of zero"
                };
                self.emit(sbpf::MOV64_X, R5, R3, 0, 0);
                self.emit(sbpf::OR64_X, R5, R4, 0, 0);
                self.check(sbpf::JNE_K, R5, 0, 0, pos, what);
                self.call_helper(Helper::DivRem);
                if op == BinOp::Rem {
                    self.emit(sbpf::MOV64_X, R0, R2, 0, 0);
                    self.emit(sbpf::MOV64_X, R1, R3, 0, 0);
                }
            }
            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
                let opc = match op {
                    BinOp::BitAnd => sbpf::AND64_X,
                    BinOp::BitOr => sbpf::OR64_X,
                    _ => sbpf::XOR64_X,
                };
                self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
                self.emit(opc, R0, R3, 0, 0);
                self.emit(sbpf::MOV64_X, R1, R2, 0, 0);
                self.emit(opc, R1, R4, 0, 0);
            }
            BinOp::Shl | BinOp::Shr => {
                let what = if op == BinOp::Shl {
                    "attempt to shift left with overflow"
                } else {
                    "attempt to shift right with overflow"
                };
                self.check(sbpf::JEQ_K, R4, 0, 0, pos, what);
                self.load_imm(R5, 128);
                self.check(sbpf::JLT_X, R3, R5, 0, pos, what);
                self.shift128(op == BinOp::Shl, false);
            }
            _ => unreachable!("logic is handled by the caller"),
        }
        Ok(ty)
    }

    /// `(r0, r1) = (r1, r2) op (r3, r4)` for an i128 and an arithmetic
    /// operator or `>>`, with Rust's checks. Multiplication and division go
    /// through the unsigned helpers on magnitudes, the sign kept in a slot.
    fn signed128(&mut self, op: BinOp, pos: Pos) -> Result<(), Error> {
        match op {
            BinOp::Add => {
                self.emit(sbpf::MOV64_X, R5, R2, 0, 0);
                self.add128_into_r0_r1();
                // Overflow: both operands' signs differ from the sum's.
                self.emit(sbpf::XOR64_X, R5, R1, 0, 0);
                self.emit(sbpf::XOR64_X, R4, R1, 0, 0);
                self.emit(sbpf::AND64_X, R5, R4, 0, 0);
                self.check(sbpf::JSGE_K, R5, 0, 0, pos, "attempt to add with overflow");
            }
            BinOp::Sub => {
                self.emit(sbpf::MOV64_X, R5, R2, 0, 0);
                self.emit(sbpf::XOR64_X, R5, R4, 0, 0);
                self.sub128_into_r0_r1();
                // The left operand's high word is r5 ^ r4; overflow when the
                // signs differed and the result's differs from the left's.
                self.emit(sbpf::MOV64_X, R3, R5, 0, 0);
                self.emit(sbpf::XOR64_X, R3, R4, 0, 0);
                self.emit(sbpf::XOR64_X, R3, R1, 0, 0);
                self.emit(sbpf::AND64_X, R3, R5, 0, 0);
                self.check(sbpf::JSGE_K, R3, 0, 0, pos, "attempt to subtract with overflow");
            }
            BinOp::Mul => {
                let what = "attempt to multiply with overflow";
                let sign = self.alloc(1, pos)?;
                self.emit(sbpf::MOV64_X, R5, R2, 0, 0);
                self.emit(sbpf::XOR64_X, R5, R4, 0, 0);
                self.store(sign, R5);
                self.abs128(R1, R2);
                self.abs128(R3, R4);
                self.call_helper(Helper::Mul);
                self.check(sbpf::JEQ_K, R2, 0, 0, pos, what);
                // At most 2^127 - 1, or 2^127 when negative.
                let (neg, ok, done) = (self.new_label(), self.new_label(), self.new_label());
                self.load(R5, sign);
                self.jump(sbpf::JSLT_K, R5, 0, 0, neg);
                self.check(sbpf::JSGE_K, R1, 0, 0, pos, what);
                self.jump(sbpf::JA, 0, 0, 0, done);
                self.place(neg);
                self.jump(sbpf::JSGE_K, R1, 0, 0, ok);
                self.check(sbpf::JEQ_K, R0, 0, 0, pos, what);
                self.load_imm(R3, 1 << 63);
                self.check(sbpf::JEQ_X, R1, R3, 0, pos, what);
                self.place(ok);
                self.neg128(R0, R1);
                self.place(done);
                self.next_slot = sign;
            }
            BinOp::Div | BinOp::Rem => {
                let (zero, over) = if op == BinOp::Div {
                    ("attempt to divide by zero", "attempt to divide with overflow")
                } else {
                    ("attempt to calculate the remainder with a divisor of zero", "attempt to calculate the remainder with overflow")
                };
                self.emit(sbpf::MOV64_X, R5, R3, 0, 0);
                self.emit(sbpf::OR64_X, R5, R4, 0, 0);
                self.check(sbpf::JNE_K, R5, 0, 0, pos, zero);
                // i128::MIN / -1 overflows.
                let ok = self.new_label();
                self.jump(sbpf::JNE_K, R3, 0, -1, ok);
                self.jump(sbpf::JNE_K, R4, 0, -1, ok);
                self.jump(sbpf::JNE_K, R1, 0, 0, ok);
                self.load_imm(R5, 1 << 63);
                self.check(sbpf::JNE_X, R2, R5, 0, pos, over);
                self.place(ok);
                let sign = self.alloc(1, pos)?;
                self.emit(sbpf::MOV64_X, R5, R2, 0, 0);
                if op == BinOp::Div {
                    self.emit(sbpf::XOR64_X, R5, R4, 0, 0);
                }
                self.store(sign, R5);
                self.abs128(R1, R2);
                self.abs128(R3, R4);
                self.call_helper(Helper::DivRem);
                if op == BinOp::Rem {
                    self.emit(sbpf::MOV64_X, R0, R2, 0, 0);
                    self.emit(sbpf::MOV64_X, R1, R3, 0, 0);
                }
                let done = self.new_label();
                self.load(R5, sign);
                self.jump(sbpf::JSGE_K, R5, 0, 0, done);
                self.neg128(R0, R1);
                self.place(done);
                self.next_slot = sign;
            }
            BinOp::Shr => {
                let what = "attempt to shift right with overflow";
                self.check(sbpf::JEQ_K, R4, 0, 0, pos, what);
                self.load_imm(R5, 128);
                self.check(sbpf::JLT_X, R3, R5, 0, pos, what);
                self.shift128(false, true);
            }
            _ => unreachable!("bitwise operators and `<<` are the unsigned ones"),
        }
        Ok(())
    }

    /// (r0, r1) = (r1, r2) - (r3, r4), wrapping.
    fn sub128_into_r0_r1(&mut self) {
        self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
        self.emit(sbpf::SUB64_X, R0, R3, 0, 0);
        self.emit(sbpf::SUB64_X, R2, R4, 0, 0);
        self.emit(sbpf::JGE_X, R1, R3, 1, 0); // borrow
        self.emit(sbpf::ADD64_K, R2, 0, 0, -1);
        self.emit(sbpf::MOV64_X, R1, R2, 0, 0);
    }

    /// (r0, r1) = (r1, r2) + (r3, r4), wrapping.
    fn add128_into_r0_r1(&mut self) {
        self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
        self.emit(sbpf::ADD64_X, R0, R3, 0, 0);
        self.emit(sbpf::ADD64_X, R2, R4, 0, 0);
        self.emit(sbpf::JGE_X, R0, R1, 1, 0); // carry
        self.emit(sbpf::ADD64_K, R2, 0, 0, 1);
        self.emit(sbpf::MOV64_X, R1, R2, 0, 0);
    }

    /// (r0, r1) = (r1, r2) shifted by r3, which is below 128; to the right,
    /// copying the sign when `arith`.
    fn shift128(&mut self, left: bool, arith: bool) {
        let rsh_hi = if arith { sbpf::ARSH64_X } else { sbpf::RSH64_X };
        let (done, big) = (self.new_label(), self.new_label());
        self.jump(sbpf::JEQ_K, R3, 0, 0, done);
        self.jump(sbpf::JGE_K, R3, 0, 64, big);
        // 0 < s < 64: bits cross from one word to the other.
        self.emit(sbpf::MOV64_K, R5, 0, 0, 64);
        self.emit(sbpf::SUB64_X, R5, R3, 0, 0);
        if left {
            self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
            self.emit(sbpf::RSH64_X, R0, R5, 0, 0);
            self.emit(sbpf::LSH64_X, R2, R3, 0, 0);
            self.emit(sbpf::OR64_X, R2, R0, 0, 0);
            self.emit(sbpf::LSH64_X, R1, R3, 0, 0);
        } else {
            self.emit(sbpf::MOV64_X, R0, R2, 0, 0);
            self.emit(sbpf::LSH64_X, R0, R5, 0, 0);
            self.emit(sbpf::RSH64_X, R1, R3, 0, 0);
            self.emit(sbpf::OR64_X, R1, R0, 0, 0);
            self.emit(rsh_hi, R2, R3, 0, 0);
        }
        self.jump(sbpf::JA, 0, 0, 0, done);
        // s >= 64: one word moves into the other.
        self.place(big);
        self.emit(sbpf::ADD64_K, R3, 0, 0, -64);
        if left {
            self.emit(sbpf::MOV64_X, R2, R1, 0, 0);
            self.emit(sbpf::LSH64_X, R2, R3, 0, 0);
            self.emit(sbpf::MOV64_K, R1, 0, 0, 0);
        } else {
            self.emit(sbpf::MOV64_X, R1, R2, 0, 0);
            self.emit(rsh_hi, R1, R3, 0, 0);
            if arith {
                self.emit(sbpf::ARSH64_K, R2, 0, 0, 63);
            } else {
                self.emit(sbpf::MOV64_K, R2, 0, 0, 0);
            }
        }
        self.place(done);
        self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
        self.emit(sbpf::MOV64_X, R1, R2, 0, 0);
    }

    /// r0 = (r1, r2) op (r3, r4) for a comparison, the high words compared
    /// as signed when `signed`; keeps r1..r4.
    fn cmp128(&mut self, op: BinOp, signed: bool) {
        let (no, end) = (self.new_label(), self.new_label());
        match op {
            BinOp::Eq | BinOp::Ne => {
                let (hit, miss) = if op == BinOp::Eq { (1, 0) } else { (0, 1) };
                self.emit(sbpf::MOV64_K, R0, 0, 0, miss);
                self.jump(sbpf::JNE_X, R1, R3, 0, end);
                self.jump(sbpf::JNE_X, R2, R4, 0, end);
                self.emit(sbpf::MOV64_K, R0, 0, 0, hit);
            }
            _ => {
                // The high words decide unless they are equal.
                let (hi, lo) = match op {
                    BinOp::Lt => (sbpf::JLT_X, sbpf::JLT_X),
                    BinOp::Le => (sbpf::JLT_X, sbpf::JLE_X),
                    BinOp::Gt => (sbpf::JGT_X, sbpf::JGT_X),
                    _ => (sbpf::JGT_X, sbpf::JGE_X),
                };
                let hi = match (signed, hi) {
                    (true, sbpf::JLT_X) => sbpf::JSLT_X,
                    (true, _) => sbpf::JSGT_X,
                    _ => hi,
                };
                self.emit(sbpf::MOV64_K, R0, 0, 0, 1);
                self.jump(hi, R2, R4, 0, end);
                self.jump(sbpf::JNE_X, R2, R4, 0, no);
                self.jump(lo, R1, R3, 0, end);
                self.place(no);
                self.emit(sbpf::MOV64_K, R0, 0, 0, 0);
            }
        }
        self.place(end);
    }

    /// `wrapping_*`, `min` and `max` on a 128-bit receiver, now in r0 and r1.
    fn method128(&mut self, name: &str, ty: Type, arg: &Expr, pos: Pos) -> Result<Type, Error> {
        let slot = self.alloc(2, pos)?;
        self.store_value(slot, ty);
        let u = self.expr(arg, Some(ty))?;
        if u != ty {
            return Err(Error::at(pos, format!("`{name}` needs two integers of the same type")));
        }
        self.emit(sbpf::MOV64_X, R3, R0, 0, 0);
        self.emit(sbpf::MOV64_X, R4, R1, 0, 0);
        self.load(R1, slot);
        self.load(R2, slot + 1);
        self.next_slot = slot;
        match name {
            "wrapping_add" => self.add128_into_r0_r1(),
            "wrapping_sub" => self.sub128_into_r0_r1(),
            "wrapping_mul" => self.call_helper(Helper::Mul),
            _ => {
                self.cmp128(if name == "min" { BinOp::Le } else { BinOp::Ge }, ty.is_signed());
                // Keep a when the comparison holds, else take b.
                self.emit(sbpf::JNE_K, R0, 0, 2, 0);
                self.emit(sbpf::MOV64_X, R1, R3, 0, 0);
                self.emit(sbpf::MOV64_X, R2, R4, 0, 0);
                self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
                self.emit(sbpf::MOV64_X, R1, R2, 0, 0);
            }
        }
        Ok(ty)
    }

    /// `reg = reg & 0xffff_ffff`.
    fn low32(&mut self, reg: Reg) {
        self.emit(sbpf::LSH64_K, reg, 0, 0, 32);
        self.emit(sbpf::RSH64_K, reg, 0, 0, 32);
    }

    /// `count` = the number of leading zero bits of `work`, which is not
    /// zero; `work` ends shifted left by that much. Uses `tmp`.
    fn leading_zeros(&mut self, count: Reg, work: Reg, tmp: Reg) {
        self.emit(sbpf::MOV64_K, count, 0, 0, 0);
        for bits in [32, 16, 8, 4, 2, 1] {
            self.emit(sbpf::MOV64_X, tmp, work, 0, 0);
            self.emit(sbpf::RSH64_K, tmp, 0, 0, 64 - bits);
            self.emit(sbpf::JNE_K, tmp, 0, 2, 0);
            self.emit(sbpf::ADD64_K, count, 0, 0, bits);
            self.emit(sbpf::LSH64_K, work, 0, 0, bits);
        }
    }

    /// Corrects `DivWide`'s estimate of a quotient digit `q` (r0), with
    /// `rhat` (r2), divisor digits `vn1` (r5) and `vn0` (r6), and the next
    /// dividend digit `un`: while `q >= 2^32 || q * vn0 > rhat * 2^32 + un`,
    /// `q -= 1` and `rhat += vn1`, stopping once `rhat >= 2^32`. Uses r4, r8.
    fn correct_digit(&mut self, un: Reg) {
        let (again, adjust, done) = (self.new_label(), self.new_label(), self.new_label());
        self.place(again);
        self.emit(sbpf::MOV64_X, R8, R0, 0, 0);
        self.emit(sbpf::RSH64_K, R8, 0, 0, 32);
        self.jump(sbpf::JNE_K, R8, 0, 0, adjust);
        self.emit(sbpf::MOV64_X, R8, R0, 0, 0);
        self.emit(sbpf::MUL64_X, R8, R6, 0, 0);
        self.emit(sbpf::MOV64_X, R4, R2, 0, 0);
        self.emit(sbpf::LSH64_K, R4, 0, 0, 32);
        self.emit(sbpf::ADD64_X, R4, un, 0, 0);
        self.jump(sbpf::JGT_X, R8, R4, 0, adjust);
        self.jump(sbpf::JA, 0, 0, 0, done);
        self.place(adjust);
        self.emit(sbpf::ADD64_K, R0, 0, 0, -1);
        self.emit(sbpf::ADD64_X, R2, R5, 0, 0);
        self.emit(sbpf::MOV64_X, R8, R2, 0, 0);
        self.emit(sbpf::RSH64_K, R8, 0, 0, 32);
        self.jump(sbpf::JEQ_K, R8, 0, 0, again);
        self.place(done);
    }

    fn emit_helper(&mut self, helper: Helper) {
        let slot = |n: i16| -8 * n;
        match helper {
            Helper::MulWide => {
                // In: r1 = x, r2 = y. Out: r0 = low, r1 = high word of x * y.
                self.emit(sbpf::MOV64_X, R3, R1, 0, 0);
                self.emit(sbpf::RSH64_K, R3, 0, 0, 32); // xh
                self.low32(R1); // xl
                self.emit(sbpf::MOV64_X, R4, R2, 0, 0);
                self.emit(sbpf::RSH64_K, R4, 0, 0, 32); // yh
                self.low32(R2); // yl
                self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
                self.emit(sbpf::MUL64_X, R0, R2, 0, 0); // p0 = xl * yl
                self.emit(sbpf::MUL64_X, R1, R4, 0, 0); // p1 = xl * yh
                self.emit(sbpf::MUL64_X, R2, R3, 0, 0); // p2 = yl * xh
                self.emit(sbpf::MUL64_X, R3, R4, 0, 0); // p3 = xh * yh
                // mid = (p0 >> 32) + low32(p1) + low32(p2), below 3 * 2^32.
                self.emit(sbpf::MOV64_X, R4, R0, 0, 0);
                self.emit(sbpf::RSH64_K, R4, 0, 0, 32);
                self.emit(sbpf::MOV64_X, R5, R1, 0, 0);
                self.low32(R5);
                self.emit(sbpf::ADD64_X, R4, R5, 0, 0);
                self.emit(sbpf::MOV64_X, R5, R2, 0, 0);
                self.low32(R5);
                self.emit(sbpf::ADD64_X, R4, R5, 0, 0);
                // high = p3 + (p1 >> 32) + (p2 >> 32) + (mid >> 32)
                self.emit(sbpf::RSH64_K, R1, 0, 0, 32);
                self.emit(sbpf::ADD64_X, R3, R1, 0, 0);
                self.emit(sbpf::RSH64_K, R2, 0, 0, 32);
                self.emit(sbpf::ADD64_X, R3, R2, 0, 0);
                self.emit(sbpf::MOV64_X, R5, R4, 0, 0);
                self.emit(sbpf::RSH64_K, R5, 0, 0, 32);
                self.emit(sbpf::ADD64_X, R3, R5, 0, 0);
                // low = low32(p0) | mid << 32
                self.low32(R0);
                self.emit(sbpf::LSH64_K, R4, 0, 0, 32);
                self.emit(sbpf::OR64_X, R0, R4, 0, 0);
                self.emit(sbpf::MOV64_X, R1, R3, 0, 0);
            }
            Helper::Mul => {
                // In: a = (r1, r2), b = (r3, r4). Out: (r0, r1) = a * b,
                // wrapping, and r2 = 1 if that overflowed, else 0.
                self.emit(sbpf::MOV64_K, R9, 0, 0, 0);
                self.emit(sbpf::JEQ_K, R2, 0, 2, 0);
                self.emit(sbpf::JEQ_K, R4, 0, 1, 0);
                self.emit(sbpf::MOV64_K, R9, 0, 0, 1); // both high words set
                // c1 = al * bh, overflowed iff al != 0 and c1 / al != bh.
                self.emit(sbpf::MOV64_X, R6, R1, 0, 0);
                self.emit(sbpf::MUL64_X, R6, R4, 0, 0);
                self.emit(sbpf::JEQ_K, R1, 0, 4, 0);
                self.emit(sbpf::MOV64_X, R5, R6, 0, 0);
                self.emit(sbpf::DIV64_X, R5, R1, 0, 0);
                self.emit(sbpf::JEQ_X, R5, R4, 1, 0);
                self.emit(sbpf::MOV64_K, R9, 0, 0, 1);
                // c2 = ah * bl, likewise.
                self.emit(sbpf::MOV64_X, R7, R2, 0, 0);
                self.emit(sbpf::MUL64_X, R7, R3, 0, 0);
                self.emit(sbpf::JEQ_K, R3, 0, 4, 0);
                self.emit(sbpf::MOV64_X, R5, R7, 0, 0);
                self.emit(sbpf::DIV64_X, R5, R3, 0, 0);
                self.emit(sbpf::JEQ_X, R5, R2, 1, 0);
                self.emit(sbpf::MOV64_K, R9, 0, 0, 1);
                // Unless both high words are set, one of c1, c2 is zero, so
                // this sum is exact; otherwise the flag is already set.
                self.emit(sbpf::ADD64_X, R6, R7, 0, 0);
                self.emit(sbpf::MOV64_X, R2, R3, 0, 0);
                self.call_helper(Helper::MulWide); // al * bl; r6..r9 survive
                self.emit(sbpf::ADD64_X, R1, R6, 0, 0);
                self.emit(sbpf::JGE_X, R1, R6, 1, 0);
                self.emit(sbpf::MOV64_K, R9, 0, 0, 1);
                self.emit(sbpf::MOV64_X, R2, R9, 0, 0);
            }
            Helper::DivWide => {
                // In: r1 = u1, r2 = u0, r3 = v, with v != 0 and u1 < v.
                // Out: r0 = (u1 * 2^64 + u0) / v, r1 = the remainder.
                self.emit(sbpf::MOV64_X, R5, R3, 0, 0);
                self.leading_zeros(R4, R5, R6); // s in r4; r5 = v << s
                self.emit(sbpf::MOV64_X, R3, R5, 0, 0); // vn
                self.emit(sbpf::RSH64_K, R5, 0, 0, 32); // vn1
                self.emit(sbpf::MOV64_X, R6, R3, 0, 0);
                self.low32(R6); // vn0
                // un32 = u1 << s | u0 >> (64 - s)
                self.emit(sbpf::LSH64_X, R1, R4, 0, 0);
                self.emit(sbpf::JEQ_K, R4, 0, 5, 0);
                self.emit(sbpf::MOV64_K, R7, 0, 0, 64);
                self.emit(sbpf::SUB64_X, R7, R4, 0, 0);
                self.emit(sbpf::MOV64_X, R8, R2, 0, 0);
                self.emit(sbpf::RSH64_X, R8, R7, 0, 0);
                self.emit(sbpf::OR64_X, R1, R8, 0, 0);
                self.emit(sbpf::LSH64_X, R2, R4, 0, 0); // un10
                self.emit(sbpf::MOV64_X, R7, R2, 0, 0);
                self.emit(sbpf::RSH64_K, R7, 0, 0, 32); // un1
                self.emit(sbpf::MOV64_X, R8, R2, 0, 0);
                self.low32(R8); // un0
                self.emit(sbpf::STXDW, R10, R4, slot(1), 0);
                self.emit(sbpf::STXDW, R10, R8, slot(2), 0);
                // First digit: q1 = un32 / vn1, rhat = un32 % vn1.
                self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
                self.emit(sbpf::DIV64_X, R0, R5, 0, 0);
                self.emit(sbpf::MOV64_X, R2, R1, 0, 0);
                self.emit(sbpf::MOD64_X, R2, R5, 0, 0);
                self.correct_digit(R7);
                // un21 = un32 * 2^32 + un1 - q1 * vn (wrapping)
                self.emit(sbpf::LSH64_K, R1, 0, 0, 32);
                self.emit(sbpf::ADD64_X, R1, R7, 0, 0);
                self.emit(sbpf::MOV64_X, R8, R0, 0, 0);
                self.emit(sbpf::MUL64_X, R8, R3, 0, 0);
                self.emit(sbpf::SUB64_X, R1, R8, 0, 0);
                self.emit(sbpf::STXDW, R10, R0, slot(3), 0); // q1
                // Second digit, from un21.
                self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
                self.emit(sbpf::DIV64_X, R0, R5, 0, 0);
                self.emit(sbpf::MOV64_X, R2, R1, 0, 0);
                self.emit(sbpf::MOD64_X, R2, R5, 0, 0);
                self.emit(sbpf::LDXDW, R7, R10, slot(2), 0); // un0
                self.correct_digit(R7);
                // remainder = (un21 * 2^32 + un0 - q0 * vn) >> s
                self.emit(sbpf::LSH64_K, R1, 0, 0, 32);
                self.emit(sbpf::ADD64_X, R1, R7, 0, 0);
                self.emit(sbpf::MOV64_X, R8, R0, 0, 0);
                self.emit(sbpf::MUL64_X, R8, R3, 0, 0);
                self.emit(sbpf::SUB64_X, R1, R8, 0, 0);
                self.emit(sbpf::LDXDW, R4, R10, slot(1), 0);
                self.emit(sbpf::RSH64_X, R1, R4, 0, 0);
                // quotient = q1 * 2^32 + q0
                self.emit(sbpf::LDXDW, R8, R10, slot(3), 0);
                self.emit(sbpf::LSH64_K, R8, 0, 0, 32);
                self.emit(sbpf::ADD64_X, R0, R8, 0, 0);
            }
            Helper::DivRem => {
                // In: a = (r1, r2), b = (r3, r4) != 0. Out: quotient in
                // (r0, r1), remainder in (r2, r3).
                let (wide, big, go, small, more, done) = (
                    self.new_label(),
                    self.new_label(),
                    self.new_label(),
                    self.new_label(),
                    self.new_label(),
                    self.new_label(),
                );
                self.jump(sbpf::JNE_K, R4, 0, 0, big);
                self.jump(sbpf::JNE_K, R2, 0, 0, wide);
                // Both fit a u64.
                self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
                self.emit(sbpf::DIV64_X, R0, R3, 0, 0);
                self.emit(sbpf::MOV64_X, R2, R1, 0, 0);
                self.emit(sbpf::MOD64_X, R2, R3, 0, 0);
                self.emit(sbpf::MOV64_K, R1, 0, 0, 0);
                self.emit(sbpf::MOV64_K, R3, 0, 0, 0);
                self.emit(sbpf::EXIT, 0, 0, 0, 0);
                // The divisor fits a u64: the high word, then DivWide.
                self.place(wide);
                self.emit(sbpf::MOV64_X, R9, R2, 0, 0);
                self.emit(sbpf::DIV64_X, R9, R3, 0, 0); // quotient's high word
                self.emit(sbpf::MOV64_X, R5, R2, 0, 0);
                self.emit(sbpf::MOD64_X, R5, R3, 0, 0);
                self.emit(sbpf::MOV64_X, R2, R1, 0, 0);
                self.emit(sbpf::MOV64_X, R1, R5, 0, 0);
                self.call_helper(Helper::DivWide);
                self.emit(sbpf::MOV64_X, R2, R1, 0, 0);
                self.emit(sbpf::MOV64_K, R3, 0, 0, 0);
                self.emit(sbpf::MOV64_X, R1, R9, 0, 0);
                self.emit(sbpf::EXIT, 0, 0, 0, 0);
                // The divisor needs two words, so the quotient fits one.
                self.place(big);
                self.jump(sbpf::JLT_X, R2, R4, 0, small);
                self.jump(sbpf::JNE_X, R2, R4, 0, go);
                self.jump(sbpf::JLT_X, R1, R3, 0, small);
                self.place(go);
                for (n, reg) in [(1, R1), (2, R2), (3, R3), (4, R4)] {
                    self.emit(sbpf::STXDW, R10, reg, slot(n), 0);
                }
                self.emit(sbpf::MOV64_X, R5, R4, 0, 0);
                self.leading_zeros(R6, R5, R0); // n in r6
                // v1 = the top 64 bits of b << n
                self.emit(sbpf::MOV64_X, R3, R4, 0, 0);
                self.emit(sbpf::LSH64_X, R3, R6, 0, 0);
                self.emit(sbpf::LDXDW, R5, R10, slot(3), 0);
                self.emit(sbpf::JEQ_K, R6, 0, 4, 0);
                self.emit(sbpf::MOV64_K, R0, 0, 0, 64);
                self.emit(sbpf::SUB64_X, R0, R6, 0, 0);
                self.emit(sbpf::RSH64_X, R5, R0, 0, 0);
                self.emit(sbpf::OR64_X, R3, R5, 0, 0);
                // a >> 1, so that DivWide's quotient fits.
                self.emit(sbpf::LDXDW, R1, R10, slot(2), 0);
                self.emit(sbpf::RSH64_K, R1, 0, 0, 1);
                self.emit(sbpf::LDXDW, R2, R10, slot(1), 0);
                self.emit(sbpf::RSH64_K, R2, 0, 0, 1);
                self.emit(sbpf::LDXDW, R0, R10, slot(2), 0);
                self.emit(sbpf::LSH64_K, R0, 0, 0, 63);
                self.emit(sbpf::OR64_X, R2, R0, 0, 0);
                self.call_helper(Helper::DivWide); // r6..r9 survive the call
                // q = q1 >> (63 - n), less one unless zero: now q is the
                // quotient or one short of it.
                self.emit(sbpf::MOV64_K, R5, 0, 0, 63);
                self.emit(sbpf::SUB64_X, R5, R6, 0, 0);
                self.emit(sbpf::RSH64_X, R0, R5, 0, 0);
                self.emit(sbpf::JEQ_K, R0, 0, 1, 0);
                self.emit(sbpf::ADD64_K, R0, 0, 0, -1);
                self.emit(sbpf::MOV64_X, R7, R0, 0, 0);
                // t = a - q * b, where q * b = wide(q, bl) + (q * bh) << 64.
                self.emit(sbpf::MOV64_X, R1, R0, 0, 0);
                self.emit(sbpf::LDXDW, R2, R10, slot(3), 0);
                self.call_helper(Helper::MulWide);
                self.emit(sbpf::LDXDW, R5, R10, slot(4), 0);
                self.emit(sbpf::MUL64_X, R5, R7, 0, 0);
                self.emit(sbpf::ADD64_X, R1, R5, 0, 0);
                self.emit(sbpf::LDXDW, R2, R10, slot(1), 0);
                self.emit(sbpf::LDXDW, R3, R10, slot(2), 0);
                self.emit(sbpf::MOV64_X, R4, R2, 0, 0);
                self.emit(sbpf::SUB64_X, R4, R0, 0, 0);
                self.emit(sbpf::SUB64_X, R3, R1, 0, 0);
                self.emit(sbpf::JGE_X, R2, R0, 1, 0);
                self.emit(sbpf::ADD64_K, R3, 0, 0, -1);
                // If t >= b, one more: q += 1, t -= b.
                self.emit(sbpf::LDXDW, R5, R10, slot(3), 0);
                self.emit(sbpf::LDXDW, R8, R10, slot(4), 0);
                self.jump(sbpf::JGT_X, R3, R8, 0, more);
                self.jump(sbpf::JNE_X, R3, R8, 0, done);
                self.jump(sbpf::JLT_X, R4, R5, 0, done);
                self.place(more);
                self.emit(sbpf::ADD64_K, R7, 0, 0, 1);
                self.emit(sbpf::MOV64_X, R2, R4, 0, 0);
                self.emit(sbpf::SUB64_X, R4, R5, 0, 0);
                self.emit(sbpf::SUB64_X, R3, R8, 0, 0);
                self.emit(sbpf::JGE_X, R2, R5, 1, 0);
                self.emit(sbpf::ADD64_K, R3, 0, 0, -1);
                self.place(done);
                self.emit(sbpf::MOV64_X, R0, R7, 0, 0);
                self.emit(sbpf::MOV64_K, R1, 0, 0, 0);
                self.emit(sbpf::MOV64_X, R2, R4, 0, 0);
                self.emit(sbpf::EXIT, 0, 0, 0, 0);
                // a < b: the quotient is zero and the remainder a.
                self.place(small);
                self.emit(sbpf::MOV64_X, R3, R2, 0, 0);
                self.emit(sbpf::MOV64_X, R2, R1, 0, 0);
                self.emit(sbpf::MOV64_K, R1, 0, 0, 0);
                self.emit(sbpf::MOV64_K, R0, 0, 0, 0);
            }
        }
        self.emit(sbpf::EXIT, 0, 0, 0, 0);
    }
}

/// Whether a block always ends by returning, so it needs no value.
/// Whether a block never finishes normally, so it needs no value (Rust's
/// `!`): its last expression is a `return`, an `abort()`, a `loop` that no
/// `break` leaves, an `if` whose branches both diverge, or such a block.
fn ends_in_return(b: &Block) -> bool {
    let last = b.tail.as_deref().or_else(|| match b.stmts.last() {
        Some(Stmt::Expr(e)) => Some(e),
        _ => None,
    });
    last.is_some_and(diverges)
}

fn diverges(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Return(_) => true,
        ExprKind::Call(path, _) => path.last().is_some_and(|n| n == "abort"),
        ExprKind::Loop(body) => !breaks(body),
        ExprKind::Block(b) => ends_in_return(b),
        ExprKind::If(_, then, Some(els)) => ends_in_return(then) && diverges(els),
        _ => false,
    }
}

/// Whether a `break` in this loop body leaves it: one not inside a loop
/// nested in it.
fn breaks(b: &Block) -> bool {
    fn expr(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Break => true,
            ExprKind::Loop(_) | ExprKind::While(..) => false,
            ExprKind::Unary(_, x) | ExprKind::Field(x, _) | ExprKind::Cast(x, _) => expr(x),
            ExprKind::Binary(_, l, r) | ExprKind::Assign(l, _, r) | ExprKind::Index(l, r) => expr(l) || expr(r),
            ExprKind::Call(_, args) | ExprKind::Array(args) | ExprKind::Tuple(args) => args.iter().any(expr),
            ExprKind::StructLit(_, fields) => fields.iter().any(|(_, x)| expr(x)),
            ExprKind::Repeat(x, _) => expr(x),
            ExprKind::MethodCall(recv, _, args) => expr(recv) || args.iter().any(expr),
            ExprKind::If(c, then, els) => expr(c) || breaks(then) || els.as_deref().is_some_and(expr),
            ExprKind::Block(b) => breaks(b),
            ExprKind::Return(Some(x)) => expr(x),
            _ => false,
        }
    }
    b.stmts.iter().any(|s| match s {
        Stmt::Let { init, .. } => expr(init),
        Stmt::Expr(e) => expr(e),
    }) || b.tail.as_deref().is_some_and(expr)
}

/// Every constant's value, each evaluated after the constants it names.
/// Every constant's value and type, for `mono`.
pub(crate) fn const_values(program: &Program) -> Result<HashMap<String, (u128, Type)>, Error> {
    eval_consts(program)
}

fn eval_consts(program: &Program) -> Result<HashMap<String, (u128, Type)>, Error> {
    let mut defs: HashMap<&str, &ConstDef> = HashMap::new();
    for item in &program.items {
        if let Item::Const(c) = item {
            if defs.insert(&c.name, c).is_some() {
                return Err(Error::at(c.pos, format!("constant `{}` is defined twice", c.name)));
            }
        }
    }
    fn visit<'a>(
        c: &'a ConstDef,
        defs: &HashMap<&str, &'a ConstDef>,
        done: &mut HashMap<String, (u128, Type)>,
        stack: &mut Vec<&'a str>,
    ) -> Result<(), Error> {
        if done.contains_key(&c.name) {
            return Ok(());
        }
        if let Some(at) = stack.iter().position(|n| *n == c.name) {
            let mut chain: Vec<&str> = stack[at..].to_vec();
            chain.push(&c.name);
            return Err(Error::at(c.pos, format!("constant `{}` depends on itself: {}", c.name, chain.join(" -> "))));
        }
        stack.push(&c.name);
        let mut names = Vec::new();
        const_names(&c.value, &mut names);
        for n in names {
            if let Some(d) = defs.get(n.as_str()) {
                visit(d, defs, done, stack)?;
            }
        }
        stack.pop();
        let v = const_eval(&c.value, done, c.ty)?;
        let fits = if c.ty.is_signed() { c.ty.fits(v) } else { v <= c.ty.max() };
        if !fits || !c.ty.is_int() {
            return Err(Error::at(c.pos, format!("constant `{}` doesn't fit `{}`", c.name, c.ty.name())));
        }
        done.insert(c.name.clone(), (v, c.ty));
        Ok(())
    }
    let mut done = HashMap::new();
    for item in &program.items {
        if let Item::Const(c) = item {
            visit(c, &defs, &mut done, &mut Vec::new())?;
        }
    }
    Ok(done)
}

/// The names a constant's expression uses.
fn const_names(e: &Expr, out: &mut Vec<String>) {
    match &e.kind {
        ExprKind::Path(p) if p.len() == 1 => out.push(p[0].clone()),
        ExprKind::Cast(x, _) | ExprKind::Unary(_, x) => const_names(x, out),
        ExprKind::Binary(_, l, r) => {
            const_names(l, out);
            const_names(r, out);
        }
        _ => {}
    }
}

/// The type a constant expression has of its own: from a suffix, a
/// constant, a cast or an operand.
fn const_ty(e: &Expr, consts: &HashMap<String, (u128, Type)>) -> Option<Type> {
    match &e.kind {
        ExprKind::Int(_, t) => *t,
        ExprKind::Path(p) if p.len() == 1 => consts.get(&p[0]).map(|c| c.1),
        ExprKind::Path(p) => Type::assoc_const(p).map(|c| c.1),
        ExprKind::Cast(_, to) => Some(*to),
        ExprKind::Unary(_, x) => const_ty(x, consts),
        ExprKind::Binary(BinOp::Shl | BinOp::Shr, l, _) => const_ty(l, consts),
        ExprKind::Binary(_, l, r) => const_ty(l, consts).or_else(|| const_ty(r, consts)),
        _ => None,
    }
}

/// Evaluates a constant's integer expression at compile time, as a `ty`
/// where nothing in it says otherwise: a value in a type's form (see
/// `Type::wrap`). Unsigned arithmetic is checked in 128 bits, the result
/// against the constant's type; signed arithmetic as `i128`, each result
/// against its type.
pub fn const_eval(e: &Expr, consts: &HashMap<String, (u128, Type)>, ty: Type) -> Result<u128, Error> {
    let err = |m: &str| Error::at(e.pos, m.to_string());
    let t = const_ty(e, consts).unwrap_or(ty);
    let overflow = || err("constant expression overflows or isn't supported");
    Ok(match &e.kind {
        ExprKind::Int(v, _) if t.is_signed() && *v > t.max() => return Err(err(&format!("`{v}` doesn't fit `{}`", t.name()))),
        ExprKind::Int(v, _) => *v,
        ExprKind::Path(p) if p.len() == 1 => consts.get(&p[0]).map(|c| c.0).ok_or_else(|| err("unknown constant"))?,
        ExprKind::Path(p) => Type::assoc_const(p).map(|c| c.0).ok_or_else(|| err("unknown constant"))?,
        // A cast keeps the low bits, as at run time: `0x1ff as u8` is 255,
        // `255u8 as i8` is -1.
        ExprKind::Cast(x, to) if to.is_int() => to.wrap(const_eval(x, consts, const_ty(x, consts).unwrap_or(Type::U128))?),
        // `-128i8`: the literal may be one past the largest value.
        ExprKind::Unary(UnOp::Neg, x) if t.is_signed() => match &x.kind {
            ExprKind::Int(v, _) if *v <= t.max() + 1 => (*v as i128).wrapping_neg() as u128,
            _ => {
                let v = (const_eval(x, consts, t)? as i128).checked_neg().ok_or_else(overflow)?;
                Some(v as u128).filter(|v| t.fits(*v)).ok_or_else(overflow)?
            }
        },
        ExprKind::Unary(UnOp::Not, x) if t.is_int() => t.wrap(!const_eval(x, consts, t)?),
        ExprKind::Binary(op, l, r) if t.is_signed() => {
            let a = const_eval(l, consts, t)? as i128;
            let shift = matches!(op, BinOp::Shl | BinOp::Shr);
            let b = const_eval(r, consts, if shift { const_ty(r, consts).unwrap_or(Type::U32) } else { t })?;
            let v = match op {
                BinOp::Add => a.checked_add(b as i128),
                BinOp::Sub => a.checked_sub(b as i128),
                BinOp::Mul => a.checked_mul(b as i128),
                BinOp::Div => a.checked_div(b as i128),
                BinOp::Rem => a.checked_rem(b as i128),
                BinOp::BitAnd => Some(a & b as i128),
                BinOp::BitOr => Some(a | b as i128),
                BinOp::BitXor => Some(a ^ b as i128),
                BinOp::Shl => u32::try_from(b).ok().filter(|s| *s < t.bits()).map(|s| t.wrap((a << s) as u128) as i128),
                BinOp::Shr => u32::try_from(b).ok().filter(|s| *s < t.bits()).map(|s| a >> s),
                _ => None,
            };
            Some(v.ok_or_else(overflow)? as u128).filter(|v| t.fits(*v)).ok_or_else(overflow)?
        }
        ExprKind::Binary(op, l, r) => {
            let (a, b) = (const_eval(l, consts, t)?, const_eval(r, consts, const_ty(r, consts).unwrap_or(t))?);
            let v = match op {
                BinOp::Add => a.checked_add(b),
                BinOp::Sub => a.checked_sub(b),
                BinOp::Mul => a.checked_mul(b),
                BinOp::Div => a.checked_div(b),
                BinOp::Rem => a.checked_rem(b),
                BinOp::BitAnd => Some(a & b),
                BinOp::BitOr => Some(a | b),
                BinOp::BitXor => Some(a ^ b),
                BinOp::Shl => u32::try_from(b).ok().and_then(|s| a.checked_shl(s)),
                BinOp::Shr => u32::try_from(b).ok().and_then(|s| a.checked_shr(s)),
                _ => None,
            };
            v.ok_or_else(overflow)?
        }
        _ => return Err(err("a constant must be an integer expression")),
    })
}
