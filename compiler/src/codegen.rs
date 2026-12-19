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
use crate::sbpf::{self, Insn, Reg, R0, R1, R10, R2, R3, R4};

/// A compiled program, before it is put in an ELF file.
pub struct Output {
    pub text: Vec<Insn>,
    pub rodata: Vec<u8>,
    /// Each function's name and the index of its first instruction.
    pub functions: Vec<(String, usize)>,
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
    /// A syscall taking `args` u64 arguments; `returns` says whether its
    /// result (a status code, 0 for success) is the call's value.
    Syscall { name: &'static str, args: usize, returns: bool },
}

/// Every builtin's name, for `use sol::*`.
const BUILTIN_NAMES: [&str; 18] = [
    "log", "log_u64", "abort", "load_u8", "load_u16", "load_u32", "load_u64", "store_u8",
    "store_u16", "store_u32", "store_u64", "slot", "invoke_signed", "create_program_address",
    "try_find_program_address", "memcpy", "log_pubkey", "memcmp",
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
        "store_u8" => Builtin::Store(8),
        "store_u16" => Builtin::Store(16),
        "store_u32" => Builtin::Store(32),
        "store_u64" => Builtin::Store(64),
        "slot" => Builtin::Slot,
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
        _ => return None,
    })
}

fn width_type(bits: u32) -> Type {
    match bits {
        8 => Type::U8,
        16 => Type::U16,
        32 => Type::U32,
        _ => Type::U64,
    }
}

/// The module that holds rattle-svm's builtins, as `sol::log`.
const BUILTIN_MODULE: &str = "sol";

#[derive(Clone, Copy)]
enum Fixup {
    Jump(usize),
    Call(usize),
}

#[derive(Clone)]
struct Local {
    slot: usize,
    ty: Type,
    mutable: bool,
}

struct Signature {
    params: Vec<Type>,
    ret: Type,
}

pub fn compile(program: &Program) -> Result<Output, Error> {
    let mut g = Gen {
        text: Vec::new(),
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
        next_slot: 0,
        max_slot: 0,
        loops: Vec::new(),
        ret: Type::Unit,
    };

    // Names first, so that functions can call each other in any order.
    let mut entry_name = None;
    for item in &program.items {
        match item {
            Item::Fn(f) => {
                if g.fns.contains_key(&f.name) {
                    return Err(Error::at(f.pos, format!("function `{}` is defined twice", f.name)));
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
            Item::Const(c) => {
                let v = const_eval(&c.value, &g.consts)?;
                if v > c.ty.max() as u128 || !c.ty.is_int() {
                    return Err(Error::at(c.pos, format!("constant `{}` doesn't fit `{}`", c.name, c.ty.name())));
                }
                g.consts.insert(c.name.clone(), (v as u64, c.ty));
            }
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
        .ok_or_else(|| Error::at(Pos::default(), "no entry point: mark a function `#[entrypoint]`"))?;

    let mut functions = Vec::new();
    for item in &program.items {
        if let Item::Fn(f) = item {
            if f.name == entry_name {
                check_entry(f)?;
            }
            let start = g.text.len();
            let label = g.fn_labels[g.fn_index[&f.name]];
            g.place(label);
            g.function(f)?;
            functions.push((f.name.clone(), start));
        }
    }
    let entry = functions.iter().find(|(n, _)| *n == entry_name).map(|(_, i)| *i).unwrap_or(0);
    g.resolve()?;
    Ok(Output { text: g.text, rodata: g.rodata, functions, entry })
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
    text: Vec<Insn>,
    fixups: Vec<(usize, Fixup)>,
    /// Instruction index of each label, once placed.
    labels: Vec<Option<usize>>,
    rodata: Vec<u8>,
    strings: HashMap<Vec<u8>, u64>,
    fns: HashMap<String, Signature>,
    fn_index: HashMap<String, usize>,
    fn_labels: Vec<usize>,
    consts: HashMap<String, (u64, Type)>,
    /// Builtins brought into scope with `use sol::..`.
    imports: HashMap<String, String>,
    scopes: Vec<HashMap<String, Local>>,
    next_slot: usize,
    max_slot: usize,
    /// For each enclosing loop: the labels of its end and of its next iteration.
    loops: Vec<(usize, usize)>,
    ret: Type,
}

impl Gen {
    // ---------------------------------------------------------------- emitting

    fn emit(&mut self, opc: u8, dst: Reg, src: Reg, off: i16, imm: i32) {
        self.text.push(Insn::new(opc, dst, src, off, imm));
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
        let msg = format!("panicked at {}:{}: {what}", pos.line, pos.col);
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
            return Err(Error::at(pos, "this function needs more than its 4 KiB stack frame"));
        }
        Ok(slot)
    }

    fn store(&mut self, slot: usize, reg: Reg) {
        self.emit(sbpf::STXDW, R10, reg, Self::slot_off(slot), 0);
    }

    fn load(&mut self, reg: Reg, slot: usize) {
        self.emit(sbpf::LDXDW, reg, R10, Self::slot_off(slot), 0);
    }

    /// Stores the value in r0 (and r1) into slots starting at `slot`.
    fn store_value(&mut self, slot: usize, ty: Type) {
        if ty.words() >= 1 {
            self.store(slot, R0);
        }
        if ty.words() == 2 {
            self.store(slot + 1, R1);
        }
    }

    fn load_value(&mut self, slot: usize, ty: Type) {
        if ty.words() >= 1 {
            self.load(R0, slot);
        }
        if ty.words() == 2 {
            self.load(R1, slot + 1);
        }
    }

    // --------------------------------------------------------------- functions

    fn function(&mut self, f: &FnDef) -> Result<(), Error> {
        self.scopes = vec![HashMap::new()];
        self.next_slot = 0;
        self.max_slot = 0;
        self.loops.clear();
        self.ret = f.ret;
        let words: usize = f.params.iter().map(|p| p.ty.words()).sum();
        if words > 5 {
            return Err(Error::at(f.pos, "a function can take at most five words of arguments"));
        }
        if f.ret.words() > 1 {
            return Err(Error::at(f.pos, format!("returning `{}` is not supported yet", f.ret.name())));
        }
        // Spill the arguments from r1..r5 into their slots.
        let mut reg = R1;
        for p in &f.params {
            let slot = self.alloc(p.ty.words(), p.pos)?;
            for w in 0..p.ty.words() {
                self.store(slot + w, reg);
                reg += 1;
            }
            self.scopes[0].insert(p.name.clone(), Local { slot, ty: p.ty, mutable: false });
        }
        let ty = self.block(&f.body, Some(f.ret))?;
        if ty != f.ret && ty != Type::Unit {
            return Err(Error::at(f.body.pos, format!("`{}` returns `{}` but its body gives `{}`", f.name, f.ret.name(), ty.name())));
        }
        if ty == Type::Unit && f.ret != Type::Unit && !ends_in_return(&f.body) {
            return Err(Error::at(f.body.pos, format!("`{}` must return a `{}`", f.name, f.ret.name())));
        }
        self.emit(sbpf::EXIT, 0, 0, 0, 0);
        Ok(())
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
        self.scopes.pop();
        self.next_slot = saved;
        Ok(ty)
    }

    fn stmt(&mut self, s: &Stmt) -> Result<(), Error> {
        match s {
            Stmt::Let { name, mutable, ty, init, pos } => {
                let t = self.expr(init, *ty)?;
                if let Some(want) = ty {
                    if *want != t {
                        return Err(Error::at(*pos, format!("`{name}` is `{}` but is given a `{}`", want.name(), t.name())));
                    }
                }
                if t == Type::Unit {
                    return Err(Error::at(*pos, format!("`{name}` would hold no value")));
                }
                let slot = self.alloc(t.words(), *pos)?;
                self.store_value(slot, t);
                self.scopes.last_mut().unwrap().insert(name.clone(), Local { slot, ty: t, mutable: *mutable });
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
            ExprKind::Path(p) if p.len() == 1 => self
                .lookup(&p[0])
                .map(|l| l.ty)
                .or_else(|| self.consts.get(&p[0]).map(|c| c.1)),
            ExprKind::Path(_) => None,
            ExprKind::Unary(_, x) => self.type_of(x),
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
            ExprKind::Call(path, _) => {
                let name = path.last()?;
                match name.as_str() {
                    _ if self.fns.contains_key(name) => self.fns.get(name).map(|s| s.ret),
                    _ => match builtin(name) {
                        Some(Builtin::Load(bits)) => Some(width_type(bits)),
                        Some(Builtin::Slot) | Some(Builtin::Syscall { returns: true, .. }) => Some(Type::U64),
                        _ => Some(Type::Unit),
                    },
                }
            }
            ExprKind::MethodCall(recv, name, _) => match name.as_str() {
                "len" | "as_ptr" => Some(Type::U64),
                _ => self.type_of(recv),
            },
            ExprKind::Index(..) => Some(Type::U8),
            ExprKind::Cast(_, t) => Some(*t),
            ExprKind::If(_, then, _) => match &then.tail {
                Some(t) => self.type_of(t),
                None => Some(Type::Unit),
            },
            ExprKind::Block(b) => match &b.tail {
                Some(t) => self.type_of(t),
                None => Some(Type::Unit),
            },
            _ => Some(Type::Unit),
        }
    }

    /// Generates code that leaves the expression's value in r0 (and r1).
    fn expr(&mut self, e: &Expr, expected: Option<Type>) -> Result<Type, Error> {
        let pos = e.pos;
        match &e.kind {
            ExprKind::Int(v, suffix) => {
                let ty = suffix.or(expected.filter(|t| t.is_int())).unwrap_or(Type::U64);
                if *v > ty.max() as u128 {
                    return Err(Error::at(pos, format!("`{v}` doesn't fit `{}`", ty.name())));
                }
                self.load_imm(R0, *v as u64);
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
                        self.load_value(l.slot, l.ty);
                        return Ok(l.ty);
                    }
                    if let Some(&(v, ty)) = self.consts.get(&path[0]) {
                        self.load_imm(R0, v);
                        return Ok(ty);
                    }
                }
                Err(Error::at(pos, format!("unknown name `{}`", path.join("::"))))
            }
            ExprKind::Unary(op, x) => self.unary(*op, x, expected, pos),
            ExprKind::Binary(op, l, r) => self.binary(*op, l, r, expected, pos),
            ExprKind::Assign(place, op, value) => self.assign(place, *op, value, pos),
            ExprKind::Call(path, args) => self.call(path, args, pos),
            ExprKind::MethodCall(recv, name, args) => self.method(recv, name, args, expected, pos),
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
                let int_or_bool = |t: Type| t.is_int() || t == Type::Bool;
                if !to.is_int() || !int_or_bool(from) {
                    return Err(Error::at(pos, format!("can't cast `{}` to `{}`", from.name(), to.name())));
                }
                if to.bits() < from.bits() && from != Type::Bool {
                    self.truncate(R0, *to);
                }
                Ok(*to)
            }
            ExprKind::If(cond, then, els) => self.if_expr(cond, then, els.as_deref(), expected, pos),
            ExprKind::While(cond, body) => {
                let (top, end) = (self.new_label(), self.new_label());
                self.place(top);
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
                if ty != want {
                    return Err(Error::at(pos, format!("returns `{}` where `{}` is expected", ty.name(), want.name())));
                }
                self.emit(sbpf::EXIT, 0, 0, 0, 0);
                Ok(Type::Unit)
            }
        }
    }

    /// Evaluates a condition, which must be a `bool`, into r0.
    fn condition(&mut self, cond: &Expr) -> Result<(), Error> {
        let t = self.expr(cond, Some(Type::Bool))?;
        if t != Type::Bool {
            return Err(Error::at(cond.pos, format!("a condition must be a `bool`, not `{}`", t.name())));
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
        if els.is_some() && t1 != t2 && !ends_in_return(then) {
            return Err(Error::at(pos, format!("`if` gives `{}` but `else` gives `{}`", t1.name(), t2.name())));
        }
        Ok(if els.is_some() { t1 } else { Type::Unit })
    }

    fn unary(&mut self, op: UnOp, x: &Expr, expected: Option<Type>, pos: Pos) -> Result<Type, Error> {
        let ty = self.expr(x, expected)?;
        match (op, ty) {
            (UnOp::Not, Type::Bool) => self.emit(sbpf::XOR64_K, R0, 0, 0, 1),
            (UnOp::Not, t) if t.is_int() => {
                self.emit(sbpf::XOR64_K, R0, 0, 0, -1);
                self.truncate(R0, t);
            }
            (UnOp::Neg, _) => return Err(Error::at(pos, "unsigned integers can't be negated")),
            _ => return Err(Error::at(pos, format!("`!` doesn't apply to `{}`", ty.name()))),
        }
        Ok(ty)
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
        let slot = self.alloc(1, pos)?;
        self.store(slot, R0);
        let rhs_ty = if matches!(op, BinOp::Shl | BinOp::Shr) { None } else { Some(lt) };
        let rt = self.expr(r, rhs_ty.or(Some(Type::U32)))?;
        self.emit(sbpf::MOV64_X, R2, R0, 0, 0);
        self.load(R1, slot);
        self.next_slot = slot;

        if op.is_comparison() {
            if lt != rt || !(lt.is_int() || lt == Type::Bool) {
                return Err(Error::at(pos, format!("can't compare `{}` with `{}`", lt.name(), rt.name())));
            }
            let opc = match op {
                BinOp::Eq => sbpf::JEQ_X,
                BinOp::Ne => sbpf::JNE_X,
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
            return Err(Error::at(pos, format!("can't apply `{op:?}` to `{}` and `{}`", lt.name(), rt.name())));
        }
        self.arith(op, lt, pos);
        self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
        Ok(lt)
    }

    /// `r1 = r1 op r2` for a `ty`, with Rattle's checks. May use r3 and r4.
    fn arith(&mut self, op: BinOp, ty: Type, pos: Pos) {
        let narrow = ty.bits() < 64;
        match op {
            BinOp::Add => {
                self.emit(sbpf::ADD64_X, R1, R2, 0, 0);
                if narrow {
                    self.load_imm(R3, ty.max());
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
                    self.load_imm(R3, ty.max());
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
        self.truncate(R1, ty);
    }

    fn assign(&mut self, place: &Expr, op: Option<BinOp>, value: &Expr, pos: Pos) -> Result<Type, Error> {
        let ExprKind::Path(path) = &place.kind else {
            return Err(Error::at(pos, "can only assign to a variable"));
        };
        let local = match (path.len(), self.lookup(&path[0]).cloned()) {
            (1, Some(l)) => l,
            _ => return Err(Error::at(pos, format!("unknown variable `{}`", path.join("::")))),
        };
        if !local.mutable {
            return Err(Error::at(pos, format!("`{}` is not `mut`", path[0])));
        }
        match op {
            None => {
                let t = self.expr(value, Some(local.ty))?;
                if t != local.ty {
                    return Err(Error::at(pos, format!("`{}` is `{}` but is given a `{}`", path[0], local.ty.name(), t.name())));
                }
                self.store_value(local.slot, t);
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
        let mut slots = Vec::new();
        let mut tys = Vec::new();
        for (a, want) in args.iter().zip(types) {
            let t = self.expr(a, *want)?;
            if let Some(w) = want {
                if *w != t {
                    return Err(Error::at(a.pos, format!("expected `{}`, found `{}`", w.name(), t.name())));
                }
            }
            let slot = self.alloc(t.words().max(1), a.pos)?;
            self.store_value(slot, t);
            slots.push(slot);
            tys.push(t);
        }
        let words: usize = tys.iter().map(|t| t.words()).sum();
        if words > 5 {
            return Err(Error::at(pos, "a call can pass at most five words of arguments"));
        }
        let mut reg = R1;
        for (slot, t) in slots.iter().zip(&tys) {
            for w in 0..t.words() {
                self.load(reg, slot + w);
                reg += 1;
            }
        }
        if let Some(first) = slots.first() {
            self.next_slot = *first;
        }
        Ok(tys)
    }

    fn call(&mut self, path: &[String], args: &[Expr], pos: Pos) -> Result<Type, Error> {
        let name = path.last().unwrap();
        // A builtin: `sol::log(..)`, or `log(..)` after `use sol::log`.
        let is_builtin = (path.len() == 2 && path[0] == BUILTIN_MODULE)
            || (path.len() == 1 && self.imports.contains_key(name) && !self.fns.contains_key(name));
        if is_builtin {
            let b = builtin(name).ok_or_else(|| Error::at(pos, format!("`{BUILTIN_MODULE}` has no `{name}`")))?;
            return self.call_builtin(b, args, pos);
        }
        if path.len() != 1 {
            return Err(Error::at(pos, format!("unknown function `{}`", path.join("::"))));
        }
        let sig = self.fns.get(name).ok_or_else(|| Error::at(pos, format!("unknown function `{name}`")))?;
        let (params, ret) = (sig.params.clone(), sig.ret);
        if params.len() != args.len() {
            return Err(Error::at(pos, format!("`{name}` takes {} arguments but is given {}", params.len(), args.len())));
        }
        let wants: Vec<Option<Type>> = params.iter().map(|t| Some(*t)).collect();
        self.args(args, &wants, pos)?;
        self.call_fn(name);
        Ok(ret)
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
                self.emit(opc, R0, R0, 0, 0);
                return Ok(width_type(bits));
            }
            Builtin::Slot => {
                // The clock sysvar is 40 bytes; its first word is the slot.
                // Read it into five stack slots, whose lowest address is the
                // struct's start.
                if !args.is_empty() {
                    return Err(Error::at(pos, "`slot` takes no arguments"));
                }
                let base = self.alloc(5, pos)?;
                self.emit(sbpf::MOV64_X, R1, R10, 0, 0);
                self.emit(sbpf::ADD64_K, R1, 0, 0, Self::slot_off(base + 4) as i32);
                self.syscall("sol_get_clock_sysvar");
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
            "as_ptr" if args.is_empty() => {
                // The address of a string's or slice's first byte.
                let t = self.expr(recv, None)?;
                if !matches!(t, Type::Str | Type::Bytes) {
                    return Err(Error::at(pos, format!("`{}` has no `as_ptr`", t.name())));
                }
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
                        self.emit(sbpf::JLE_X, R1, R2, 1, 0);
                        self.emit(sbpf::MOV64_X, R1, R2, 0, 0);
                    }
                    _ => {
                        self.emit(sbpf::JGE_X, R1, R2, 1, 0);
                        self.emit(sbpf::MOV64_X, R1, R2, 0, 0);
                    }
                }
                self.emit(sbpf::MOV64_X, R0, R1, 0, 0);
                Ok(t)
            }
            _ => Err(Error::at(pos, format!("method `{name}` is not supported yet"))),
        }
    }
}

/// Whether a block always ends by returning, so it needs no value.
fn ends_in_return(b: &Block) -> bool {
    let last = b.tail.as_deref().or_else(|| match b.stmts.last() {
        Some(Stmt::Expr(e)) => Some(e),
        _ => None,
    });
    matches!(last.map(|e| &e.kind), Some(ExprKind::Return(_)))
}

/// Evaluates a constant's integer expression at compile time.
fn const_eval(e: &Expr, consts: &HashMap<String, (u64, Type)>) -> Result<u128, Error> {
    let err = |m: &str| Error::at(e.pos, m.to_string());
    Ok(match &e.kind {
        ExprKind::Int(v, _) => *v,
        ExprKind::Path(p) if p.len() == 1 => consts.get(&p[0]).map(|c| c.0 as u128).ok_or_else(|| err("unknown constant"))?,
        // A cast keeps the low bits, as at run time: `0x1ff as u8` is 255.
        ExprKind::Cast(x, to) if to.is_int() => const_eval(x, consts)? & to.max() as u128,
        ExprKind::Binary(op, l, r) => {
            let (a, b) = (const_eval(l, consts)?, const_eval(r, consts)?);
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
            v.filter(|v| *v <= u64::MAX as u128).ok_or_else(|| err("constant expression overflows or isn't supported"))?
        }
        _ => return Err(err("a constant must be an integer expression")),
    })
}
