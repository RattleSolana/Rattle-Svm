//! A reference interpreter for the syntax tree.
//!
//! It runs a program directly, without compiling it, with the semantics
//! rattlec promises: the same typing of literals from their context, the
//! same left-to-right evaluation, the same checked arithmetic and the same
//! panic messages. Differential tests run programs here and in Solana's VM
//! and require the same logs and the same outcome, so a code-generation bug
//! shows up as a disagreement.
//!
//! Memory: the heap (32 KiB at 0x3_0000_0000, zeroed) and the input region
//! (at 0x4_0000_0000, from the caller) can be read and written; anything else
//! faults. Builtins that need the real runtime (cross-program calls, program
//! addresses, `as_ptr`, `log_pubkey`) are reported as unsupported.

use std::collections::HashMap;

use crate::ast::*;

pub const HEAP_START: u64 = 0x3_0000_0000;
pub const HEAP_SIZE: usize = 32 * 1024;
pub const INPUT_START: u64 = 0x4_0000_0000;
/// Struct values live in a stack of their own, as the compiled program's
/// live in its frames: the same addresses, which no program can name (a
/// constant one is refused) and nothing compares.
pub const STACK_START: u64 = 0x2_0000_0000;
const STACK_SIZE: usize = 256 * 1024;

/// Why a run stopped without returning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    /// A checked operation failed; its message has been logged.
    Panic,
    /// `sol::abort()`.
    Abort,
    /// A load or store outside the memory the program can reach, or a log of
    /// invalid UTF-8; the VM fails the same way.
    Fault(String),
    /// Something this interpreter doesn't model.
    Unsupported(String),
    /// More steps than the limit; a sign of a runaway loop.
    StepLimit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// What the program logged, without Solana's `Program log: ` prefix.
    pub logs: Vec<String>,
    /// The entry point's return value, or why it stopped.
    pub result: Result<u64, Stop>,
    /// A floor on the compute units the compiled program spends on the
    /// same run: one per step, and what the runtime charges for each
    /// syscall at least. A run the VM stops for compute must have a large
    /// one.
    pub work: u64,
}

pub struct Config {
    /// The bytes of the input region.
    pub input: Vec<u8>,
    /// What `sol::slot()` returns.
    pub slot: u64,
    /// The rent sysvar's lamports per byte-year and exemption threshold.
    pub rent: (u64, f64),
    pub step_limit: u64,
}

impl Default for Config {
    fn default() -> Config {
        Config { input: Vec::new(), slot: 0, rent: (3480, 2.0), step_limit: 10_000_000 }
    }
}

/// Runs the program's entry point.
pub fn run(program: &Program, config: Config) -> Outcome {
    let mut m = Machine {
        files: &program.files,
        fns: HashMap::new(),
        consts: HashMap::new(),
        structs: HashMap::new(),
        imports: HashMap::new(),
        scopes: Vec::new(),
        ret: Type::Unit,
        logs: Vec::new(),
        heap: vec![0; HEAP_SIZE],
        input: config.input,
        stack: vec![0; STACK_SIZE],
        sp: 0,
        slot: config.slot,
        rent: config.rent,
        steps: 0,
        syscalls: 0,
        step_limit: config.step_limit,
        want_option: None,
    };
    let mut entry = None;
    for item in &program.items {
        match item {
            Item::Mod(_) => {}
            Item::Fn(f) => {
                if f.attrs.iter().any(|a| a == "entrypoint") {
                    entry = Some(f.name.clone());
                }
                m.fns.insert(f.name.clone(), f);
            }
            Item::Const(_) => {}
            Item::Struct(st) => {
                m.structs.insert(st.name.clone(), st.layout());
            }
            Item::Use(paths, _) => {
                for path in paths {
                    let last = path.last().cloned().unwrap_or_default();
                    if last == "*" {
                        for name in BUILTINS {
                            m.imports.insert(name.to_string(), ());
                        }
                    } else {
                        m.imports.insert(last, ());
                    }
                }
            }
        }
    }
    // Constants in any order: evaluate whichever can be, until none can.
    let mut pending: Vec<&ConstDef> =
        program.items.iter().filter_map(|i| if let Item::Const(c) = i { Some(c) } else { None }).collect();
    while !pending.is_empty() {
        let before = pending.len();
        // The code generator's evaluation: constants are compile-time.
        pending.retain(|c| match crate::codegen::const_eval(&c.value, &m.consts, c.ty).ok() {
            Some(v) => {
                m.consts.insert(c.name.clone(), (v, c.ty));
                false
            }
            None => true,
        });
        if pending.len() == before {
            return m.finish(Err(Stop::Unsupported(format!("constant `{}`", pending[0].name))));
        }
    }
    let entry = entry.unwrap_or_else(|| "entrypoint".to_string());
    let Some(f) = m.fns.get(&entry).copied() else {
        return m.finish(Err(Stop::Unsupported("no entry point".into())));
    };
    let args = if f.params.is_empty() { vec![] } else { vec![V::Int(INPUT_START as u128, Type::U64)] };
    let result = match m.call_fn(f, args) {
        Ok(V::Int(v, _)) => Ok(v as u64),
        Ok(other) => Err(Stop::Unsupported(format!("the entry point returned {other:?}"))),
        Err(Flow::Stop(s)) => Err(s),
        Err(_) => Err(Stop::Unsupported("control flow escaped the entry point".into())),
    };
    m.finish(result)
}

const BUILTINS: [&str; 27] = [
    "log", "log_u64", "abort", "load_u8", "load_u16", "load_u32", "load_u64", "load_u128", "store_u8",
    "store_u16", "store_u32", "store_u64", "store_u128", "slot", "invoke_signed", "create_program_address",
    "try_find_program_address", "memcpy", "log_pubkey", "memcmp", "rent_lamports_per_byte_year",
    "rent_exemption_threshold_bits", "rent_minimum", "sha256", "log_data", "walk_table", "generated_loading",
];

/// A value. Integers carry their type, which decides their width.
#[derive(Clone, Debug, PartialEq, Eq)]
enum V {
    Int(u128, Type),
    Bool(bool),
    Bytes(Vec<u8>, Type),
    /// A `&[u8]` over memory: an address and a length (an array field).
    Mem(u64, u64),
    /// A local array: its elements and their type.
    Array(Vec<V>, Type),
    /// A tuple's elements.
    Tuple(Vec<V>),
    /// An `Option`: its value, and its type.
    Opt(Option<Box<V>>, Type),
    /// A `&[T]` other than `&[u8]`: address, length, element type.
    Slice(u64, u64, Type),
    Unit,
}

impl V {
    fn ty(&self) -> Type {
        match self {
            V::Int(_, t) | V::Bytes(_, t) | V::Array(_, t) => *t,
            V::Tuple(items) => Type::tuple(items.iter().map(V::ty).collect()),
            V::Mem(..) => Type::Bytes,
            V::Opt(_, t) => *t,
            V::Slice(_, _, t) => Type::slice(*t),
            V::Bool(_) => Type::Bool,
            V::Unit => Type::Unit,
        }
    }

    /// The value as an integer: integers, and booleans as 0 or 1.
    fn int(&self) -> u128 {
        match self {
            V::Int(v, _) => *v,
            V::Bool(b) => *b as u128,
            _ => 0,
        }
    }

    /// The low machine word of the value.
    fn word(&self) -> u64 {
        self.int() as u64
    }
}

/// How evaluation left an expression other than with a value.
enum Flow {
    Break,
    Continue,
    Return(V),
    Stop(Stop),
}

type R = Result<V, Flow>;

fn stop<T>(s: Stop) -> Result<T, Flow> {
    Err(Flow::Stop(s))
}

fn unsupported<T>(what: impl Into<String>) -> Result<T, Flow> {
    stop(Stop::Unsupported(what.into()))
}


struct Machine<'a> {
    files: &'a [String],
    fns: HashMap<String, &'a FnDef>,
    consts: HashMap<String, (u128, Type)>,
    structs: HashMap<String, Layout>,
    imports: HashMap<String, ()>,
    /// Each scope: a name's value and whether it's `mut`.
    scopes: Vec<HashMap<String, (V, bool)>>,
    ret: Type,
    logs: Vec<String>,
    heap: Vec<u8>,
    input: Vec<u8>,
    /// Struct values, and the first free byte.
    stack: Vec<u8>,
    sp: usize,
    slot: u64,
    rent: (u64, f64),
    steps: u64,
    /// What the runtime charges for the syscalls run, at least.
    syscalls: u64,
    step_limit: u64,
    /// The type the context expects of the call being run, for `Some(..)`.
    want_option: Option<Type>,
}

impl<'a> Machine<'a> {
    fn finish(self, result: Result<u64, Stop>) -> Outcome {
        Outcome { logs: self.logs, result, work: self.steps + self.syscalls }
    }

    fn step(&mut self) -> Result<(), Flow> {
        self.steps += 1;
        if self.steps > self.step_limit {
            return stop(Stop::StepLimit);
        }
        Ok(())
    }

    fn panic(&mut self, pos: crate::error::Pos, what: &str) -> Flow {
        self.logs.push(format!("panicked at {}: {what}", crate::codegen::place(self.files, pos)));
        Flow::Stop(Stop::Panic)
    }

    fn lookup(&self, name: &str) -> Option<&(V, bool)> {
        self.scopes.iter().rev().find_map(|s| s.get(name))
    }

    fn call_fn(&mut self, f: &'a FnDef, args: Vec<V>) -> R {
        let sp = self.sp;
        let saved_scopes = std::mem::replace(&mut self.scopes, vec![HashMap::new()]);
        let saved_ret = std::mem::replace(&mut self.ret, f.ret);
        for (p, v) in f.params.iter().zip(args) {
            self.scopes[0].insert(p.name.clone(), (v, p.mutable));
        }
        let result = match self.block(&f.body, Some(f.ret)) {
            Ok(v) => Ok(v),
            Err(Flow::Return(v)) => Ok(v),
            Err(other) => Err(other),
        };
        self.scopes = saved_scopes;
        self.ret = saved_ret;
        // A struct value it gives is read (copied) before anything else
        // takes these bytes.
        self.sp = sp;
        result
    }

    fn block(&mut self, b: &Block, expected: Option<Type>) -> R {
        let sp = self.sp;
        self.scopes.push(HashMap::new());
        let result = (|| {
            for s in &b.stmts {
                self.stmt(s)?;
            }
            match &b.tail {
                Some(e) => self.expr(e, expected),
                None => Ok(V::Unit),
            }
        })();
        self.scopes.pop();
        if !matches!(result, Ok(V::Int(_, Type::Val(..)))) {
            self.sp = sp;
        }
        result
    }

    fn stmt(&mut self, s: &Stmt) -> Result<(), Flow> {
        match s {
            Stmt::Let { name, mutable, ty, init, .. } => {
                if let Some(Type::Val(s, _)) = ty.or_else(|| self.type_of(init)) {
                    let at = self.alloc_val(s)?;
                    self.value_into(init, s, at)?;
                    self.scopes.last_mut().unwrap().insert(name.clone(), (V::Int(at as u128, Type::Val(s, *mutable)), *mutable));
                    return Ok(());
                }
                let v = self.expr(init, *ty)?;
                self.scopes.last_mut().unwrap().insert(name.clone(), (v, *mutable));
            }
            Stmt::Expr(e) => {
                self.expr(e, None)?;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------- typing

    /// The type of an expression that doesn't depend on its context, with
    /// the same rules as the code generator, plus the locals of the blocks
    /// it contains, which a branch not taken hasn't declared.
    fn type_of(&self, e: &Expr) -> Option<Type> {
        self.type_in(e, &mut Vec::new())
    }

    fn block_type(&self, b: &Block, locals: &mut Vec<(String, Type)>) -> Option<Type> {
        let mark = locals.len();
        for s in &b.stmts {
            if let Stmt::Let { name, ty, init, .. } = s {
                let t = ty.or_else(|| self.type_in(init, locals)).unwrap_or(Type::U64);
                locals.push((name.clone(), t));
            }
        }
        let t = match &b.tail {
            Some(tail) => self.type_in(tail, locals),
            None => Some(Type::Unit),
        };
        locals.truncate(mark);
        t
    }

    fn type_in(&self, e: &Expr, locals: &mut Vec<(String, Type)>) -> Option<Type> {
        match &e.kind {
            ExprKind::Int(_, t) => *t,
            ExprKind::Bool(_) => Some(Type::Bool),
            ExprKind::Str(_) => Some(Type::Str),
            ExprKind::Path(p) if p.len() == 1 => locals
                .iter()
                .rev()
                .find(|(n, _)| *n == p[0])
                .map(|(_, t)| *t)
                .or_else(|| self.lookup(&p[0]).map(|(v, _)| v.ty()))
                .or_else(|| self.consts.get(&p[0]).map(|c| c.1)),
            ExprKind::Path(p) if p.len() == 2 && self.structs.contains_key(&p[0]) => Some(Type::U64),
            ExprKind::Path(p) => Type::assoc_const(p).map(|c| c.1),
            ExprKind::Call(p, args) if p.len() == 1 && p[0] == "Some" && !self.fns.contains_key("Some") => {
                self.type_in(args.first()?, locals).map(Type::option)
            }
            ExprKind::Call(p, _) if p.len() == 2 && p[1] == "slice_at" => self.slice_element(&p[0]).map(Type::slice),
            ExprKind::Call(p, _) if p.last().is_some_and(|l| l == "__str_unchecked") => Some(Type::Str),
            ExprKind::Call(p, _) if p.len() == 2 && p[0] == "sol" && p[1] == "__addr" => Some(Type::U64),
            ExprKind::MethodCall(_, name, _) if matches!(name.as_str(), "is_some" | "is_none" | "is_empty") => Some(Type::Bool),
            ExprKind::MethodCall(recv, name, _) if matches!(name.as_str(), "unwrap" | "expect" | "__some" | "unwrap_or") => {
                match self.type_in(recv, locals)? {
                    Type::Option(t) => Some(*t),
                    _ => None,
                }
            }
            ExprKind::Index(base, _) if matches!(self.type_in(base, locals), Some(Type::Slice(_))) => match self.type_in(base, locals) {
                Some(Type::Slice(t)) => Some(*t),
                _ => None,
            },
            ExprKind::Field(base, name) => match self.type_in(base, locals)? {
                t @ Type::Tuple(_) => t.element(name.parse().ok()?).map(|e| e.0),
                t => self.field(t, name).map(|f| f.1.value_in(crate::codegen::field_mut(t))),
            },
            ExprKind::Tuple(elems) => {
                let ts: Option<Vec<Type>> = elems.iter().map(|e| self.type_in(e, locals)).collect();
                ts.map(Type::tuple)
            }
            ExprKind::Unary(UnOp::Deref, x) => match self.type_in(x, locals)? {
                Type::Struct(s, _) => Some(Type::Val(s, false)),
                _ => None,
            },
            ExprKind::Unary(UnOp::Ref(true), x) => match self.type_in(x, locals)? {
                Type::Val(s, _) | Type::Struct(s, _) => Some(Type::Struct(s, true)),
                _ => None,
            },
            ExprKind::Unary(_, x) => self.type_in(x, locals),
            ExprKind::StructLit(name, _) => Some(Type::Val(Box::leak(name.clone().into_boxed_str()), false)),
            ExprKind::Binary(op, l, r) => {
                if op.is_comparison() || matches!(op, BinOp::And | BinOp::Or) {
                    Some(Type::Bool)
                } else if matches!(op, BinOp::Shl | BinOp::Shr) {
                    self.type_in(l, locals)
                } else {
                    self.type_in(l, locals).or_else(|| self.type_in(r, locals))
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
                if let Some(f) = self.fns.get(name) {
                    return Some(match f.ret {
                        Type::Val(s, _) => Type::Val(s, false),
                        t => t,
                    });
                }
                Some(match name.as_str() {
                    "load_u8" => Type::U8,
                    "load_u16" => Type::U16,
                    "load_u32" => Type::U32,
                    "load_u128" => Type::U128,
                    "load_u64" | "slot" | "invoke_signed" | "create_program_address" | "try_find_program_address" | "rent_lamports_per_byte_year"
                    | "rent_exemption_threshold_bits" | "rent_minimum" | "walk_table" => Type::U64,
                    "generated_loading" => Type::Bool,
                    _ => Type::Unit,
                })
            }
            ExprKind::MethodCall(recv, name, _) if matches!(self.type_in(recv, locals), Some(Type::List(_))) => {
                let Some(Type::List(l)) = self.type_in(recv, locals) else { unreachable!() };
                crate::parser::list_result(l, name)
            }
            ExprKind::Index(base, _) if matches!(self.type_in(base, locals), Some(Type::List(_))) => {
                let Some(Type::List(l)) = self.type_in(base, locals) else { unreachable!() };
                crate::parser::list_result(l, "__index")
            }
            ExprKind::MethodCall(recv, name, _) => match name.as_str() {
                "len" | "as_ptr" => Some(Type::U64),
                "unsigned_abs" => self.type_in(recv, locals).map(crate::codegen::unsigned_of),
                _ => self.type_in(recv, locals),
            },
            ExprKind::Index(base, _) => match &base.kind {
                ExprKind::Field(b, name) => match self.type_in(b, locals).and_then(|t| self.field(t, name)) {
                    Some((_, FieldTy::Array(t, _))) => Some(t),
                    _ => Some(Type::U8),
                },
                // A local array's elements, or a string's bytes.
                _ => match self.type_in(base, locals) {
                    Some(t) if t.is_int() || t == Type::Bool => Some(t),
                    _ => Some(Type::U8),
                },
            },
            ExprKind::Array(v) => v.iter().find_map(|x| self.type_in(x, locals)),
            ExprKind::Repeat(x, _) => self.type_in(x, locals),
            ExprKind::Cast(_, t) => Some(*t),
            ExprKind::If(_, then, _) => self.block_type(then, locals),
            ExprKind::Block(b) => self.block_type(b, locals),
            _ => Some(Type::Unit),
        }
    }

    // -------------------------------------------------------- expressions

    fn expr(&mut self, e: &Expr, expected: Option<Type>) -> R {
        self.step()?;
        let pos = e.pos;
        match &e.kind {
            ExprKind::Generic(p, ..) => unsupported(format!("`{}::<..>` wasn't made concrete", p.join("::"))),
            ExprKind::Int(v, suffix) => {
                let ty = suffix.or(expected.filter(|t| t.is_int())).unwrap_or(Type::U64);
                if *v > ty.max() {
                    return unsupported("a literal that doesn't fit its type");
                }
                Ok(V::Int(*v, ty))
            }
            ExprKind::Bool(b) => Ok(V::Bool(*b)),
            ExprKind::Str(s) => Ok(V::Bytes(s.clone(), if expected == Some(Type::Bytes) { Type::Bytes } else { Type::Str })),
            ExprKind::Path(path) => {
                if path.len() == 1 {
                    if let Some((v, _)) = self.lookup(&path[0]) {
                        return Ok(v.clone());
                    }
                    if let Some(&(v, ty)) = self.consts.get(&path[0]) {
                        return Ok(V::Int(v, ty));
                    }
                }
                if let Some((v, ty)) = Type::assoc_const(path) {
                    return Ok(V::Int(v, ty));
                }
                if path.len() == 1 && path[0] == "None" {
                    let Some(t @ Type::Option(_)) = expected else { return unsupported("`None` of an unknown type") };
                    return Ok(V::Opt(None, t));
                }
                if let (2, Some(layout)) = (path.len(), self.structs.get(&path[0])) {
                    if path[1] == "SIZE" {
                        return Ok(V::Int(layout.size as u128, Type::U64));
                    }
                }
                unsupported(format!("unknown name `{}`", path.join("::")))
            }
            ExprKind::Unary(UnOp::Deref, x) => match self.expr(x, None)? {
                V::Int(a, Type::Struct(s, _)) => Ok(V::Int(a, Type::Val(s, false))),
                _ => unsupported("`*` of a non-reference"),
            },
            ExprKind::Unary(UnOp::Ref(true), x) => match self.expr(x, None)? {
                V::Int(a, Type::Val(s, _) | Type::Struct(s, _)) => Ok(V::Int(a, Type::Struct(s, true))),
                _ => unsupported("`&mut` of a non-struct"),
            },
            ExprKind::StructLit(name, _) => {
                let s: &'static str = Box::leak(name.clone().into_boxed_str());
                let at = self.alloc_val(s)?;
                self.value_into(e, s, at)?;
                Ok(V::Int(at as u128, Type::Val(s, false)))
            }
            ExprKind::Unary(op, x) => {
                // A negative literal: `-128i8` fits where `128i8` doesn't.
                if let (UnOp::Neg, ExprKind::Int(v, suffix)) = (op, &x.kind) {
                    let ty = suffix.or(expected.filter(|t| t.is_int())).unwrap_or(Type::U64);
                    if ty.is_signed() {
                        if *v > ty.max() + 1 {
                            return unsupported("a literal that doesn't fit its type");
                        }
                        return Ok(V::Int((*v as i128).wrapping_neg() as u128, ty));
                    }
                }
                let v = self.expr(x, expected)?;
                match (op, v) {
                    (UnOp::Not, V::Bool(b)) => Ok(V::Bool(!b)),
                    (UnOp::Not, V::Int(a, t)) => Ok(V::Int(t.wrap(!a), t)),
                    (UnOp::Neg, V::Int(a, t)) if t.is_signed() => match (a as i128).checked_neg().map(|n| n as u128).filter(|n| t.fits(*n)) {
                        Some(n) => Ok(V::Int(n, t)),
                        None => Err(self.panic(pos, "attempt to negate with overflow")),
                    },
                    _ => unsupported("negation"),
                }
            }
            ExprKind::Binary(op, l, r) => self.binary(*op, l, r, expected, pos),
            ExprKind::Tuple(elems) => {
                let want = match expected {
                    Some(Type::Tuple(ts)) if ts.len() == elems.len() => Some(ts),
                    _ => None,
                };
                let mut items = Vec::new();
                for (i, e) in elems.iter().enumerate() {
                    items.push(self.expr(e, want.map(|w| w[i]))?);
                }
                Ok(V::Tuple(items))
            }
            ExprKind::Field(base, name) if matches!(self.type_of(base), Some(Type::Tuple(_))) => {
                let V::Tuple(items) = self.expr(base, None)? else { return unsupported("an element of a non-tuple") };
                let Some(v) = name.parse::<usize>().ok().and_then(|i| items.get(i).cloned()) else { return unsupported("a missing element") };
                Ok(v)
            }
            ExprKind::Field(base, name) => {
                let b = self.expr(base, None)?;
                let Some((off, ft)) = self.field(b.ty(), name) else { return unsupported("an unknown field") };
                let at = b.word().wrapping_add(off);
                let m = crate::codegen::field_mut(b.ty());
                match ft {
                    FieldTy::Keys(n) => Ok(V::Slice(at, n, Type::Bytes)),
                    FieldTy::Structs(t, n, ..) => Ok(V::Slice(at, n, t.with_mut(m))),
                    FieldTy::Embed(t, ..) => Ok(V::Int(at as u128, t.with_mut(m))),
                    FieldTy::List(..) => Ok(V::Int(at as u128, ft.value_in(m))),
                    FieldTy::Bytes(n) => Ok(V::Mem(at, n)),
                    FieldTy::Array(..) => unsupported("an array field used whole"),
                    FieldTy::Scalar(Type::Bool) => Ok(V::Bool(self.read(at, 1)?[0] != 0)),
                    FieldTy::Scalar(t) => {
                        let bytes = self.read(at, t.bits() as u64 / 8)?;
                        let v = bytes.iter().rev().fold(0u128, |acc, b| acc << 8 | *b as u128);
                        Ok(V::Int(t.wrap(v), t))
                    }
                }
            }
            ExprKind::Assign(place, None, value) if self.value_place(place).is_some() => {
                let (target, s) = self.value_place(place).unwrap();
                let tmp = self.alloc_val(s)?;
                self.value_into(value, s, tmp)?;
                let at = self.expr(target, None)?.word();
                let size = self.structs.get(s).map_or(0, |l| l.size);
                let bytes = self.read(tmp, size)?;
                self.write(at, &bytes)?;
                Ok(V::Unit)
            }
            ExprKind::Assign(place, Some(op), value)
                if !matches!(place.kind, ExprKind::Path(_))
                    && crate::ast::compound_assign(place, *op, value, &|e| self.type_of(e)).is_some() =>
            {
                let block = crate::ast::compound_assign(place, *op, value, &|e| self.type_of(e)).unwrap();
                self.expr(&block, Some(Type::Unit))
            }
            ExprKind::Assign(place, op, value) if matches!(&place.kind, ExprKind::Index(a, _) if matches!(self.type_of(a), Some(Type::List(_)))) => {
                let ExprKind::Index(array, idx) = &place.kind else { unreachable!() };
                let Some(Type::List(l)) = self.type_of(array) else { unreachable!() };
                let value = match op {
                    None => (**value).clone(),
                    Some(op) => Expr { kind: ExprKind::Binary(*op, place.clone(), value.clone()), pos },
                };
                self.list(l, "__set", array, &[(**idx).clone(), value], pos)
            }
            ExprKind::Assign(place, op, value) if matches!(&place.kind, ExprKind::Field(b, _) if matches!(self.type_of(b), Some(Type::Tuple(_)))) => {
                let ExprKind::Field(base, name) = &place.kind else { unreachable!() };
                let ExprKind::Path(p) = &base.kind else { return unsupported("an element of a non-variable tuple") };
                let Some(Type::Tuple(ts)) = self.type_of(base) else { unreachable!() };
                let Some(i) = name.parse::<usize>().ok().filter(|i| *i < ts.len()) else { return unsupported("a missing element") };
                let e = match op {
                    None => (**value).clone(),
                    Some(op) => Expr { kind: ExprKind::Binary(*op, place.clone(), value.clone()), pos },
                };
                let new = self.expr(&e, Some(ts[i]))?;
                for scope in self.scopes.iter_mut().rev() {
                    if let Some((V::Tuple(items), _)) = scope.get_mut(&p[0]) {
                        items[i] = new;
                        break;
                    }
                }
                Ok(V::Unit)
            }
            ExprKind::Assign(place, op, value) if matches!(place.kind, ExprKind::Field(..)) => {
                let ExprKind::Field(base, name) = &place.kind else { unreachable!() };
                let bt = self.type_of(base).unwrap_or(Type::Unit);
                let Some((off, FieldTy::Scalar(vt))) = self.field(bt, name) else { return unsupported("an unknown field") };
                let new = match op {
                    None => self.expr(value, Some(vt))?,
                    Some(op) => {
                        let combined = Expr { kind: ExprKind::Binary(*op, place.clone(), value.clone()), pos };
                        self.expr(&combined, Some(vt))?
                    }
                };
                let at = self.expr(base, None)?.word().wrapping_add(off);
                let size = if vt == Type::Bool { 1 } else { vt.bits() as usize / 8 };
                let bytes: Vec<u8> = (0..size).map(|i| (new.int() >> (8 * i)) as u8).collect();
                self.write(at, &bytes)?;
                Ok(V::Unit)
            }
            ExprKind::Assign(place, op, value) if matches!(&place.kind, ExprKind::Index(a, _) if self.local_array(a).is_some()) => {
                let ExprKind::Index(array, idx) = &place.kind else { unreachable!() };
                let ExprKind::Path(p) = &array.kind else { unreachable!() };
                let vt = self.local_array(array).unwrap().1;
                let new = match op {
                    None => self.expr(value, Some(vt))?,
                    Some(op) => {
                        let combined = Expr { kind: ExprKind::Binary(*op, place.clone(), value.clone()), pos };
                        self.expr(&combined, Some(vt))?
                    }
                };
                let i = self.expr(idx, Some(Type::U64))?.word();
                let n = self.local_array(array).unwrap().0;
                if i >= n {
                    return Err(self.panic(pos, "index out of bounds"));
                }
                for scope in self.scopes.iter_mut().rev() {
                    if let Some((V::Array(items, _), _)) = scope.get_mut(&p[0]) {
                        items[i as usize] = new;
                        break;
                    }
                }
                Ok(V::Unit)
            }
            ExprKind::Assign(place, op, value) if matches!(place.kind, ExprKind::Index(..)) => {
                let ExprKind::Index(array, idx) = &place.kind else { unreachable!() };
                let ExprKind::Field(base, name) = &array.kind else { return unsupported("assignment to a non-field element") };
                let bt = self.type_of(base).unwrap_or(Type::Unit);
                let Some((vt, _)) = self.field(bt, name).and_then(|f| f.1.element()) else { return unsupported("an unknown array") };
                let new = match op {
                    None => self.expr(value, Some(vt))?,
                    Some(op) => {
                        let combined = Expr { kind: ExprKind::Binary(*op, place.clone(), value.clone()), pos };
                        self.expr(&combined, Some(vt))?
                    }
                };
                let (at, _) = self.element_address(array, idx, pos)?;
                let size = if vt == Type::Bool { 1 } else { vt.bits() as usize / 8 };
                let bytes: Vec<u8> = (0..size).map(|i| (new.int() >> (8 * i)) as u8).collect();
                self.write(at, &bytes)?;
                Ok(V::Unit)
            }
            ExprKind::Assign(place, op, value) => {
                let ExprKind::Path(path) = &place.kind else { return unsupported("assignment to a non-variable") };
                let Some((old, _)) = self.lookup(&path[0]).cloned() else { return unsupported("unknown variable") };
                let new = match op {
                    None => self.expr(value, Some(old.ty()))?,
                    Some(op) => {
                        let combined = Expr { kind: ExprKind::Binary(*op, place.clone(), value.clone()), pos };
                        self.expr(&combined, Some(old.ty()))?
                    }
                };
                for scope in self.scopes.iter_mut().rev() {
                    if let Some(slot) = scope.get_mut(&path[0]) {
                        slot.0 = new;
                        break;
                    }
                }
                Ok(V::Unit)
            }
            ExprKind::Call(path, args) => {
                self.want_option = expected;
                self.call(path, args, pos)
            }
            ExprKind::MethodCall(recv, name, args) if matches!(self.type_of(recv), Some(Type::List(_))) => {
                let Some(Type::List(l)) = self.type_of(recv) else { unreachable!() };
                self.list(l, name, recv, args, pos)
            }
            ExprKind::Index(base, idx) if matches!(self.type_of(base), Some(Type::List(_))) => {
                let Some(Type::List(l)) = self.type_of(base) else { unreachable!() };
                self.list(l, "__index", base, std::slice::from_ref(idx), pos)
            }
            ExprKind::MethodCall(recv, name, args) => self.method(recv, name, args, expected, pos),
            ExprKind::Index(base, idx) if self.local_array(base).is_some() => {
                let i = self.expr(idx, Some(Type::U64))?.word();
                let Some((V::Array(items, _), _)) = self.lookup_path(base) else { unreachable!() };
                match items.get(i as usize) {
                    Some(v) => Ok(v.clone()),
                    None => Err(self.panic(pos, "index out of bounds")),
                }
            }
            ExprKind::Array(v) => {
                let want = expected.or_else(|| v.iter().find_map(|x| self.type_of(x)));
                let first = self.expr(&v[0], want)?;
                let t = first.ty();
                let mut items = vec![first];
                for x in &v[1..] {
                    items.push(self.expr(x, Some(t))?);
                }
                Ok(V::Array(items, t))
            }
            ExprKind::Repeat(x, n) => {
                let v = self.expr(x, expected)?;
                let Ok(n) = crate::codegen::const_eval(n, &self.consts, Type::U64) else { return unsupported("an array length") };
                let t = v.ty();
                Ok(V::Array(vec![v; n as usize], t))
            }
            ExprKind::Index(base, idx) if self.array_field(base).is_some() => {
                let (at, t) = self.element_address(base, idx, pos)?;
                self.load_value(at, t)
            }
            ExprKind::Index(base, idx) => {
                let b = self.expr(base, None)?;
                let i = self.expr(idx, Some(Type::U64))?.word();
                if let V::Slice(at, len, t) = b {
                    if i >= len {
                        return Err(self.panic(pos, "index out of bounds"));
                    }
                    let at = at + i * self.element_size(t);
                    return match t {
                        Type::Struct(..) => Ok(V::Int(at as u128, t)),
                        Type::Bytes => Ok(V::Mem(at, 32)),
                        t => self.load_value(at, t),
                    };
                }
                if let V::Mem(at, len) = b {
                    if i >= len {
                        return Err(self.panic(pos, "index out of bounds"));
                    }
                    return Ok(V::Int(self.read(at + i, 1)?[0] as u128, Type::U8));
                }
                let V::Bytes(bytes, _) = b else { return unsupported("indexing a non-slice") };
                match bytes.get(i as usize) {
                    Some(&byte) if i < bytes.len() as u64 => Ok(V::Int(byte as u128, Type::U8)),
                    _ => Err(self.panic(pos, "index out of bounds")),
                }
            }
            ExprKind::Cast(x, to) => {
                let v = self.expr(x, None)?;
                Ok(V::Int(to.wrap(v.int()), *to))
            }
            ExprKind::If(cond, then, els) => {
                if self.condition(cond)? {
                    self.block(then, expected)
                } else {
                    match els {
                        Some(e) => {
                            let then_ty = self.block_type(then, &mut Vec::new());
                            self.expr(e, then_ty.filter(|t| *t != Type::Unit).or(expected))
                        }
                        None => Ok(V::Unit),
                    }
                }
            }
            ExprKind::While(cond, body) => {
                while self.condition(cond)? {
                    match self.block(body, None) {
                        Ok(_) | Err(Flow::Continue) => {}
                        Err(Flow::Break) => break,
                        Err(other) => return Err(other),
                    }
                }
                Ok(V::Unit)
            }
            ExprKind::Loop(body) => {
                loop {
                    self.step()?;
                    match self.block(body, None) {
                        Ok(_) | Err(Flow::Continue) => {}
                        Err(Flow::Break) => break,
                        Err(other) => return Err(other),
                    }
                }
                Ok(V::Unit)
            }
            ExprKind::Block(b) => self.block(b, expected),
            ExprKind::Break => Err(Flow::Break),
            ExprKind::Continue => Err(Flow::Continue),
            ExprKind::Return(value) => {
                let v = match value {
                    Some(v) => self.expr(v, Some(self.ret))?,
                    None => V::Unit,
                };
                Err(Flow::Return(v))
            }
        }
    }

    fn condition(&mut self, cond: &Expr) -> Result<bool, Flow> {
        match self.expr(cond, Some(Type::Bool))? {
            V::Bool(b) => Ok(b),
            _ => unsupported("a non-bool condition"),
        }
    }

    fn binary(&mut self, op: BinOp, l: &Expr, r: &Expr, expected: Option<Type>, pos: crate::error::Pos) -> R {
        if matches!(op, BinOp::And | BinOp::Or) {
            let a = self.condition(l)?;
            if (op == BinOp::And) != a {
                return Ok(V::Bool(a));
            }
            return Ok(V::Bool(self.condition(r)?));
        }
        let shift = matches!(op, BinOp::Shl | BinOp::Shr);
        let context = if op.is_comparison() { None } else { expected };
        let operand = if shift {
            self.type_of(l).or(context)
        } else {
            self.type_of(l).or_else(|| self.type_of(r)).or(context)
        }
        .unwrap_or(Type::U64);
        let lv = self.expr(l, Some(operand))?;
        let lt = lv.ty();
        let rv = self.expr(r, if shift { Some(Type::U32) } else { Some(lt) })?;
        let (a, b) = (lv.int(), rv.int());

        if op.is_comparison() && lt.is_signed() {
            let (a, b) = (a as i128, b as i128);
            return Ok(V::Bool(match op {
                BinOp::Eq => a == b,
                BinOp::Ne => a != b,
                BinOp::Lt => a < b,
                BinOp::Le => a <= b,
                BinOp::Gt => a > b,
                _ => a >= b,
            }));
        }
        if op.is_comparison() {
            return Ok(V::Bool(match op {
                BinOp::Eq => a == b,
                BinOp::Ne => a != b,
                BinOp::Lt => a < b,
                BinOp::Le => a <= b,
                BinOp::Gt => a > b,
                _ => a >= b,
            }));
        }
        if lt == Type::Bool {
            return Ok(V::Bool(match op {
                BinOp::BitAnd => a & b,
                BinOp::BitOr => a | b,
                BinOp::BitXor => a ^ b,
                _ => return unsupported("arithmetic on bools"),
            } != 0));
        }
        if lt.is_signed() {
            return self.signed(op, lt, a, b, pos);
        }
        let max = lt.max();
        let v = match op {
            BinOp::Add => match a.checked_add(b) {
                Some(s) if s <= max => s,
                _ => return Err(self.panic(pos, "attempt to add with overflow")),
            },
            BinOp::Sub => match a.checked_sub(b) {
                Some(d) => d,
                None => return Err(self.panic(pos, "attempt to subtract with overflow")),
            },
            BinOp::Mul => match a.checked_mul(b) {
                Some(p) if p <= max => p,
                _ => return Err(self.panic(pos, "attempt to multiply with overflow")),
            },
            BinOp::Div if b == 0 => return Err(self.panic(pos, "attempt to divide by zero")),
            BinOp::Div => a / b,
            BinOp::Rem if b == 0 => {
                return Err(self.panic(pos, "attempt to calculate the remainder with a divisor of zero"))
            }
            BinOp::Rem => a % b,
            BinOp::BitAnd => a & b,
            BinOp::BitOr => a | b,
            BinOp::BitXor => a ^ b,
            BinOp::Shl if b >= lt.bits() as u128 => return Err(self.panic(pos, "attempt to shift left with overflow")),
            BinOp::Shl => lt.wrap(a << b),
            BinOp::Shr if b >= lt.bits() as u128 => return Err(self.panic(pos, "attempt to shift right with overflow")),
            BinOp::Shr => a >> b,
            _ => unreachable!("handled above"),
        };
        Ok(V::Int(v, lt))
    }

    /// `a op b` for a signed type, both in its form (sign-extended to 128
    /// bits), with Rust's checks.
    fn signed(&mut self, op: BinOp, t: Type, a: u128, b: u128, pos: crate::error::Pos) -> R {
        let (x, y) = (a as i128, b as i128);
        let fit = |v: Option<i128>| v.map(|v| v as u128).filter(|v| t.fits(*v));
        let v = match op {
            BinOp::Add => fit(x.checked_add(y)).ok_or("attempt to add with overflow"),
            BinOp::Sub => fit(x.checked_sub(y)).ok_or("attempt to subtract with overflow"),
            BinOp::Mul => fit(x.checked_mul(y)).ok_or("attempt to multiply with overflow"),
            BinOp::Div if y == 0 => Err("attempt to divide by zero"),
            BinOp::Div => fit(x.checked_div(y)).ok_or("attempt to divide with overflow"),
            BinOp::Rem if y == 0 => Err("attempt to calculate the remainder with a divisor of zero"),
            BinOp::Rem => fit(x.checked_rem(y)).filter(|_| !(y == -1 && x as u128 == t.min_value() as u128)).ok_or("attempt to calculate the remainder with overflow"),
            BinOp::BitAnd => Ok(a & b),
            BinOp::BitOr => Ok(a | b),
            BinOp::BitXor => Ok(a ^ b),
            // The amount as unsigned: a negative one is too large.
            BinOp::Shl if b >= t.bits() as u128 => Err("attempt to shift left with overflow"),
            BinOp::Shl => Ok(t.wrap(a << b)),
            BinOp::Shr if b >= t.bits() as u128 => Err("attempt to shift right with overflow"),
            BinOp::Shr => Ok((x >> b) as u128),
            _ => unreachable!("handled by the caller"),
        };
        match v {
            Ok(v) => Ok(V::Int(v, t)),
            Err(what) => Err(self.panic(pos, what)),
        }
    }

    /// A local array's length and element type, for its name.
    fn local_array(&self, e: &Expr) -> Option<(u64, Type)> {
        match self.lookup_path(e)? {
            (V::Array(items, t), _) => Some((items.len() as u64, *t)),
            _ => None,
        }
    }

    fn lookup_path(&self, e: &Expr) -> Option<&(V, bool)> {
        match &e.kind {
            ExprKind::Path(p) if p.len() == 1 => self.lookup(&p[0]),
            _ => None,
        }
    }

    fn method(&mut self, recv: &Expr, name: &str, args: &[Expr], expected: Option<Type>, pos: crate::error::Pos) -> R {
        if matches!(self.type_of(recv), Some(Type::Option(_))) && matches!(name, "is_some" | "is_none" | "unwrap" | "expect" | "__some" | "unwrap_or") {
            let V::Opt(v, _) = self.expr(recv, None)? else { return unsupported("an option") };
            return match name {
                "is_some" => Ok(V::Bool(v.is_some())),
                "is_none" => Ok(V::Bool(v.is_none())),
                "unwrap_or" => {
                    let Some(Type::Option(inner)) = self.type_of(recv) else { unreachable!() };
                    let d = self.expr(&args[0], Some(*inner))?;
                    Ok(v.map_or(d, |b| *b))
                }
                _ => match v {
                    Some(b) => Ok(*b),
                    None if name == "expect" => {
                        let ExprKind::Str(s) = &args[0].kind else { return unsupported("expect without a literal") };
                        let msg = String::from_utf8_lossy(s).into_owned();
                        Err(self.panic(pos, &msg))
                    }
                    None => Err(self.panic(pos, "called `Option::unwrap()` on a `None` value")),
                },
            };
        }
        match name {
            "is_empty" => match self.expr(recv, None)? {
                V::Bytes(b, _) => Ok(V::Bool(b.is_empty())),
                V::Mem(_, len) | V::Slice(_, len, _) => Ok(V::Bool(len == 0)),
                _ => unsupported("is_empty of a non-slice"),
            },
            "len" if self.local_array(recv).is_some() => Ok(V::Int(self.local_array(recv).unwrap().0 as u128, Type::U64)),
            "abs" | "unsigned_abs" if args.is_empty() => {
                let want = self.type_of(recv).or(expected.filter(|_| name == "abs"));
                let V::Int(a, t) = self.expr(recv, want)? else { return unsupported("abs of a non-integer") };
                if !t.is_signed() {
                    return unsupported("abs of an unsigned integer");
                }
                let x = a as i128;
                if name == "unsigned_abs" {
                    return Ok(V::Int(x.unsigned_abs(), crate::codegen::unsigned_of(t)));
                }
                match x.checked_abs().map(|v| v as u128).filter(|v| t.fits(*v)) {
                    Some(v) => Ok(V::Int(v, t)),
                    None => Err(self.panic(pos, "attempt to negate with overflow")),
                }
            }
            "len" if self.array_field(recv).is_some() => Ok(V::Int(self.array_field(recv).unwrap().1 as u128, Type::U64)),
            "len" => match self.expr(recv, None)? {
                V::Bytes(b, _) => Ok(V::Int(b.len() as u128, Type::U64)),
                V::Mem(_, len) | V::Slice(_, len, _) => Ok(V::Int(len as u128, Type::U64)),
                _ => unsupported("len of a non-slice"),
            },
            "as_ptr" => match self.expr(recv, None)? {
                V::Mem(at, _) | V::Slice(at, _, _) => Ok(V::Int(at as u128, Type::U64)),
                _ => unsupported("the address of a literal"),
            },
            "wrapping_add" | "wrapping_sub" | "wrapping_mul" | "min" | "max" if args.len() == 1 => {
                let ty = self.type_of(recv).or_else(|| self.type_of(&args[0])).or(expected).unwrap_or(Type::U64);
                let a = self.expr(recv, Some(ty))?;
                let t = a.ty();
                let b = self.expr(&args[0], Some(t))?;
                let (a, b) = (a.int(), b.int());
                let v = match name {
                    "wrapping_add" => a.wrapping_add(b),
                    "wrapping_sub" => a.wrapping_sub(b),
                    "wrapping_mul" => a.wrapping_mul(b),
                    "min" if t.is_signed() => (a as i128).min(b as i128) as u128,
                    "max" if t.is_signed() => (a as i128).max(b as i128) as u128,
                    "min" => a.min(b),
                    _ => a.max(b),
                };
                Ok(V::Int(t.wrap(v), t))
            }
            _ => unsupported(format!("method `{name}`")),
        }
    }

    /// A list's method, `l[i]` or `l[i] = v`, as `parser::list_expr` writes
    /// it: the same Rattle the compiler compiles.
    fn list(&mut self, l: &ListTy, method: &str, recv: &Expr, args: &[Expr], pos: crate::error::Pos) -> R {
        let Ok(e) = crate::parser::list_expr(l, method, recv.clone(), args, pos) else { return unsupported("a list method that doesn't compile") };
        let v = self.expr(&e, None)?;
        // A struct element is `&mut` when the list is.
        let want = crate::parser::list_result(l, method).unwrap_or(Type::Unit);
        Ok(match v {
            V::Int(a, Type::Struct(..)) => V::Int(a, want),
            V::Slice(a, n, _) => match want {
                Type::Slice(t) => V::Slice(a, n, *t),
                _ => V::Slice(a, n, Type::Unit),
            },
            V::Opt(x, _) => V::Opt(x.map(|b| Box::new(match *b {
                V::Int(a, Type::Struct(..)) => V::Int(a, l.elem),
                other => other,
            })), want),
            v => v,
        })
    }

    fn call(&mut self, path: &[String], args: &[Expr], pos: crate::error::Pos) -> R {
        let name = path.last().unwrap();
        if path.len() == 2 && path[0] == "sol" && name == "__assert" {
            let msg = match args {
                [_, Expr { kind: ExprKind::Str(m), .. }] => m,
                _ => return unsupported("an `__assert` without a message"),
            };
            let msg = String::from_utf8_lossy(msg).into_owned();
            if self.expr(&args[0], Some(Type::Bool))?.int() == 0 {
                return Err(self.panic(pos, &msg));
            }
            return Ok(V::Unit);
        }
        if path.len() == 2 && path[0] == "sol" && name == "__addr" {
            let [list] = args else { return unsupported("an `__addr` of other than one list") };
            let at = self.expr(list, None)?.word();
            return Ok(V::Int(at as u128, Type::U64));
        }
        if path.len() == 1 && name == "Some" && !self.fns.contains_key("Some") {
            let want = match self.want_option {
                Some(Type::Option(t)) => Some(*t),
                _ => None,
            };
            let v = self.expr(&args[0], want)?;
            let t = match want {
                Some(w) if w.accepts(v.ty()) => w,
                _ => v.ty(),
            };
            return Ok(V::Opt(Some(Box::new(v)), Type::option(t)));
        }
        if path.len() == 2 && path[1] == "slice_at" {
            let Some(elem) = self.slice_element(&path[0]) else { return unsupported("slice_at of an unknown type") };
            let at = self.expr(&args[0], Some(Type::U64))?.word();
            let len = self.expr(&args[1], Some(Type::U64))?.word();
            let size = self.element_size(elem);
            match len.checked_mul(size).and_then(|n| at.checked_add(n)) {
                Some(_) => {}
                None => return Err(self.panic(pos, "slice too long")),
            }
            return Ok(if elem == Type::U8 { V::Mem(at, len) } else { V::Slice(at, len, elem) });
        }
        if name == "__str_unchecked" {
            return match self.expr(&args[0], Some(Type::Bytes))? {
                V::Mem(at, len) => Ok(V::Bytes(self.read(at, len)?, Type::Str)),
                V::Bytes(b, _) => Ok(V::Bytes(b, Type::Str)),
                _ => unsupported("__str_unchecked of a non-slice"),
            };
        }
        if path.len() == 2 && self.structs.contains_key(&path[0]) && path[1] == "zeroed" {
            let s: &'static str = Box::leak(path[0].clone().into_boxed_str());
            let at = self.alloc_val(s)?;
            return Ok(V::Int(at as u128, Type::Val(s, false)));
        }
        if path.len() == 2 && self.structs.contains_key(&path[0]) && path[1] == "at" {
            let at = self.expr(&args[0], Some(Type::U64))?.word();
            return Ok(V::Int(at as u128, Type::struct_ref(&path[0], true)));
        }
        let builtin = (path.len() == 2 && path[0] == "sol")
            || (path.len() == 1 && self.imports.contains_key(name) && !self.fns.contains_key(name));
        if builtin {
            return self.builtin(name, args);
        }
        let Some(f) = self.fns.get(name).copied() else { return unsupported(format!("unknown function `{name}`")) };
        // A struct value comes back to a region of the caller's, made first.
        let dst = match f.ret {
            Type::Val(s, _) => Some((s, self.alloc_val(s)?)),
            _ => None,
        };
        let mut values = Vec::new();
        for (a, p) in args.iter().zip(&f.params) {
            values.push(match p.ty {
                // A copy, in the caller's frame.
                Type::Val(s, _) => {
                    let at = self.alloc_val(s)?;
                    self.value_into(a, s, at)?;
                    // `mut p: S`: its own copy, which it can change.
                    V::Int(at as u128, Type::Val(s, p.mutable))
                }
                // A value where a reference goes: its own bytes.
                Type::Struct(s, m) => match self.expr(a, Some(p.ty))? {
                    V::Int(at, Type::Val(..)) => V::Int(at, Type::Struct(s, m)),
                    v => v,
                },
                t => self.expr(a, Some(t))?,
            });
        }
        let v = self.call_fn(f, values)?;
        match (dst, v) {
            (Some((s, at)), V::Int(from, Type::Val(..))) => {
                let size = self.structs.get(s).map_or(0, |l| l.size);
                let bytes = self.read(from as u64, size)?;
                self.write(at, &bytes)?;
                Ok(V::Int(at as u128, Type::Val(s, false)))
            }
            (_, v) => Ok(v),
        }
    }

    fn builtin(&mut self, name: &str, args: &[Expr]) -> R {
        self.syscalls += match name {
            "log" | "log_u64" | "log_pubkey" | "log_data" | "slot" | "rent_lamports_per_byte_year" | "rent_exemption_threshold_bits" => 100,
            "rent_minimum" => 200,
            "sha256" => 85,
            "memcpy" | "memcmp" => 10,
            "create_program_address" | "try_find_program_address" => 1500,
            "invoke_signed" => 1000,
            _ => 0,
        };
        let width = |n: &str| -> u32 { n.trim_start_matches("load_u").trim_start_matches("store_u").parse().unwrap_or(64) };
        match name {
            "log" => {
                let bytes = match self.expr(&args[0], None)? {
                    V::Bytes(bytes, _) => bytes,
                    V::Mem(at, len) => self.read(at, len)?,
                    _ => return unsupported("log of a non-string"),
                };
                match String::from_utf8(bytes) {
                    Ok(s) => self.logs.push(s),
                    Err(_) => return stop(Stop::Fault("log of invalid UTF-8".into())),
                }
                Ok(V::Unit)
            }
            "log_u64" => {
                let mut w = Vec::new();
                for a in args {
                    w.push(self.expr(a, Some(Type::U64))?.word());
                }
                self.logs.push(format!("{:#x}, {:#x}, {:#x}, {:#x}, {:#x}", w[0], w[1], w[2], w[3], w[4]));
                Ok(V::Unit)
            }
            "abort" => stop(Stop::Abort),
            "slot" => Ok(V::Int(self.slot as u128, Type::U64)),
            "rent_lamports_per_byte_year" => Ok(V::Int(self.rent.0 as u128, Type::U64)),
            "rent_exemption_threshold_bits" => Ok(V::Int(self.rent.1.to_bits() as u128, Type::U64)),
            "walk_table" | "generated_loading" => {
                let Ok(e) = crate::parser::walk_expr(name, crate::error::Pos::default()) else { return unsupported(name) };
                self.expr(&e, None)
            }
            "rent_minimum" => {
                let Ok(e) = crate::parser::rent_minimum_expr(args[0].clone()) else { return unsupported("rent_minimum") };
                self.expr(&e, Some(Type::U64))
            }
            n if n.starts_with("load_u") => {
                let bits = width(n);
                let addr = self.expr(&args[0], Some(Type::U64))?.word();
                let bytes = self.read(addr, (bits / 8) as u64)?;
                let mut v = 0u128;
                for (i, b) in bytes.iter().enumerate() {
                    v |= (*b as u128) << (8 * i);
                }
                let ty = match bits {
                    8 => Type::U8,
                    16 => Type::U16,
                    32 => Type::U32,
                    128 => Type::U128,
                    _ => Type::U64,
                };
                Ok(V::Int(v, ty))
            }
            n if n.starts_with("store_u") => {
                let bits = width(n);
                let ty = match bits {
                    8 => Type::U8,
                    16 => Type::U16,
                    32 => Type::U32,
                    128 => Type::U128,
                    _ => Type::U64,
                };
                let addr = self.expr(&args[0], Some(Type::U64))?.word();
                let value = self.expr(&args[1], Some(ty))?.int();
                let bytes: Vec<u8> = (0..bits / 8).map(|i| (value >> (8 * i)) as u8).collect();
                self.write(addr, &bytes)?;
                Ok(V::Unit)
            }
            "memcpy" => {
                let (to, from, len) = self.three(args)?;
                let bytes = self.read(from, len)?;
                self.write(to, &bytes)?;
                Ok(V::Unit)
            }
            "sha256" => {
                let data = match self.expr(&args[0], Some(Type::Bytes))? {
                    V::Bytes(b, _) => b,
                    V::Mem(at, len) => self.read(at, len)?,
                    _ => return unsupported("sha256 of a non-slice"),
                };
                let out = self.expr(&args[1], Some(Type::U64))?.word();
                self.write(out, &crate::sha256::digest(&data))?;
                Ok(V::Unit)
            }
            "memcmp" => {
                let mut w = Vec::new();
                for a in args {
                    w.push(self.expr(a, Some(Type::U64))?.word());
                }
                let (x, y) = (self.read(w[0], w[2])?, self.read(w[1], w[2])?);
                let diff = x.iter().zip(&y).find(|(p, q)| p != q).map(|(p, q)| *p as i32 - *q as i32).unwrap_or(0);
                self.write(w[3], &diff.to_le_bytes())?;
                Ok(V::Unit)
            }
            other => unsupported(format!("builtin `{other}`")),
        }
    }

    /// A field's offset and type, for a reference of type `t`.
    /// For `s.f` where `f` is a `[T; N]` field of a type other than `u8`,
    /// the element type and length.
    fn array_field(&self, e: &Expr) -> Option<(Type, u64)> {
        let ExprKind::Field(base, name) = &e.kind else { return None };
        match self.field(self.type_of(base)?, name)?.1 {
            FieldTy::Array(t, n) => Some((t, n)),
            _ => None,
        }
    }

    /// The address of `array[idx]` for an array field (`[u8; N]` too),
    /// after checking the index, and the element type.
    fn element_address(&mut self, array: &Expr, idx: &Expr, pos: crate::error::Pos) -> Result<(u64, Type), Flow> {
        let ExprKind::Field(base, name) = &array.kind else { return unsupported("an element of a non-field") };
        let b = self.expr(base, None)?;
        let Some((off, ft)) = self.field(b.ty(), name) else { return unsupported("an unknown field") };
        let Some((t, n)) = ft.element() else { return unsupported("indexing a non-array field") };
        let i = self.expr(idx, Some(Type::U64))?.word();
        if i >= n {
            return Err(self.panic(pos, "index out of bounds"));
        }
        Ok((b.word().wrapping_add(off).wrapping_add(i * FieldTy::Scalar(t).size()), t))
    }

    /// The value of type `t` in memory at `at`.
    fn load_value(&mut self, at: u64, t: Type) -> R {
        if t == Type::Bool {
            return Ok(V::Bool(self.read(at, 1)?[0] != 0));
        }
        let bytes = self.read(at, t.bits() as u64 / 8)?;
        Ok(V::Int(t.wrap(bytes.iter().rev().fold(0u128, |acc, b| acc << 8 | *b as u128)), t))
    }

    fn field(&self, t: Type, name: &str) -> Option<(u64, FieldTy)> {
        let (Type::Struct(s, _) | Type::Val(s, _)) = t else { return None };
        self.structs.get(s)?.fields.iter().find(|f| f.0 == name).map(|f| (f.1, f.2))
    }

    fn slice_element(&self, name: &str) -> Option<Type> {
        if let Some(t) = Type::from_name(name) {
            return Some(t);
        }
        if name == "Pubkey" {
            return Some(Type::Bytes);
        }
        self.structs.contains_key(name).then(|| Type::struct_ref(name, false))
    }

    fn element_size(&self, t: Type) -> u64 {
        match t {
            Type::Bool => 1,
            Type::Bytes => 32,
            Type::Struct(s, _) => self.structs.get(s).map_or(0, |l| l.size),
            t => t.bits() as u64 / 8,
        }
    }

    fn three(&mut self, args: &[Expr]) -> Result<(u64, u64, u64), Flow> {
        let a = self.expr(&args[0], Some(Type::U64))?.word();
        let b = self.expr(&args[1], Some(Type::U64))?.word();
        let c = self.expr(&args[2], Some(Type::U64))?.word();
        Ok((a, b, c))
    }

    /// The region holding `len` bytes at `addr`, and the offset into it.
    fn region(&mut self, addr: u64, len: u64) -> Result<(u8, usize), Flow> {
        let within = |start: u64, size: usize| addr >= start && addr.checked_add(len).is_some_and(|end| end <= start + size as u64);
        if within(HEAP_START, HEAP_SIZE) {
            Ok((0, (addr - HEAP_START) as usize))
        } else if within(INPUT_START, self.input.len()) {
            Ok((1, (addr - INPUT_START) as usize))
        } else if within(STACK_START, self.stack.len()) {
            Ok((2, (addr - STACK_START) as usize))
        } else {
            stop(Stop::Fault(format!("access to {len} bytes at {addr:#x}")))
        }
    }

    fn memory(&mut self, which: u8) -> &mut Vec<u8> {
        match which {
            0 => &mut self.heap,
            1 => &mut self.input,
            _ => &mut self.stack,
        }
    }

    fn read(&mut self, addr: u64, len: u64) -> Result<Vec<u8>, Flow> {
        let (which, at) = self.region(addr, len)?;
        Ok(self.memory(which)[at..at + len as usize].to_vec())
    }

    fn write(&mut self, addr: u64, bytes: &[u8]) -> Result<(), Flow> {
        let (which, at) = self.region(addr, bytes.len() as u64)?;
        self.memory(which)[at..at + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }

    // ------------------------------------------------------ struct values

    /// A zeroed region of the stack for a `s` value: its address.
    fn alloc_val(&mut self, s: &str) -> Result<u64, Flow> {
        let size = self.structs.get(s).map_or(0, |l| l.size) as usize;
        let words = size.div_ceil(8) * 8;
        if self.sp + words > self.stack.len() {
            return stop(Stop::Fault("the stack is full".to_string()));
        }
        let at = self.sp;
        self.stack[at..at + words].fill(0);
        self.sp += words;
        Ok(STACK_START + at as u64)
    }

    /// For `place = value` with a struct value: the expression giving the
    /// address the value goes to, and the struct.
    fn value_place<'e>(&self, place: &'e Expr) -> Option<(&'e Expr, &'static str)> {
        match &place.kind {
            ExprKind::Unary(UnOp::Deref, r) => match self.type_of(r)? {
                Type::Struct(s, _) => Some((r, s)),
                _ => None,
            },
            ExprKind::Field(base, name) => match self.field(self.type_of(base)?, name)? {
                (_, FieldTy::Embed(Type::Struct(s, _), ..)) => Some((place, s)),
                _ => None,
            },
            ExprKind::Path(p) if p.len() == 1 => match self.lookup(&p[0])? {
                (V::Int(_, Type::Val(s, _)), _) => Some((place, s)),
                _ => None,
            },
            _ => None,
        }
    }

    /// `e`, a `s` value, into the bytes at `at`.
    fn value_into(&mut self, e: &Expr, s: &'static str, at: u64) -> Result<(), Flow> {
        let size = self.structs.get(s).map_or(0, |l| l.size);
        match &e.kind {
            ExprKind::StructLit(_, fields) => {
                for (name, fe) in fields {
                    let Some((off, ft)) = self.field(Type::Struct(s, true), name) else { return unsupported("an unknown field") };
                    let to = at + off;
                    match ft {
                        FieldTy::Scalar(vt) => {
                            let v = self.expr(fe, Some(vt))?;
                            let width = if vt == Type::Bool { 1 } else { vt.bits() as usize / 8 };
                            let bytes: Vec<u8> = (0..width).map(|i| (v.int() >> (8 * i)) as u8).collect();
                            self.write(to, &bytes)?;
                        }
                        FieldTy::Embed(Type::Struct(inner, _), ..) => self.value_into(fe, inner, to)?,
                        FieldTy::Bytes(n) => {
                            let bytes = match self.expr(fe, Some(Type::Bytes))? {
                                V::Bytes(b, _) => b,
                                V::Mem(a, len) => self.read(a, len)?,
                                _ => return unsupported("bytes of a non-slice"),
                            };
                            if bytes.len() as u64 != n {
                                return Err(self.panic(fe.pos, "a field of bytes is given another length"));
                            }
                            self.write(to, &bytes)?;
                        }
                        _ => return unsupported("a struct literal giving an array"),
                    }
                }
                Ok(())
            }
            ExprKind::Call(p, _) if p.len() == 2 && p[1] == "zeroed" && self.structs.contains_key(&p[0]) => {
                self.write(at, &vec![0; size as usize])
            }
            _ => {
                let from = self.expr(e, Some(Type::Val(s, false)))?.word();
                let bytes = self.read(from, size)?;
                self.write(at, &bytes)
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn go(src: &str) -> Outcome {
        let program = crate::parser::parse(crate::lexer::lex(src).unwrap()).unwrap();
        run(&program, Config::default())
    }

    #[test]
    fn runs_and_logs() {
        let o = go("use sol::*; fn entrypoint() -> u64 { log(\"hi\"); log_u64(1, 255u8 as u64, 0, 0, 16); 0 }");
        assert_eq!(o.logs, vec!["hi", "0x1, 0xff, 0x0, 0x0, 0x10"]);
        assert_eq!(o.result, Ok(0));
    }

    #[test]
    fn checked_arithmetic_panics_with_the_position() {
        let o = go("fn entrypoint() -> u64 {\n    let a = 200u8;\n    let b = a + 100;\n    0\n}");
        assert_eq!(o.logs, vec!["panicked at 3:15: attempt to add with overflow"]);
        assert_eq!(o.result, Err(Stop::Panic));
    }

    #[test]
    fn wrapping_casts_shifts_and_loops() {
        let o = go(
            "fn entrypoint() -> u64 { let mut n = 0u64; let mut i = 0u64; \
             while i < 10 { n += i; i += 1; } \
             let w = 250u8.wrapping_add(10); let s = 0xffu8 << 4; let c = 0x1234u64 as u8; \
             if n == 45 && w == 4 && s == 0xf0 && c == 0x34 { 0 } else { 1 } }",
        );
        assert_eq!(o.result, Ok(0));
    }

    #[test]
    fn heap_memory() {
        let o = go("use sol::*; fn entrypoint() -> u64 { store_u32(0x3_0000_0000, 0xdeadbeef); load_u16(0x3_0000_0002) as u64 }");
        assert_eq!(o.result, Ok(0xdead));
        let o = go("use sol::*; fn entrypoint() -> u64 { load_u8(16) as u64 }");
        assert!(matches!(o.result, Err(Stop::Fault(_))));
    }
}
