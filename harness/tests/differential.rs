//! Differential testing: random programs, run both in rattlec's reference
//! interpreter and, compiled, in Solana's VM. Both must log the same lines
//! and end the same way (the same return code, or both aborting).
//!
//! The generator is deterministic: case `n` is always the same program. It
//! writes well-typed programs over every integer width and `bool`, with
//! checked arithmetic that may overflow or divide by zero, shifts that may
//! shift too far, comparisons, casts, `wrapping_*`, `min`, `max`, bounded
//! `while` and `loop`s with `break` and `continue`, calls between functions,
//! shadowing, byte strings and indexing, heap loads and stores, `u128`
//! arithmetic, `T::MAX`, calls with more than five words of arguments, and
//! structs (packed or not) over the heap, read and written by field, and
//! helpers inside a module, and an entry point that reads its input through
//! the input region's address, and pointers read back from memory and
//! read through.
//!
//! `RATTLE_DIFF_CASES` sets how many cases run (500 by default) and
//! `RATTLE_DIFF_SEED` the first case. A failing case is written to
//! `target/differential/case-N.rt`.

use std::fmt::Write as _;

use litesvm::LiteSVM;
use rattlec::interp::{self, Stop};
use solana_address::Address;
use solana_instruction::Instruction;
use solana_keypair::Keypair;
use solana_message::Message;
use solana_signer::Signer;
use solana_transaction::Transaction;

// ------------------------------------------------------------------ random

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        // splitmix64, so that nearby seeds give unrelated streams.
        let mut z = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        Rng((z ^ (z >> 31)) | 1)
    }

    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn wide(&mut self) -> u128 {
        (self.next() as u128) << 64 | self.next() as u128
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// True `percent` times in a hundred.
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

// --------------------------------------------------------------- generator

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ty {
    U8,
    U16,
    U32,
    U64,
    U128,
    I8,
    I16,
    I32,
    I64,
    I128,
    Bool,
    Str,
    Bytes,
    /// `&mut S0`, `&mut S1` or `&mut S2`: a reference to a generated struct.
    Ref(usize),
}

/// A generated struct's field: an integer or `bool`, an array or a
/// `List` of them, or an earlier struct held in place: one, an array of
/// them, or a `List` of them.
#[derive(Clone, Copy)]
enum Fld {
    Scalar(Ty),
    Array(Ty, u64),
    List(Ty, u64),
    Embed(usize),
    Structs(usize, u64),
    Lists(usize, u64),
}

const INTS: [Ty; 5] = [Ty::U8, Ty::U16, Ty::U32, Ty::U64, Ty::U128];
const SIGNED: [Ty; 5] = [Ty::I8, Ty::I16, Ty::I32, Ty::I64, Ty::I128];

impl Ty {
    fn name(self) -> &'static str {
        match self {
            Ty::U8 => "u8",
            Ty::U16 => "u16",
            Ty::U32 => "u32",
            Ty::U64 => "u64",
            Ty::U128 => "u128",
            Ty::I8 => "i8",
            Ty::I16 => "i16",
            Ty::I32 => "i32",
            Ty::I64 => "i64",
            Ty::I128 => "i128",
            Ty::Bool => "bool",
            Ty::Str => "&str",
            Ty::Bytes => "&[u8]",
            Ty::Ref(i) => ["&mut S0", "&mut S1", "&mut S2"][i],
        }
    }

    fn bits(self) -> u32 {
        match self {
            Ty::U8 | Ty::I8 => 8,
            Ty::U16 | Ty::I16 => 16,
            Ty::U32 | Ty::I32 => 32,
            Ty::U128 | Ty::I128 => 128,
            _ => 64,
        }
    }

    fn signed(self) -> bool {
        SIGNED.contains(&self)
    }

    /// The largest value.
    fn max(self) -> u128 {
        match self.bits() {
            b if self.signed() => (1 << (b - 1)) - 1,
            128 => u128::MAX,
            b => (1 << b) - 1,
        }
    }

    /// The smallest value, in the form a signed value has here: its
    /// `i128` bits.
    fn min(self) -> u128 {
        if self.signed() { (-1i128 << (self.bits() - 1)) as u128 } else { 0 }
    }

    /// `v` cut to the type: its low bits, sign-extended for a signed type.
    fn wrap(self, v: u128) -> u128 {
        let shift = 128 - self.bits();
        if self.signed() { (((v << shift) as i128) >> shift) as u128 } else { (v << shift) >> shift }
    }

    /// A value as the program writes it: `-5` for a negative one.
    fn show(self, v: u128) -> String {
        if self.signed() { (v as i128).to_string() } else { v.to_string() }
    }

    fn words(self) -> usize {
        match self {
            Ty::Str | Ty::Bytes | Ty::U128 | Ty::I128 => 2,
            _ => 1,
        }
    }
}

#[derive(Clone)]
struct Var {
    name: String,
    ty: Ty,
    /// Assignable by generated statements; loop counters are `mut` but kept
    /// out of reach so that loops stay bounded.
    assignable: bool,
    /// For strings and byte strings, their length.
    len: u64,
}

struct Func {
    name: String,
    params: Vec<Ty>,
    ret: Ty,
    /// Whether it can log a reference's address or store a reference: a
    /// struct value's, whose address the VM and the interpreter don't
    /// share, mustn't reach it.
    escapes: bool,
}

/// A function returning a tuple: its name, parameters and elements.
#[derive(Clone)]
struct TupleFn {
    name: String,
    params: Vec<Ty>,
    elems: Vec<Ty>,
    /// Whether it takes a tuple of its own type first.
    takes: bool,
}

const HEAP: u64 = 0x3_0000_0000;

struct Gen {
    rng: Rng,
    scopes: Vec<Vec<Var>>,
    funcs: Vec<Func>,
    tuple_fns: Vec<TupleFn>,
    names: usize,
    /// Nesting of loops around the current statement.
    loops: usize,
    /// Statements left to write in the current function.
    fuel: usize,
    ret: Ty,
    out: String,
    indent: usize,
    /// How to call builtins: `sol::log_u64` or `log_u64`.
    qualified: bool,
    /// Writing the entry point, whose early returns give small codes.
    entry: bool,
    /// Constants, visible in every function, with their values.
    consts: Vec<(Var, u128)>,
    /// How deep expressions nest.
    max_depth: u32,
    /// How often, in percent, a literal takes an extreme value. Low values
    /// let most of a program run; high ones reach the overflow checks.
    danger: u64,
    /// Whether this program uses signed integers.
    signed: bool,
    /// The structs, each a list of fields named f0, f1, ...
    structs: Vec<Vec<Fld>>,
    /// Whether the helpers are in `mod helpers`, so `pub`.
    in_module: bool,
    /// What calls to helpers start with: "" or "helpers::".
    call_prefix: &'static str,
    /// The enums `K0`, `K1`, ..: their variants' names.
    enums: Vec<Vec<String>>,
    /// Per struct: whether it fits a struct value, and whether a literal
    /// can give every field.
    values: Vec<bool>,
    literal: Vec<bool>,
    /// The struct values in scope: name, struct, `mut`.
    vlocals: Vec<(String, usize, bool)>,
    /// Whether the function being made lets a reference escape (`Func`).
    escapes: bool,
    /// The `mut` tuple variables in scope, their elements' types, and the
    /// depth of the scope they're in.
    tuple_vars: Vec<(String, Vec<Ty>, usize)>,
}

impl Gen {
    fn pop_scope(&mut self) {
        self.scopes.pop();
        let depth = self.scopes.len();
        self.tuple_vars.retain(|v| v.2 <= depth);
    }

    fn fresh(&mut self, prefix: &str) -> String {
        self.names += 1;
        format!("{prefix}{}", self.names)
    }

    fn line(&mut self, text: &str) {
        for _ in 0..self.indent {
            self.out.push_str("    ");
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    fn builtin(&self, name: &str) -> String {
        if self.qualified { format!("sol::{name}") } else { name.to_string() }
    }

    /// Visible variables: the innermost of each name, then the constants.
    fn visible(&self) -> Vec<Var> {
        let mut seen: Vec<Var> = Vec::new();
        for (c, _) in &self.consts {
            seen.push(c.clone());
        }
        for scope in self.scopes.iter().rev() {
            for v in scope.iter().rev() {
                if !seen.iter().any(|s| s.name == v.name) {
                    seen.push(v.clone());
                }
            }
        }
        // Local arrays aren't values: `arrays` lists them.
        seen.retain(|v| !v.name.starts_with("arr"));
        seen
    }

    /// The local arrays in scope (`len` their length), of `ty` if given.
    fn arrays(&self, ty: Option<Ty>) -> Vec<Var> {
        self.scopes.iter().flatten().filter(|v| v.name.starts_with("arr") && ty.is_none_or(|t| v.ty == t)).cloned().collect()
    }

    /// An element of a local array of `ty`, if there is one.
    fn element(&mut self, ty: Ty) -> Option<String> {
        let arrays = self.arrays(Some(ty));
        if arrays.is_empty() {
            return None;
        }
        let a = self.rng.pick(&arrays).clone();
        let idx = self.index(a.len);
        Some(format!("{}[{idx}]", a.name))
    }

    /// A call of a tuple function, its arguments made up.
    fn tuple_call(&mut self, f: &TupleFn) -> String {
        let mut args: Vec<String> = Vec::new();
        if f.takes {
            let t = self.tuple_of(&f.elems.clone(), 1);
            args.push(t);
        }
        args.extend(f.params.clone().iter().map(|&p| self.expr(p, 1, true)));
        format!("{}({})", f.name, args.join(", "))
    }

    /// A tuple of `elems`: a literal, a tuple variable of that type, or
    /// another tuple function's result.
    fn tuple_of(&mut self, elems: &[Ty], depth: u32) -> String {
        let locals: Vec<String> = self.tuple_vars.iter().filter(|v| v.1 == elems).map(|v| v.0.clone()).collect();
        let fs: Vec<TupleFn> = self.tuple_fns.iter().filter(|f| f.elems == elems).cloned().collect();
        match self.rng.below(4) {
            0 if !locals.is_empty() => self.rng.pick(&locals).clone(),
            1 if !fs.is_empty() && depth < 3 => {
                let f = self.rng.pick(&fs).clone();
                let mut args: Vec<String> = Vec::new();
                if f.takes {
                    args.push(self.tuple_of(elems, depth + 1));
                }
                args.extend(f.params.clone().iter().map(|&p| self.expr(p, 1, true)));
                format!("{}({})", f.name, args.join(", "))
            }
            _ => {
                let xs: Vec<String> = elems.iter().map(|&e| self.expr(e, 1, true)).collect();
                format!("({})", xs.join(", "))
            }
        }
    }

    /// `let (a, mut b, _) = tI(..);`, or the tuple in one local read by
    /// element.
    fn let_tuple(&mut self) {
        let f = self.rng.pick(&self.tuple_fns).clone();
        let call = self.tuple_call(&f);
        if self.rng.chance(25) {
            let t = self.fresh("tup");
            let m = self.rng.chance(60);
            self.line(&format!("let {}{t} = {call};", if m { "mut " } else { "" }));
            if m {
                // Its elements, or the whole of it, assigned.
                for _ in 0..1 + self.rng.below(3) {
                    if self.rng.chance(30) {
                        let whole = self.tuple_of(&f.elems.clone(), 1);
                        self.line(&format!("{t} = {whole};"));
                    } else {
                        let k = self.rng.below(f.elems.len() as u64) as usize;
                        let a = self.assign(&format!("{t}.{k}"), f.elems[k]);
                        self.line(&a);
                    }
                }
                self.tuple_vars.push((t.clone(), f.elems.clone(), self.scopes.len()));
            }
            let k = self.rng.below(f.elems.len() as u64) as usize;
            let v = self.fresh("v");
            self.line(&format!("let {v}: {} = {t}.{k};", f.elems[k].name()));
            self.declare(Var { name: v, ty: f.elems[k], assignable: false, len: 0 });
            return;
        }
        let mut names = Vec::new();
        let mut vars = Vec::new();
        for &e in &f.elems {
            if self.rng.chance(20) {
                names.push("_".to_string());
                continue;
            }
            let n = self.fresh("v");
            let m = self.rng.chance(40);
            names.push(if m { format!("mut {n}") } else { n.clone() });
            vars.push(Var { name: n, ty: e, assignable: m, len: 0 });
        }
        self.line(&format!("let ({}) = {call};", names.join(", ")));
        for v in vars {
            self.declare(v);
        }
    }

    /// `tI(..).k`: an element of a tuple function's result, of `ty`.
    fn tuple_element(&mut self, ty: Ty) -> Option<String> {
        let fs: Vec<TupleFn> = self.tuple_fns.iter().filter(|f| f.elems.contains(&ty)).cloned().collect();
        if fs.is_empty() {
            return None;
        }
        let f = self.rng.pick(&fs).clone();
        let ks: Vec<usize> = (0..f.elems.len()).filter(|&k| f.elems[k] == ty).collect();
        let k = *self.rng.pick(&ks);
        let call = self.tuple_call(&f);
        Some(format!("{call}.{k}"))
    }

    /// `let arrN = [..];`: a local array of a few integers or `bool`s.
    fn let_array(&mut self) {
        let depth = self.max_depth.min(3);
        let ty = self.some_int(&[Ty::U8, Ty::U16, Ty::U32, Ty::U64, Ty::U64, Ty::U128, Ty::Bool]);
        let most = if self.rng.chance(20) { 20 } else { 5 };
        let n = 1 + self.rng.below(most);
        let name = self.fresh("arr");
        let m = if self.rng.chance(70) { "mut " } else { "" };
        // With the type written, the elements may leave theirs to it.
        let annotated = self.rng.chance(30);
        let init = if self.rng.chance(40) {
            let x = self.expr(ty, depth, annotated);
            format!("[{x}; {n}]")
        } else {
            let xs: Vec<String> = (0..n).map(|i| self.expr(ty, depth, annotated || i > 0)).collect();
            format!("[{}]", xs.join(", "))
        };
        if annotated {
            self.line(&format!("let {m}{name}: [{}; {n}] = {init};", ty.name()));
        } else {
            self.line(&format!("let {m}{name} = {init};"));
        }
        self.declare(Var { name, ty, assignable: !m.is_empty(), len: n });
    }

    /// A write to an element of a local array, or a loop over one.
    fn array_write(&mut self) {
        let arrays: Vec<Var> = self.arrays(None).into_iter().filter(|a| a.assignable).collect();
        if arrays.is_empty() {
            return self.let_array();
        }
        let a = self.rng.pick(&arrays).clone();
        let depth = self.max_depth.min(3);
        let op = if a.ty != Ty::Bool && self.rng.chance(60) { *self.rng.pick(&["+=", "-=", "*=", "|=", "^="]) } else { "=" };
        if self.rng.chance(15) && self.loops < 2 {
            // Over the elements themselves, the array changing as it goes.
            let x = self.fresh("x");
            self.line(&format!("for {x} in {} {{", a.name));
            self.indent += 1;
            self.scopes.push(vec![Var { name: x.clone(), ty: a.ty, assignable: false, len: 0 }]);
            self.loops += 1;
            let idx = self.index(a.len);
            let value = self.expr(a.ty, depth - 1, true);
            self.line(&format!("{}[{idx}] {op} {value};", a.name));
            if self.rng.chance(30) {
                self.log();
            }
            self.loops -= 1;
            self.pop_scope();
            self.indent -= 1;
            self.line("}");
        } else if self.rng.chance(30) && self.loops < 2 {
            // Over every element, by its index.
            let i = self.fresh("i");
            self.line(&format!("for {i} in 0..{}.len() {{", a.name));
            self.indent += 1;
            self.scopes.push(vec![Var { name: i.clone(), ty: Ty::U64, assignable: false, len: 0 }]);
            self.loops += 1;
            let value = self.expr(a.ty, depth - 1, true);
            self.line(&format!("{}[{i}] {op} {value};", a.name));
            if self.rng.chance(30) {
                self.log();
            }
            self.loops -= 1;
            self.pop_scope();
            self.indent -= 1;
            self.line("}");
        } else {
            let idx = self.index(a.len);
            let value = if op == "=" { self.expr(a.ty, depth, true) } else { self.ticked(a.ty, depth) };
            self.line(&format!("{}[{idx}] {op} {value};", a.name));
        }
    }

    fn vars_of(&self, ty: Ty) -> Vec<Var> {
        self.visible().into_iter().filter(|v| v.ty == ty).collect()
    }

    fn declare(&mut self, var: Var) {
        self.scopes.last_mut().unwrap().push(var);
    }

    // ----------------------------------------------------------- literals

    /// One of `base`, or in a program with signed integers sometimes one
    /// of those.
    fn some_int(&mut self, base: &[Ty]) -> Ty {
        if self.signed && self.rng.chance(40) { *self.rng.pick(&SIGNED) } else { *self.rng.pick(base) }
    }

    fn int_value(&mut self, ty: Ty) -> u128 {
        if ty.signed() {
            return self.signed_value(ty);
        }
        let max = ty.max();
        if !self.rng.chance(self.danger) {
            let range = if self.rng.chance(80) { 8 } else { 256 };
            // A u128 is often big but safe: amounts times prices.
            if ty == Ty::U128 && self.rng.chance(30) {
                return self.rng.next() as u128 >> self.rng.below(64);
            }
            return self.rng.below(range) as u128 & max;
        }
        match self.rng.below(11) {
            0 => 0,
            1 => 1,
            2 => max,
            3 => max - self.rng.below(3) as u128,
            4 => max / 2 + self.rng.below(2) as u128,
            5 => self.rng.wide() & max,
            6 => (1u128 << self.rng.below(ty.bits() as u64)) & max,
            7 => (self.rng.wide() >> self.rng.below(128)) & max,
            _ => self.rng.below(17) as u128,
        }
    }

    /// A value of a signed type: mostly small, of either sign.
    fn signed_value(&mut self, ty: Ty) -> u128 {
        let v: i128 = if !self.rng.chance(self.danger) {
            let range = if self.rng.chance(80) { 8 } else { 256 };
            let v = self.rng.below(range) as i128;
            if self.rng.chance(40) { -v } else { v }
        } else {
            let (min, max) = (ty.min() as i128, ty.max() as i128);
            match self.rng.below(12) {
                0 => 0,
                1 => -1,
                2 => max,
                3 => min,
                4 => min + self.rng.below(3) as i128,
                5 => max - self.rng.below(3) as i128,
                6 => ty.wrap(self.rng.wide()) as i128,
                7 => -(1i128 << self.rng.below(ty.bits() as u64 - 1)),
                8 => ty.wrap(self.rng.wide() >> self.rng.below(128)) as i128,
                _ => self.rng.below(17) as i128 - 8,
            }
        };
        ty.wrap(v as u128)
    }

    /// An integer literal of `ty`. Without a suffix when `ctx` says the
    /// context gives it its type.
    fn int_lit(&mut self, ty: Ty, ctx: bool, value: u128) -> String {
        if ty.signed() {
            let v = value as i128;
            if value == ty.min() && self.rng.chance(30) {
                return format!("{}::MIN", ty.name());
            }
            if value == ty.max() && self.rng.chance(30) {
                return format!("{}::MAX", ty.name());
            }
            let m = v.unsigned_abs();
            let digits = if self.rng.chance(25) { format!("{m:#x}") } else { m.to_string() };
            let lit = if ctx && self.rng.chance(50) { digits } else { format!("{digits}{}", ty.name()) };
            return if v < 0 { format!("(-{lit})") } else { lit };
        }
        if value == ty.max() && self.rng.chance(30) {
            return format!("{}::MAX", ty.name());
        }
        let digits = if self.rng.chance(25) { format!("{value:#x}") } else { value.to_string() };
        if ctx && self.rng.chance(50) {
            digits
        } else if digits.starts_with("0x") && self.rng.chance(50) {
            format!("{digits}_{}", ty.name())
        } else {
            format!("{digits}{}", ty.name())
        }
    }

    // -------------------------------------------------------- expressions

    /// An expression of type `ty`. With `ctx`, the compiler is told the
    /// type it expects; without, the expression must carry its own.
    fn expr(&mut self, ty: Ty, depth: u32, ctx: bool) -> String {
        if depth > 0 && !matches!(ty, Ty::Str | Ty::Bytes) && self.rng.chance(3) {
            return self.generic_call(ty, depth - 1);
        }
        match ty {
            Ty::Bool => self.bool_expr(depth),
            Ty::Str | Ty::Bytes => {
                let vars = self.vars_of(ty);
                if !vars.is_empty() && self.rng.chance(60) {
                    return self.rng.pick(&vars).name.clone();
                }
                let text = *self.rng.pick(&["", "z", "rattle", "0123456789abcdef"]);
                if ty == Ty::Str { format!("\"{text}\"") } else { format!("b\"{text}\"") }
            }
            Ty::Ref(i) => self.struct_ref(i),
            _ => self.int_expr(ty, depth, ctx),
        }
    }

    /// A call of one of the generic functions (`GENERICS`) giving a `ty`:
    /// its generic arguments written (`::<..>`), or told from its
    /// arguments, each given its type by a `let` so that a number with no
    /// suffix (which would be a `u64`) doesn't decide it. A cast wouldn't
    /// do: a cast's operand gets no type from it, so `(-1) as i32` is a
    /// negated `u64`.
    fn generic_call(&mut self, ty: Ty, depth: u32) -> String {
        let typed = |e: &str, t: &str| format!("{{ let g: {t} = {e}; g }}");
        let written = self.rng.chance(50);
        if let Ty::Ref(i) = ty {
            let c = self.bool_expr(depth);
            let (a, b) = (self.struct_ref(i), self.struct_ref(i));
            return if written { format!("gpick::<S{i}>({c}, {a}, {b})") } else { format!("gpick({c}, {a}, {b})") };
        }
        let t = ty.name();
        let mut kinds = vec![0];
        if ty != Ty::Bool {
            kinds.extend([1, 2]);
        }
        if ty == Ty::U64 {
            kinds.extend([3, 4]);
        }
        match *self.rng.pick(&kinds) {
            0 => {
                let c = self.bool_expr(depth);
                let (a, b) = (self.expr(ty, depth, true), self.expr(ty, depth, true));
                if written || ty == Ty::Bool {
                    format!("gsel::<{t}>({c}, {a}, {b})")
                } else {
                    format!("gsel({c}, {}, {})", typed(&a, t), typed(&b, t))
                }
            }
            1 => {
                let (a, b) = (self.expr(ty, depth, true), self.expr(ty, depth, true));
                if written { format!("gmax::<{t}>({a}, {b})") } else { format!("gmax({}, {})", typed(&a, t), typed(&b, t)) }
            }
            2 => {
                let other = *self.rng.pick(&[Ty::U8, Ty::U16, Ty::U32, Ty::U64, Ty::I32, Ty::U128]);
                let u = other.name();
                let (a, b) = (self.expr(ty, depth, true), self.expr(other, depth, true));
                if written { format!("gswap::<{t}, {u}>({a}, {b}).1") } else { format!("gswap({}, {}).1", typed(&a, t), typed(&b, u)) }
            }
            3 => {
                let mut names: Vec<String> = ["u8", "u16", "u32", "u64", "u128", "i8", "i64", "bool"].iter().map(|s| s.to_string()).collect();
                names.extend((0..self.structs.len()).map(|i| format!("S{i}")));
                let x = self.rng.pick(&names).clone();
                format!("gsize::<{x}>()")
            }
            _ => {
                let n = self.rng.below(6);
                let a = self.expr(Ty::U64, depth, true);
                format!("gcount::<{n}>({a})")
            }
        }
    }

    /// A reference to struct `i`: a variable, or `Si::at(address)` in the heap.
    fn struct_ref(&mut self, i: usize) -> String {
        let vars = self.vars_of(Ty::Ref(i));
        if !vars.is_empty() && self.rng.chance(60) {
            return self.rng.pick(&vars).name.clone();
        }
        let off = self.rng.below(9) * 8 + if self.rng.chance(10) { self.rng.below(8) } else { 0 };
        let direct = format!("S{i}::at({HEAP:#x} + {off})");
        // Through another struct's reference field: stored, then read back
        // in one block, so the field never holds an address nobody wrote.
        let holders: Vec<(usize, usize)> = (0..self.structs.len())
            .flat_map(|j| self.structs[j].iter().enumerate().filter_map(move |(k, f)| matches!(f, Fld::Scalar(Ty::Ref(r)) if *r == i).then_some((j, k))))
            .collect();
        if !holders.is_empty() && self.rng.chance(20) {
            let (j, k) = *self.rng.pick(&holders);
            let hoff = 96 + self.rng.below(8) * 8;
            let holder = format!("S{j}::at({HEAP:#x} + {hoff})");
            return format!("{{ {holder}.f{k} = {direct}; {holder}.f{k} }}");
        }
        direct
    }

    /// A read of a struct field of type `ty`, if some struct has one.
    fn field_read(&mut self, ty: Ty) -> Option<String> {
        if self.structs.is_empty() {
            return None;
        }
        let i = self.rng.below(self.structs.len() as u64) as usize;
        if ty == Ty::U64 && self.rng.chance(10) {
            return Some(format!("S{i}::SIZE"));
        }
        let read = self.read_in(i, ty, 0)?;
        let base = self.struct_ref(i);
        Some(read.replace("@B", &base))
    }

    /// Whether field `f` can give a `ty`, at most `2 - depth` structs down.
    fn yields(&self, f: Fld, ty: Ty, depth: u32) -> bool {
        let inner = |j: usize| depth < 2 && self.structs[j].iter().any(|g| self.yields(*g, ty, depth + 1));
        match f {
            Fld::Scalar(t) => t == ty,
            Fld::Array(t, _) => t == ty || ty == Ty::U64,
            Fld::List(t, _) => t == ty || ty == Ty::U64 || ty == Ty::Bool,
            Fld::Embed(j) => inner(j),
            Fld::Structs(j, _) | Fld::Lists(j, _) => ty == Ty::U64 || inner(j),
        }
    }

    /// A read of a `ty` within struct `i`, as Rattle with `@B` where the
    /// reference to the struct goes.
    fn read_in(&mut self, i: usize, ty: Ty, depth: u32) -> Option<String> {
        let fields = self.structs[i].clone();
        let ks: Vec<usize> = (0..fields.len()).filter(|&k| self.yields(fields[k], ty, depth)).collect();
        if ks.is_empty() {
            return None;
        }
        let k = *self.rng.pick(&ks);
        let danger = self.danger;
        Some(match fields[k] {
            Fld::Scalar(_) => format!("@B.f{k}"),
            Fld::Array(t, n) if t == ty && (ty != Ty::U64 || self.rng.chance(70)) => format!("@B.f{k}[{}]", self.index(n)),
            Fld::Array(..) => format!("@B.f{k}.len()"),
            Fld::List(t, n) => {
                let opts = [t == ty, t == ty, ty == Ty::U64, ty == Ty::Bool, t == ty && ty != Ty::Bool];
                let picks: Vec<usize> = (0..opts.len()).filter(|&o| opts[o]).collect();
                match *self.rng.pick(&picks) {
                    0 | 1 if self.rng.chance(danger) => format!("@B.f{k}[{}]", self.index(n)),
                    0 => {
                        let alt = self.expr(ty, 0, true);
                        format!("@B.f{k}.get({}).unwrap_or({alt})", self.index(n))
                    }
                    1 => {
                        let (e, alt) = (format!("el{}", self.rng.below(1_000_000)), self.expr(ty, 0, true));
                        format!("(if let Some({e}) = @B.f{k}.get({}) {{ {e} }} else {{ {alt} }})", self.index(n))
                    }
                    2 => format!("@B.f{k}.{}()", self.rng.pick(&["len", "capacity", "len"])),
                    3 => match self.rng.below(3) {
                        0 => format!("@B.f{k}.is_empty()"),
                        1 => format!("@B.f{k}.is_full()"),
                        _ => {
                            let v = self.expr(t, 0, true);
                            format!("@B.f{k}.contains({v})")
                        }
                    },
                    _ => {
                        let alt = self.expr(ty, 0, true);
                        format!("@B.f{k}.pop().unwrap_or({alt})")
                    }
                }
            }
            Fld::Embed(j) => self.read_in(j, ty, depth + 1)?.replace("@B", &format!("@B.f{k}")),
            Fld::Structs(_, _) | Fld::Lists(_, _) if ty == Ty::U64 && (self.rng.chance(30) || !self.yields(fields[k], ty, 2)) => {
                let inner = match fields[k] {
                    Fld::Structs(j, _) | Fld::Lists(j, _) => j,
                    _ => unreachable!(),
                };
                if depth < 2 && self.structs[inner].iter().any(|g| self.yields(*g, ty, depth + 1)) && self.rng.chance(50) {
                    let sub = self.read_in(inner, ty, depth + 1)?;
                    let n = match fields[k] {
                        Fld::Structs(_, n) | Fld::Lists(_, n) => n,
                        _ => unreachable!(),
                    };
                    return Some(sub.replace("@B", &format!("@B.f{k}[{}]", self.index(n))));
                }
                format!("@B.f{k}.len()")
            }
            Fld::Structs(j, n) => {
                let sub = self.read_in(j, ty, depth + 1)?;
                sub.replace("@B", &format!("@B.f{k}[{}]", self.index(n)))
            }
            Fld::Lists(j, n) => {
                let sub = self.read_in(j, ty, depth + 1)?;
                if self.rng.chance(danger) {
                    sub.replace("@B", &format!("@B.f{k}[{}]", self.index(n)))
                } else {
                    let (e, alt) = (format!("el{}", self.rng.below(1_000_000)), self.expr(ty, 0, true));
                    format!("(if let Some({e}) = @B.f{k}.get({}) {{ {} }} else {{ {alt} }})", self.index(n), sub.replace("@B", &e))
                }
            }
        })
    }

    /// An index into an array of `n`: mostly in range, sometimes just past
    /// it, sometimes computed.
    /// A value of `ty`, sometimes through `tick`, which logs: the value
    /// of a compound assignment runs before its place.
    fn ticked(&mut self, ty: Ty, depth: u32) -> String {
        if !self.in_module && ty != Ty::Bool && ty.words() == 1 && self.rng.chance(50) {
            let k = self.rng.below(1000);
            if ty == Ty::U64 {
                let value = self.expr(ty, depth, true);
                return format!("tick({k}, {value})");
            }
            // Cast, so typed without the context.
            let value = self.expr(ty, depth, false);
            return format!("(tick({k}, ({value}) as u64) as {})", ty.name());
        }
        self.expr(ty, depth, true)
    }

    fn index(&mut self, n: u64) -> String {
        if !self.in_module && self.rng.chance(10) {
            // An index with an effect, to show it runs once, in order.
            let inner = self.index(n);
            let k = self.rng.below(1000);
            return format!("tick({k}, {inner})");
        }
        match self.rng.below(20) {
            0 => format!("{}", n + self.rng.below(2)),
            1 | 2 => {
                let e = self.int_expr(Ty::U64, 1, true);
                format!("(({e}) % {n})")
            }
            _ => format!("{}", self.rng.below(n)),
        }
    }

    /// A write to a struct field, or to an element of one, as a statement,
    /// if there is a struct.
    fn field_write(&mut self) -> Option<String> {
        if self.structs.is_empty() {
            return None;
        }
        let i = self.rng.below(self.structs.len() as u64) as usize;
        let w = self.write_in(i, 0);
        let base = self.struct_ref(i);
        Some(w.replace("@B", &base))
    }

    /// An assignment to `place`, of type `t`, sometimes compound.
    fn assign(&mut self, place: &str, t: Ty) -> String {
        let depth = self.max_depth;
        if matches!(t, Ty::Ref(_)) {
            self.escapes = true;
        }
        if t != Ty::Bool && !matches!(t, Ty::Ref(_)) && self.rng.chance(40) {
            let op = *self.rng.pick(&["+=", "-=", "*=", "/=", "%=", "&=", "|=", "^="]);
            let value = self.ticked(t, depth);
            format!("{place} {op} {value};")
        } else {
            let value = self.expr(t, depth, true);
            format!("{place} = {value};")
        }
    }

    /// A statement that changes struct `i`, with `@B` for its reference.
    fn write_in(&mut self, i: usize, depth: u32) -> String {
        let fields = self.structs[i].clone();
        let k = self.rng.below(fields.len() as u64) as usize;
        let danger = self.danger;
        match fields[k] {
            Fld::Scalar(t) => self.assign(&format!("@B.f{k}"), t),
            Fld::Array(t, n) => {
                let idx = self.index(n);
                self.assign(&format!("@B.f{k}[{idx}]"), t)
            }
            Fld::List(t, n) => {
                let l = format!("@B.f{k}");
                match self.rng.below(8) {
                    0 | 1 if self.rng.chance(danger) => {
                        let v = self.expr(t, self.max_depth, true);
                        format!("{l}.push({v});")
                    }
                    0 | 1 => {
                        let v = self.expr(t, self.max_depth, true);
                        format!("if !{l}.is_full() {{ {l}.push({v}); }}")
                    }
                    2 => format!("{l}.pop();"),
                    3 if self.rng.chance(30) => format!("{l}.clear();"),
                    3 | 4 if self.rng.chance(danger) => {
                        let idx = self.index(n);
                        self.assign(&format!("{l}[{idx}]"), t)
                    }
                    3 | 4 => {
                        let idx = self.index(n);
                        let a = self.assign(&format!("{l}[{idx}]"), t);
                        format!("if {idx} < {l}.len() {{ {a} }}")
                    }
                    5 => {
                        let (idx, v) = (self.index(n), self.expr(t, self.max_depth, true));
                        if self.rng.chance(danger) {
                            format!("{l}.set({idx}, {v});")
                        } else {
                            format!("if {idx} < {l}.len() {{ {l}.set({idx}, {v}); }}")
                        }
                    }
                    6 => {
                        let idx = self.index(n);
                        if self.rng.chance(danger) {
                            format!("{l}.swap_remove({idx});")
                        } else {
                            format!("if {idx} < {l}.len() {{ {l}.swap_remove({idx}); }}")
                        }
                    }
                    _ => {
                        let v = self.expr(t, self.max_depth, true);
                        format!("if !{l}.is_full() {{ {l}.push({v}); }}")
                    }
                }
            }
            Fld::Embed(j) if depth < 2 => self.write_in(j, depth + 1).replace("@B", &format!("@B.f{k}")),
            Fld::Structs(j, n) if depth < 2 => {
                let idx = self.index(n);
                self.write_in(j, depth + 1).replace("@B", &format!("@B.f{k}[{idx}]"))
            }
            Fld::Lists(j, n) if depth < 2 => {
                let l = format!("@B.f{k}");
                match self.rng.below(6) {
                    0 if self.rng.chance(danger) => format!("{l}.push_zeroed();"),
                    0 => format!("if !{l}.is_full() {{ {l}.push_zeroed(); }}"),
                    1 => format!("{l}.pop();"),
                    2 => {
                        let idx = self.index(n);
                        if self.rng.chance(danger) {
                            format!("{l}.swap_remove({idx});")
                        } else {
                            format!("if {idx} < {l}.len() {{ {l}.swap_remove({idx}); }}")
                        }
                    }
                    3 if !self.rng.chance(danger) => {
                        let sub = self.write_in(j, depth + 1).replace("@B", "@E");
                        format!("if !{l}.is_full() {{ let e = {l}.push_zeroed(); {} }}", sub.replace("@E", "e"))
                    }
                    _ => {
                        let idx = self.index(n);
                        let sub = self.write_in(j, depth + 1).replace("@B", &format!("{l}[{idx}]"));
                        if self.rng.chance(danger) {
                            sub
                        } else {
                            format!("if {idx} < {l}.len() {{ {sub} }}")
                        }
                    }
                }
            }
            _ => format!("@B.f{k}.len();"),
        }
    }

    fn int_expr(&mut self, ty: Ty, depth: u32, ctx: bool) -> String {
        let leaf = depth == 0 || self.rng.chance(25);
        if leaf {
            if ty == Ty::U64 && !self.enums.is_empty() && self.rng.chance(12) {
                return self.variant().0;
            }
            if ty == Ty::U64 && self.rng.chance(3) {
                // The rent sysvar, read through the builtins.
                return match self.rng.below(3) {
                    0 => format!("{}()", self.builtin("rent_lamports_per_byte_year")),
                    1 => format!("{}()", self.builtin("rent_exemption_threshold_bits")),
                    _ => {
                        let len = self.rng.below(20_000);
                        format!("{}({len})", self.builtin("rent_minimum"))
                    }
                };
            }
            if self.rng.chance(15) {
                if let Some(e) = self.element(ty) {
                    return e;
                }
            }
            if self.rng.chance(8) {
                if let Some(e) = self.tuple_element(ty) {
                    return e;
                }
            }
            if ty == Ty::U64 && self.rng.chance(5) {
                if let Some(a) = self.arrays(None).first() {
                    return format!("{}.len()", a.name);
                }
            }
            let vars = self.vars_of(ty);
            if !vars.is_empty() && self.rng.chance(65) {
                return self.rng.pick(&vars).name.clone();
            }
            let v = self.int_value(ty);
            return self.int_lit(ty, ctx, v);
        }
        let d = depth - 1;
        match self.rng.below(18) {
            16 => self.match_expr(ty, d, ctx),
            // Two narrower unsigned values widened, then combined: the
            // compiler multiplies two such u128 factors in one step.
            0 if ty == Ty::U128 && self.rng.chance(40) => {
                let op = *self.rng.pick(&["*", "*", "*", "/", "+", "-"]);
                let side = |g: &mut Self| {
                    let from = g.some_int(&[Ty::U8, Ty::U32, Ty::U64, Ty::U64]);
                    let x = g.int_expr(from, d, false);
                    format!("({x} as u128)")
                };
                let (l, r) = (side(self), side(self));
                match op {
                    "/" => format!("({l} / ({r}).max(1))"),
                    "-" => format!("({l} - ({r}).min({l}))"),
                    _ => format!("({l} {op} {r})"),
                }
            }
            // An `Option`, made and taken apart: `unwrap_or`, `if let`,
            // and, when risky, `unwrap` of a `None`.
            1 if self.rng.chance(30) => {
                let a = self.int_expr(ty, d, true);
                let b = self.int_expr(ty, d, true);
                let c = self.bool_expr(d);
                let o = format!("opt{}", self.rng.below(1_000_000));
                let make = format!("let {o}: Option<{}> = if {c} {{ Some({a}) }} else {{ None }};", ty.name());
                match self.rng.below(3) {
                    0 => format!("{{ {make} {o}.unwrap_or({b}) }}"),
                    1 => format!("{{ {make} if let Some(x) = {o} {{ x }} else {{ {b} }} }}"),
                    _ if self.rng.chance(self.danger) => format!("{{ {make} {o}.unwrap() }}"),
                    _ => format!("{{ {make} if {o}.is_some() {{ {o}.unwrap() }} else {{ {b} }} }}"),
                }
            }
            // A slice over the heap, read at an index that may be past its
            // end.
            2 if self.rng.chance(25) => {
                let n = 1 + self.rng.below(6);
                let off = self.rng.below(8) * 8;
                let i = if self.rng.chance(self.danger) { self.rng.below(n + 2) } else { self.rng.below(n) };
                let s = format!("{}::slice_at({HEAP:#x} + {off}, {n})", ty.name());
                match self.rng.below(3) {
                    0 => format!("{s}[{i}]"),
                    1 => format!("{s}[({}) as u64 % {}]", self.int_expr(Ty::U8, d, false), n + if self.rng.chance(self.danger) { 1 } else { 0 }),
                    _ => format!("({s}.len() as {})", ty.name()),
                }
            }
            0..=4 => {
                let op = *self.rng.pick(&["+", "-", "*", "/", "%", "&", "|", "^", "+", "-", "*"]);
                let l = self.int_expr(ty, d, false);
                let r = self.int_expr(ty, d, true);
                // Unless this one is meant to be risky, keep the right side
                // in range so the program goes on: `l - r.min(l)`, `l / r.max(1)`.
                let guard = !self.rng.chance(self.danger);
                match op {
                    // A signed result stays in range by wrapping.
                    "+" | "-" | "*" if guard && ty.signed() => {
                        let m = match op {
                            "+" => "wrapping_add",
                            "-" => "wrapping_sub",
                            _ => "wrapping_mul",
                        };
                        format!("({l}).{m}({r})")
                    }
                    // A divisor of -1 overflows only `MIN`; any other
                    // negative one, nothing.
                    "/" | "%" if ty.signed() && self.rng.chance(15) => format!("({l} {op} (-1{}))", ty.name()),
                    "/" | "%" if guard && ty.signed() && self.rng.chance(50) => format!("({l} {op} ({r}).min(-1))"),
                    "-" if guard => format!("({l} - ({r}).min({l}))"),
                    "/" | "%" if guard => format!("({l} {op} ({r}).max(1))"),
                    _ => format!("({l} {op} {r})"),
                }
            }
            5 => {
                // A shift; the amount is often near the width.
                let op = if self.rng.chance(50) { "<<" } else { ">>" };
                let l = self.int_expr(ty, d, ctx);
                let sty = self.some_int(&INTS);
                let amount = if self.rng.chance(75) {
                    let over = if self.rng.chance(self.danger) { 3 } else { 0 };
                    let a = (self.rng.below(ty.bits() as u64 + over) as u128).min(sty.max());
                    self.int_lit(sty, sty == Ty::U32, a)
                } else {
                    self.int_expr(sty, d, false)
                };
                format!("({l} {op} {amount})")
            }
            6 => {
                let from = self.some_int(&[Ty::U8, Ty::U16, Ty::U32, Ty::U64, Ty::U128, Ty::Bool]);
                let inner = self.expr(from, d, false);
                format!("({inner} as {})", ty.name())
            }
            7 | 8 => {
                let m = *self.rng.pick(&["wrapping_add", "wrapping_sub", "wrapping_mul", "min", "max"]);
                let recv = self.int_expr(ty, d, ctx);
                let arg = self.int_expr(ty, d, true);
                // A bare literal receiver needs parentheses: `(5u8).min(..)`.
                format!("({recv}).{m}({arg})")
            }
            9 if ty.signed() && self.rng.chance(50) => {
                // Negation or `abs`: of `MIN` they overflow.
                let x = self.int_expr(ty, d, ctx);
                let x = if self.rng.chance(self.danger) { x } else { format!("({x}).max({}::MIN + 1)", ty.name()) };
                if self.rng.chance(50) { format!("(-({x}))") } else { format!("({x}).abs()") }
            }
            9 if self.signed && !ty.signed() && self.rng.chance(30) => {
                // `unsigned_abs` of the signed type of the same width.
                let s = SIGNED[INTS.iter().position(|t| *t == ty).unwrap()];
                let x = self.int_expr(s, d, false);
                format!("({x}).unsigned_abs()")
            }
            9 => format!("(!{})", self.int_expr(ty, d, ctx)),
            10 => {
                let c = self.bool_expr(d);
                let a = self.int_expr(ty, d, ctx);
                let b = self.int_expr(ty, d, true);
                format!("(if {c} {{ {a} }} else {{ {b} }})")
            }
            11 => {
                // A block with its own local, which may shadow an outer one.
                let name = match self.vars_of(ty).first() {
                    Some(v) if self.rng.chance(40) => v.name.clone(),
                    _ => self.fresh("t"),
                };
                let init = self.int_expr(ty, d, true);
                self.scopes.push(vec![Var { name: name.clone(), ty, assignable: false, len: 0 }]);
                let tail = self.int_expr(ty, d, ctx);
                self.pop_scope();
                format!("{{ let {name}: {} = {init}; {tail} }}", ty.name())
            }
            12 | 13 => {
                let callable: Vec<usize> = (0..self.funcs.len()).filter(|&i| self.funcs[i].ret == ty).collect();
                if callable.is_empty() {
                    return self.int_expr(ty, d, ctx);
                }
                let i = *self.rng.pick(&callable);
                let params = self.funcs[i].params.clone();
                self.escapes |= self.funcs[i].escapes;
                let args: Vec<String> = params.iter().map(|&p| self.expr(p, d, true)).collect();
                format!("{}{}({})", self.call_prefix, self.funcs[i].name, args.join(", "))
            }
            14 => {
                // Bytes of a string, or its length.
                let strings: Vec<Var> = self.visible().into_iter().filter(|v| matches!(v.ty, Ty::Str | Ty::Bytes)).collect();
                if strings.is_empty() {
                    return self.int_expr(ty, d, ctx);
                }
                let s = self.rng.pick(&strings).clone();
                match ty {
                    Ty::U8 => {
                        let idx = if self.rng.chance(80) {
                            let i = self.rng.below(s.len + 2);
                            self.int_lit(Ty::U64, true, i as u128)
                        } else {
                            self.int_expr(Ty::U64, d, true)
                        };
                        format!("{}[{idx}]", s.name)
                    }
                    Ty::U64 => format!("{}.len()", s.name),
                    _ => format!("({}.len() as {})", s.name, ty.name()),
                }
            }
            _ => {
                // A struct's field, half the time when there is one.
                if self.rng.chance(50) {
                    if let Some(e) = self.field_read(ty) {
                        return e;
                    }
                }
                // A heap load, of any width, cast to the type.
                let w = *self.rng.pick(&INTS);
                let off = self.rng.below(8) * 8;
                let load = format!("{}({HEAP:#x} + {off})", self.builtin(&format!("load_{}", w.name())));
                if w == ty { load } else { format!("({load} as {})", ty.name()) }
            }
        }
    }

    /// A variant of one of the enums, as `Kk::Vi`, and the enum's index.
    fn variant(&mut self) -> (String, usize) {
        let k = self.rng.below(self.enums.len() as u64) as usize;
        let v = self.rng.pick(&self.enums[k]).clone();
        (format!("K{k}::{v}"), k)
    }

    /// A `match` giving a `ty`: on an enum, a `bool` or an integer.
    fn match_expr(&mut self, ty: Ty, d: u32, ctx: bool) -> String {
        let mut arms: Vec<String> = Vec::new();
        let scrutinee;
        if !self.enums.is_empty() && self.rng.chance(30) {
            let (v, k) = self.variant();
            let other = self.int_expr(Ty::U64, d, false);
            let c = self.bool_expr(d);
            scrutinee = match self.rng.below(3) {
                0 => v,
                1 => format!("(if {c} {{ {v} }} else {{ {other} }})"),
                _ => format!("{{ let t: K{k} = {v}; t }}"),
            };
            let mut vs = self.enums[k].clone();
            // Every variant, some joined with `|`; or some, then `_`.
            let catch_all = self.rng.chance(40) || self.rng.chance(50) && vs.len() > 1;
            if catch_all {
                vs.truncate(self.rng.below(vs.len() as u64) as usize + 1);
            }
            let mut i = 0;
            while i < vs.len() {
                let n = (1 + self.rng.below(2) as usize).min(vs.len() - i);
                let pats: Vec<String> = vs[i..i + n].iter().map(|v| format!("K{k}::{v}")).collect();
                let body = self.int_expr(ty, d, ctx || !arms.is_empty());
                arms.push(format!("{} => {body}", pats.join(" | ")));
                i += n;
            }
            if catch_all || !self.rng.chance(70) {
                let body = self.int_expr(ty, d, true);
                arms.push(format!("_ => {body}"));
            }
            return format!("(match {scrutinee} {{ {} }})", arms.join(", "));
        }
        if self.rng.chance(20) {
            let c = self.bool_expr(d);
            let a = self.int_expr(ty, d, ctx);
            let b = self.int_expr(ty, d, true);
            let first = self.rng.chance(50);
            let last = if self.rng.chance(30) { "_".to_string() } else { (!first).to_string() };
            return format!("(match {c} {{ {first} => {a}, {last} => {b} }})");
        }
        let sty = self.some_int(&INTS);
        scrutinee = self.int_expr(sty, d, false);
        for _ in 0..1 + self.rng.below(3) {
            let pat = match self.rng.below(5) {
                0 | 1 => {
                    let v = self.int_value(sty);
                    sty.show(v)
                }
                2 => {
                    let (a, b) = (self.int_value(sty), self.int_value(sty));
                    format!("{} | {}", sty.show(a), sty.show(b))
                }
                3 => {
                    let (a, b) = (self.int_value(sty), self.int_value(sty));
                    // In the type's order: a signed value's form is an `i128`.
                    let le = if sty.signed() { a as i128 <= b as i128 } else { a <= b };
                    let (lo, hi) = if le { (a, b) } else { (b, a) };
                    let (l, h) = (sty.show(lo), sty.show(hi));
                    if lo != hi && self.rng.chance(50) { format!("{l}..{h}") } else { format!("{l}..={h}") }
                }
                _ => {
                    // A binding with a guard: both can use it.
                    let name = self.fresh("m");
                    self.scopes.push(vec![Var { name: name.clone(), ty: sty, assignable: false, len: 0 }]);
                    let guard = self.bool_expr(d);
                    let body = self.int_expr(ty, d, ctx || !arms.is_empty());
                    self.pop_scope();
                    arms.push(format!("{name} if {guard} => {body}"));
                    continue;
                }
            };
            let body = self.int_expr(ty, d, ctx || !arms.is_empty());
            arms.push(format!("{pat} => {body}"));
        }
        if self.rng.chance(50) {
            let body = self.int_expr(ty, d, true);
            arms.push(format!("_ => {body}"));
        } else {
            let name = self.fresh("m");
            self.scopes.push(vec![Var { name: name.clone(), ty: sty, assignable: false, len: 0 }]);
            let body = self.int_expr(ty, d, true);
            self.pop_scope();
            arms.push(format!("{name} => {body}"));
        }
        format!("(match {scrutinee} {{ {} }})", arms.join(", "))
    }

    fn bool_expr(&mut self, depth: u32) -> String {
        let leaf = depth == 0 || self.rng.chance(20);
        if leaf {
            let vars = self.vars_of(Ty::Bool);
            if !vars.is_empty() && self.rng.chance(50) {
                return self.rng.pick(&vars).name.clone();
            }
            if self.rng.chance(25) {
                if let Some(e) = self.field_read(Ty::Bool) {
                    return e;
                }
            }
            if self.rng.chance(15) {
                if let Some(e) = self.element(Ty::Bool) {
                    return e;
                }
            }
            if self.rng.chance(8) {
                if let Some(e) = self.tuple_element(Ty::Bool) {
                    return e;
                }
            }
            return if self.rng.chance(50) { "true".into() } else { "false".into() };
        }
        let d = depth - 1;
        match self.rng.below(9) {
            0..=3 => {
                let op = *self.rng.pick(&["==", "!=", "<", "<=", ">", ">="]);
                let ty = self.some_int(&INTS);
                let l = self.int_expr(ty, d, false);
                let r = self.int_expr(ty, d, true);
                format!("({l} {op} {r})")
            }
            4 | 5 => {
                let op = *self.rng.pick(&["&&", "||", "&", "|", "^", "==", "!="]);
                format!("({} {op} {})", self.bool_expr(d), self.bool_expr(d))
            }
            6 => format!("(!{})", self.bool_expr(d)),
            7 => {
                let callable: Vec<usize> = (0..self.funcs.len()).filter(|&i| self.funcs[i].ret == Ty::Bool).collect();
                if callable.is_empty() {
                    return self.bool_expr(d);
                }
                let i = *self.rng.pick(&callable);
                let params = self.funcs[i].params.clone();
                self.escapes |= self.funcs[i].escapes;
                let args: Vec<String> = params.iter().map(|&p| self.expr(p, d, true)).collect();
                format!("{}{}({})", self.call_prefix, self.funcs[i].name, args.join(", "))
            }
            _ => format!("(if {} {{ {} }} else {{ {} }})", self.bool_expr(d), self.bool_expr(d), self.bool_expr(d)),
        }
    }

    /// Five values, each as a `u64`, for `log_u64`.
    fn log_args(&mut self) -> String {
        let mut args = Vec::new();
        let vars = self.visible();
        for _ in 0..5 {
            let ints: Vec<&Var> = vars.iter().filter(|v| v.ty != Ty::Str && v.ty != Ty::Bytes).collect();
            let arg = if !ints.is_empty() && self.rng.chance(60) {
                let v = (*self.rng.pick(&ints)).clone();
                if matches!(v.ty, Ty::Ref(_)) {
                    self.escapes = true;
                }
                if v.ty == Ty::U64 { v.name } else { format!("{} as u64", v.name) }
            } else {
                let ty = *self.rng.pick(&[Ty::U8, Ty::U16, Ty::U32, Ty::U64, Ty::Bool]);
                let e = self.expr(ty, 2, ty == Ty::U64);
                if ty == Ty::U64 { e } else { format!("{e} as u64") }
            };
            args.push(arg);
        }
        args.join(", ")
    }

    // --------------------------------------------------------- statements

    fn block(&mut self, max: usize) {
        self.scopes.push(Vec::new());
        self.indent += 1;
        let n = 1 + self.rng.below(max as u64) as usize;
        for _ in 0..n {
            if self.fuel == 0 {
                break;
            }
            self.stmt();
        }
        self.indent -= 1;
        self.pop_scope();
    }

    fn stmt(&mut self) {
        self.fuel -= 1;
        let depth = self.max_depth;
        if self.rng.chance(3) {
            // A digest into the heap, which later loads read.
            let strings: Vec<Var> = self.visible().into_iter().filter(|v| matches!(v.ty, Ty::Str | Ty::Bytes)).collect();
            let data = match strings.first() {
                Some(s) if self.rng.chance(50) => s.name.clone(),
                _ => format!("\"{}\"", "ab".repeat(self.rng.below(40) as usize)),
            };
            let off = self.rng.below(5) * 8;
            let f = self.builtin("sha256");
            self.line(&format!("{f}({data}, {HEAP:#x} + {off});"));
            return;
        }
        match self.rng.below(20) {
            0..=4 => {
                let ty = self.some_int(&[Ty::U8, Ty::U16, Ty::U32, Ty::U64, Ty::U64, Ty::U128, Ty::Bool]);
                let shadow = self.vars_of(ty).first().map(|v| v.name.clone()).filter(|_| self.rng.chance(15));
                let name = shadow.unwrap_or_else(|| self.fresh("v"));
                let m = if self.rng.chance(60) { "mut " } else { "" };
                if self.rng.chance(20) {
                    // No annotation: the initializer carries its own type.
                    let init = self.expr(ty, depth, false);
                    self.line(&format!("let {m}{name} = {init};"));
                } else {
                    let init = self.expr(ty, depth, true);
                    self.line(&format!("let {m}{name}: {} = {init};", ty.name()));
                }
                self.declare(Var { name, ty, assignable: !m.is_empty(), len: 0 });
            }
            5..=7 => {
                let targets: Vec<Var> = self.visible().into_iter().filter(|v| v.assignable).collect();
                if targets.is_empty() {
                    return self.log();
                }
                let v = self.rng.pick(&targets).clone();
                let compound = v.ty != Ty::Bool && self.rng.chance(50);
                if compound {
                    let op = *self.rng.pick(&["+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<=", ">>="]);
                    let value = if op.starts_with("<<") || op.starts_with(">>") {
                        let a = self.rng.below(v.ty.bits() as u64 + 2);
                        format!("{a}u32")
                    } else {
                        self.expr(v.ty, depth, true)
                    };
                    self.line(&format!("{} {op} {value};", v.name));
                } else {
                    let value = self.expr(v.ty, depth, true);
                    self.line(&format!("{} = {value};", v.name));
                }
            }
            8 if self.rng.chance(50) => self.let_array(),
            10 if !self.tuple_fns.is_empty() && self.rng.chance(60) => self.let_tuple(),
            9 if self.rng.chance(50) => self.array_write(),
            8..=10 => self.log(),
            11 => {
                let text = *self.rng.pick(&["", "a", "rattle", "sbpf v3", "0123456789abcdef"]);
                let var = self.fresh("s");
                let (ty, lit) =
                    if self.rng.chance(50) { (Ty::Str, format!("\"{text}\"")) } else { (Ty::Bytes, format!("b\"{text}\"")) };
                self.line(&format!("let {var}: {} = {lit};", ty.name()));
                self.declare(Var { name: var, ty, assignable: false, len: text.len() as u64 });
            }
            12 | 13 => {
                let c = self.bool_expr(depth);
                self.line(&format!("if {c} {{"));
                self.block(3);
                if self.rng.chance(50) {
                    self.line("} else {");
                    self.block(3);
                }
                self.line("}");
            }
            14 | 15 if self.loops < 2 => self.loop_stmt(),
            16 if self.loops > 0 => {
                let c = self.bool_expr(2);
                let what = if self.rng.chance(50) { "break" } else { "continue" };
                self.line(&format!("if {c} {{ {what}; }}"));
            }
            17 if self.rng.chance(25) && self.values.iter().any(|v| *v) => self.value_block(),
            17 if self.rng.chance(50) && !self.structs.is_empty() => {
                if self.rng.chance(30) {
                    // A reference in a variable, for later reads and writes.
                    let i = self.rng.below(self.structs.len() as u64) as usize;
                    let name = self.fresh("s");
                    let init = self.struct_ref(i);
                    if self.rng.chance(50) {
                        self.line(&format!("let {name}: {} = {init};", Ty::Ref(i).name()));
                    } else {
                        self.line(&format!("let {name} = {init};"));
                    }
                    self.declare(Var { name, ty: Ty::Ref(i), assignable: false, len: 0 });
                } else if let Some(w) = self.field_write() {
                    self.line(&w);
                }
            }
            17 if self.rng.chance(30) => {
                // A pointer read back from memory, whose size the compiler
                // can't know, then read through at small offsets: the
                // checked additions to it after a read through it.
                let q = self.fresh("q");
                let target = self.rng.below(8) * 8;
                let store = self.builtin("store_u64");
                let load = self.builtin("load_u64");
                self.line(&format!("{store}({HEAP:#x} + 4096, {HEAP:#x} + {target});"));
                self.line(&format!("let {q}: u64 = {load}({HEAP:#x} + 4096);"));
                self.declare(Var { name: q.clone(), ty: Ty::U64, assignable: false, len: 0 });
                for _ in 0..1 + self.rng.below(3) {
                    let w = *self.rng.pick(&INTS);
                    let x = self.fresh("x");
                    let f = self.builtin(&format!("load_{}", w.name()));
                    let at = if self.rng.chance(30) { q.clone() } else { format!("{q} + {}", self.rng.below(41)) };
                    self.line(&format!("let {x}: {} = {f}({at});", w.name()));
                    self.declare(Var { name: x, ty: w, assignable: false, len: 0 });
                }
            }
            17 => {
                let w = *self.rng.pick(&INTS);
                let off = self.rng.below(8) * 8;
                let value = self.expr(w, depth, true);
                let store = self.builtin(&format!("store_{}", w.name()));
                self.line(&format!("{store}({HEAP:#x} + {off}, {value});"));
            }
            18 if self.rng.chance(30) => {
                let c = self.bool_expr(2);
                let value = if self.entry {
                    // The entry point: a small code, so the VM reports it.
                    self.rng.below(4).to_string()
                } else {
                    self.expr(self.ret, 2, true)
                };
                self.line(&format!("if {c} {{ return {value}; }}"));
            }
            _ => {
                let callable: Vec<usize> = (0..self.funcs.len()).collect();
                if callable.is_empty() {
                    return self.log();
                }
                let i = *self.rng.pick(&callable);
                let params = self.funcs[i].params.clone();
                self.escapes |= self.funcs[i].escapes;
                let args: Vec<String> = params.iter().map(|&p| self.expr(p, 2, true)).collect();
                let call = format!("{}{}({})", self.call_prefix, self.funcs[i].name, args.join(", "));
                if self.rng.chance(50) {
                    self.line(&format!("{call};"));
                } else {
                    let ret = self.funcs[i].ret;
                    let name = self.fresh("r");
                    self.line(&format!("let {name}: {} = {call};", ret.name()));
                    self.declare(Var { name, ty: ret, assignable: false, len: 0 });
                }
            }
        }
    }

    fn log(&mut self) {
        if self.rng.chance(20) {
            let text = *self.rng.pick(&["checkpoint", "in the loop", "here", "a b c"]);
            let log = self.builtin("log");
            self.line(&format!("{log}(\"{text}\");"));
        } else {
            let args = self.log_args();
            let log = self.builtin("log_u64");
            self.line(&format!("{log}({args});"));
        }
    }

    fn loop_stmt(&mut self) {
        let counter = self.fresh("i");
        let bound = 1 + self.rng.below(5);
        self.line(&format!("let mut {counter}: u64 = 0;"));
        // The counter is visible to the body but never assigned by it.
        self.declare(Var { name: counter.clone(), ty: Ty::U64, assignable: false, len: 0 });
        self.loops += 1;
        if self.rng.chance(35) {
            // `for` over a range of a few values of some type, perhaps
            // ending at its largest value.
            let ty = self.some_int(&INTS);
            let span = self.rng.below(5) as u128;
            let (lo, hi, inclusive) = if ty.signed() {
                // From below zero, or from the smallest value, or up to the largest.
                let (min, max) = (ty.min() as i128, ty.max() as i128);
                let lo = match self.rng.below(10) {
                    0..=2 => max - span as i128,
                    3 => min,
                    4..=6 => -(self.rng.below(4) as i128),
                    _ => self.rng.below(4) as i128,
                };
                let hi = (lo + span as i128).min(max);
                (lo as u128, hi as u128, hi == max || self.rng.chance(40))
            } else {
                let lo = if self.rng.chance(30) { ty.max().saturating_sub(span) } else { self.rng.below(4) as u128 };
                let hi = (lo + span).min(ty.max());
                (lo, hi, hi == ty.max() || self.rng.chance(40))
            };
            let range = if inclusive { "..=" } else { ".." };
            let n = ty.name();
            let (lo, hi) = (ty.show(lo), ty.show(hi));
            let typed = |s: &str| if s.starts_with('-') { format!("({s}{n})") } else { format!("{s}{n}") };
            let (lo, hi) = match self.rng.below(3) {
                0 if ty == Ty::U64 => (lo, hi),
                0 | 1 => (typed(&lo), hi),
                _ => (lo, format!("({})", typed(&hi))),
            };
            let var = if self.rng.chance(20) { "_".to_string() } else { self.fresh("k") };
            self.line(&format!("for {var} in {lo}{range}{hi} {{"));
            self.indent += 1;
            self.line(&format!("{counter} += 1;"));
            self.indent -= 1;
            self.scopes.push(Vec::new());
            if var != "_" {
                self.declare(Var { name: var, ty, assignable: false, len: 0 });
            }
            self.block(3);
            self.pop_scope();
        } else if self.rng.chance(70) {
            self.line(&format!("while {counter} < {bound} {{"));
            self.indent += 1;
            self.line(&format!("{counter} += 1;"));
            self.indent -= 1;
            self.block(3);
        } else {
            self.line("loop {");
            self.indent += 1;
            self.line(&format!("if {counter} >= {bound} {{ break; }}"));
            self.line(&format!("{counter} += 1;"));
            self.indent -= 1;
            self.block(3);
        }
        self.line("}");
        self.loops -= 1;
    }

    // ---------------------------------------------------------- functions

    fn function(&mut self, name: &str, params: &[Ty], ret: Ty, fuel: usize) {
        self.scopes = vec![Vec::new()];
        self.tuple_vars.clear();
        self.fuel = fuel;
        self.ret = ret;
        let mut ps = Vec::new();
        for &p in params {
            let n = self.fresh("p");
            ps.push(format!("{n}: {}", p.name()));
            // A string parameter's length is unknown; indexes run past 16.
            self.declare(Var { name: n, ty: p, assignable: false, len: 16 });
        }
        // Sometimes the entry point takes the input region's address, an
        // ordinary u64 to the rest of the program (checked arithmetic on it
        // can overflow), and reads the input through it.
        let input = name == "entrypoint" && self.rng.chance(50);
        if input {
            ps.push("input: u64".to_string());
            self.declare(Var { name: "input".to_string(), ty: Ty::U64, assignable: false, len: 0 });
        }
        let vis = if self.in_module { "pub " } else { "" };
        self.line(&format!("{vis}fn {name}({}) -> {} {{", ps.join(", "), ret.name()));
        self.indent += 1;
        if input {
            for _ in 0..self.rng.below(4) {
                // The input of a call with no accounts and no data: the
                // account count, the data length, then the program id.
                let (ty, f, at) = if self.rng.chance(50) {
                    (Ty::U64, "load_u64", 8 * self.rng.below(6))
                } else {
                    (Ty::U8, "load_u8", 16 + self.rng.below(32))
                };
                let n = self.fresh("i");
                let f = self.builtin(f);
                self.line(&format!("let {n}: {} = {f}(input + {at});", ty.name()));
                self.declare(Var { name: n, ty, assignable: false, len: 0 });
            }
        }
        while self.fuel > 0 {
            self.stmt();
        }
        let tail = if name == "entrypoint" {
            if self.rng.chance(70) { "0".to_string() } else { format!("({} as u64) % 3", self.expr(Ty::U8, 2, false)) }
        } else {
            self.expr(ret, 3, true)
        };
        if name != "entrypoint" && self.rng.chance(15) {
            // A loop that only `return` leaves, as the function's end: it
            // needs no value after it.
            let n = self.fresh("n");
            let stop = 1 + self.rng.below(4);
            let c = self.bool_expr(2);
            self.line(&format!("let mut {n}: u64 = 0;"));
            self.line("loop {");
            self.line(&format!("    {n} += 1;"));
            self.line(&format!("    if {n} > {stop} || {c} {{ return {tail}; }}"));
            self.line("}");
        } else {
            self.line(&tail);
        }
        self.indent -= 1;
        self.line("}");
        self.line("");
    }
}

/// `fn tI(..) -> (A, B, ..) { .. }`: two or three elements, at most four
/// words, sometimes returned early.
fn tuple_fn(g: &mut Gen, i: u64) {
    let mut elems = Vec::new();
    for _ in 0..2 + g.rng.below(2) {
        let e = g.some_int(&[Ty::U8, Ty::U16, Ty::U32, Ty::U64, Ty::U64, Ty::U128, Ty::Bool]);
        if elems.iter().map(|e: &Ty| e.words()).sum::<usize>() + e.words() <= 4 {
            elems.push(e);
        }
    }
    if elems.len() < 2 {
        elems.push(Ty::Bool);
    }
    let mut params: Vec<Ty> = (0..g.rng.below(4)).map(|_| g.some_int(&[Ty::U8, Ty::U32, Ty::U64, Ty::U128, Ty::Bool])).collect();
    let name = format!("t{i}");
    g.scopes = vec![Vec::new()];
    g.ret = Ty::U64;
    let mut ps = Vec::new();
    // Sometimes a tuple of its own type comes first: it can change its copy
    // and give it back.
    let takes = g.rng.chance(40);
    let tm = takes && g.rng.chance(60);
    let saved_vars = std::mem::take(&mut g.tuple_vars);
    if takes {
        let words: usize = elems.iter().map(|e| e.words()).sum();
        let mut w = words;
        params.retain(|p| {
            w += p.words();
            w <= 9
        });
        let types: Vec<&str> = elems.iter().map(|e| e.name()).collect();
        ps.push(format!("{}tp: ({})", if tm { "mut " } else { "" }, types.join(", ")));
        g.tuple_vars.push(("tp".to_string(), elems.clone(), 1));
    }
    for &p in &params {
        let n = g.fresh("p");
        ps.push(format!("{n}: {}", p.name()));
        g.declare(Var { name: n, ty: p, assignable: false, len: 0 });
    }
    let types: Vec<&str> = elems.iter().map(|e| e.name()).collect();
    g.line(&format!("fn {name}({}) -> ({}) {{", ps.join(", "), types.join(", ")));
    g.indent += 1;
    let depth = g.max_depth.min(3);
    let tuple = |g: &mut Gen| {
        let xs: Vec<String> = elems.clone().iter().map(|&e| g.expr(e, depth, true)).collect();
        format!("({})", xs.join(", "))
    };
    if tm {
        for _ in 0..1 + g.rng.below(3) {
            if g.rng.chance(25) {
                let whole = tuple(g);
                g.line(&format!("tp = {whole};"));
            } else {
                let k = g.rng.below(elems.len() as u64) as usize;
                let a = g.assign(&format!("tp.{k}"), elems[k]);
                g.line(&a);
            }
        }
    }
    if g.rng.chance(30) {
        let c = g.bool_expr(2);
        let early = if takes && g.rng.chance(50) { "tp".to_string() } else { tuple(g) };
        g.line(&format!("if {c} {{"));
        g.line(&format!("    return {early};"));
        g.line("}");
    }
    let tail = if takes && g.rng.chance(50) { "tp".to_string() } else { tuple(g) };
    g.line(&tail);
    g.indent -= 1;
    g.line("}");
    g.out.push('\n');
    g.tuple_vars = saved_vars;
    g.tuple_fns.push(TupleFn { name, params, elems, takes });
}

/// A constant: a literal, a cast of one (which keeps the low bits), or an
/// earlier constant combined with a literal.
fn constant(g: &mut Gen) {
    let ty = g.some_int(&INTS);
    let lit = |g: &mut Gen, ty: Ty| {
        let v = g.int_value(ty);
        (g.int_lit(ty, true, v), v)
    };
    let (text, value) = match g.rng.below(3) {
        0 => lit(g, ty),
        1 => {
            let from = *g.rng.pick(&INTS);
            let (_, v) = lit(g, from);
            let v = v | (g.rng.wide() & from.max());
            (format!("({v:#x} as {})", ty.name()), ty.wrap(v))
        }
        _ => {
            // An earlier constant of the same kind: a signed one of the same type.
            let earlier: Vec<(Var, u128)> =
                g.consts.iter().filter(|(c, _)| c.ty.signed() == ty.signed() && (!ty.signed() || c.ty == ty)).cloned().collect();
            let (l, lv) = match earlier.is_empty() {
                true => lit(g, ty),
                false => {
                    let (c, v) = g.rng.pick(&earlier).clone();
                    (c.name, v)
                }
            };
            let (r, rv) = lit(g, ty);
            let op = *g.rng.pick(&["+", "*", "|", "&", "^", "/"]);
            let (sl, sr) = (lv as i128, rv as i128);
            let v = if ty.signed() {
                match op {
                    "+" => sl.checked_add(sr),
                    "*" => sl.checked_mul(sr),
                    "|" => Some(sl | sr),
                    "&" => Some(sl & sr),
                    "^" => Some(sl ^ sr),
                    _ => sl.checked_div(sr),
                }
                .map(|v| v as u128)
                .filter(|v| ty.wrap(*v) == *v)
            } else { match op {
                "+" => lv.checked_add(rv),
                "*" => lv.checked_mul(rv),
                "|" => Some(lv | rv),
                "&" => Some(lv & rv),
                "^" => Some(lv ^ rv),
                _ => lv.checked_div(rv),
            }.filter(|v| *v <= ty.max()) };
            match v {
                Some(v) => (format!("{l} {op} {r}"), v),
                None => lit(g, ty),
            }
        }
    };
    let name = format!("C{}", g.consts.len());
    g.out.push_str(&format!("const {name}: {} = {text};\n", ty.name()));
    g.consts.push((Var { name, ty, assignable: false, len: 0 }, value));
}

/// `enum Kn { V0, V1 = 77, .. }`, perhaps an `#[error]` one.
fn enumeration(g: &mut Gen, error: bool) {
    let k = g.enums.len();
    let mut next: u64 = if error { 6000 } else { 0 };
    let mut names = Vec::new();
    let mut text = String::new();
    for i in 0..1 + g.rng.below(5) {
        let name = format!("V{i}");
        if g.rng.chance(30) {
            // Error codes stay below 2^32; plain variants go anywhere.
            let span = if g.rng.chance(20) { if error { 1 << 30 } else { 1 << 40 } } else { 300 };
            next += g.rng.below(span);
            let _ = write!(text, "{name} = {next}, ");
        } else {
            let _ = write!(text, "{name}, ");
        }
        next += 1;
        names.push(name);
    }
    if error {
        g.out.push_str("#[error]\n");
    }
    let _ = writeln!(g.out, "enum K{k} {{ {text}}}\n");
    g.enums.push(names);
}

fn generate(seed: u64) -> String {
    let mut g = Gen {
        rng: Rng::new(seed),
        scopes: Vec::new(),
        funcs: Vec::new(),
        tuple_fns: Vec::new(),
        names: 0,
        loops: 0,
        fuel: 0,
        ret: Ty::U64,
        out: String::new(),
        indent: 0,
        qualified: false,
        entry: false,
        consts: Vec::new(),
        max_depth: 3,
        danger: 0,
        signed: false,
        structs: Vec::new(),
        in_module: false,
        call_prefix: "",
        enums: Vec::new(),
        values: Vec::new(),
        literal: Vec::new(),
        vlocals: Vec::new(),
        escapes: false,
        tuple_vars: Vec::new(),
    };
    let _ = writeln!(g.out, "// differential case {seed}");
    g.qualified = g.rng.chance(30);
    g.danger = *g.rng.pick(&[3, 10, 25, 60]);
    g.signed = g.rng.chance(50);
    g.max_depth = *g.rng.pick(&[2, 3, 3, 4, 5]);
    for _ in 0..g.rng.below(4) {
        constant(&mut g);
    }
    if !g.consts.is_empty() {
        g.out.push('\n');
    }
    for k in 0..g.rng.below(3) {
        let error = k == 0 && g.rng.chance(30);
        enumeration(&mut g, error);
    }
    if !g.qualified {
        if g.rng.chance(50) {
            g.out.push_str("use sol::*;\n\n");
        } else {
            g.out.push_str("use sol::{log, log_u64, load_u8, load_u16, load_u32, load_u64, load_u128};\n");
            g.out.push_str("use sol::{store_u8, store_u16, store_u32, store_u64, store_u128};\n");
            g.out.push_str("use sol::{rent_lamports_per_byte_year, rent_exemption_threshold_bits, rent_minimum, sha256};\n\n");
        }
    }
    // Structs over the heap, which the program also reads and writes raw.
    // Which structs hold no reference, so others can hold them in place.
    let mut holdable: Vec<usize> = Vec::new();
    for i in 0..g.rng.below(3) {
        let packed = g.rng.chance(25);
        let mut fields = Vec::new();
        let mut text = format!("{}\nstruct S{i} {{\n", if packed { "#[repr(C, packed)]" } else { "#[repr(C)]" });
        for k in 0..1 + g.rng.below(6) {
            let f = if !holdable.is_empty() && g.rng.chance(35) {
                let j = *g.rng.pick(&holdable);
                match g.rng.below(3) {
                    0 => Fld::Embed(j),
                    1 => Fld::Structs(j, 1 + g.rng.below(3)),
                    _ => Fld::Lists(j, 1 + g.rng.below(4)),
                }
            } else if g.rng.chance(12) {
                Fld::List(g.some_int(&[Ty::U8, Ty::U16, Ty::U32, Ty::U64, Ty::U128, Ty::Bool]), 1 + g.rng.below(5))
            } else if i > 0 && g.rng.chance(15) {
                // A reference to an earlier struct.
                Fld::Scalar(Ty::Ref(g.rng.below(i) as usize))
            } else if g.rng.chance(20) {
                let t = if g.rng.chance(50) { Ty::U8 } else { *g.rng.pick(&[Ty::U16, Ty::U32, Ty::U64, Ty::U128, Ty::Bool]) };
                let t = if g.rng.chance(20) { g.some_int(&[Ty::U8]) } else { t };
                Fld::Array(t, 1 + g.rng.below(12))
            } else {
                Fld::Scalar(g.some_int(&[Ty::U8, Ty::U16, Ty::U32, Ty::U64, Ty::U128, Ty::Bool]))
            };
            let ty = match f {
                Fld::Scalar(t) => t.name().to_string(),
                Fld::Array(t, n) => format!("[{}; {n}]", t.name()),
                Fld::List(t, n) => format!("List<{}, {n}>", t.name()),
                Fld::Embed(j) => format!("S{j}"),
                Fld::Structs(j, n) => format!("[S{j}; {n}]"),
                Fld::Lists(j, n) => format!("List<S{j}, {n}>"),
            };
            text.push_str(&format!("    f{k}: {ty},\n"));
            fields.push(f);
        }
        text.push_str("}\n\n");
        g.out.push_str(&text);
        if !fields.iter().any(|f| matches!(f, Fld::Scalar(Ty::Ref(_)))) {
            holdable.push(i as usize);
        }
        g.structs.push(fields);
    }
    // Which structs fit a value (at most 256 bytes: a bound on each
    // field's size and padding), and which a literal can give whole.
    let mut bound: Vec<u64> = Vec::new();
    for i in 0..g.structs.len() {
        let b: u64 = g.structs[i].iter().map(|f| 16 + match *f {
            Fld::Scalar(_) => 16,
            Fld::Array(_, n) | Fld::List(_, n) => 16 + 16 * n,
            Fld::Embed(j) => bound[j],
            Fld::Structs(j, n) | Fld::Lists(j, n) => 16 + n * bound[j],
        }).sum();
        bound.push(b);
        g.values.push(b <= 256);
        let lit = g.structs[i].iter().all(|f| match *f {
            Fld::Scalar(Ty::Ref(_)) => false,
            Fld::Scalar(_) => true,
            Fld::Embed(j) => g.literal[j],
            _ => false,
        });
        g.literal.push(lit);
    }
    // Generic functions, which expressions sometimes call: each type they
    // are used with makes an instance (0.5.0).
    g.out.push_str(GENERICS);
    let helpers = g.rng.below(4);
    // Sometimes the helpers live in a module, which sees the root's items
    // through `use super::*`.
    g.in_module = helpers > 0 && g.rng.chance(30);
    if g.in_module {
        g.out.push_str("mod helpers {\n    use super::*;\n");
        if !g.qualified && g.rng.chance(50) {
            g.out.push_str("    use sol::*;\n");
        }
        g.out.push('\n');
        g.indent = 1;
    }
    for i in 0..helpers {
        // Up to nine words of parameters; strings and u128s take two.
        // Past five, the last words travel through the caller's frame.
        let max_words = if g.rng.chance(50) { 5 } else { 9 };
        let mut params = Vec::new();
        let mut words = 0;
        for _ in 0..g.rng.below(9) {
            let mut p = g.some_int(&[Ty::U8, Ty::U16, Ty::U32, Ty::U64, Ty::U128, Ty::Bool, Ty::Str, Ty::Bytes]);
            if !g.structs.is_empty() && g.rng.chance(15) {
                p = Ty::Ref(g.rng.below(g.structs.len() as u64) as usize);
            }
            let w = p.words();
            if words + w <= max_words {
                params.push(p);
                words += w;
            }
        }
        let ret = g.some_int(&[Ty::U8, Ty::U16, Ty::U32, Ty::U64, Ty::U128, Ty::Bool]);
        let name = format!("f{i}");
        let fuel = 1 + g.rng.below(6) as usize;
        g.escapes = false;
        g.function(&name, &params, ret, fuel);
        // Declared after its body, so functions only call earlier ones and
        // no call recurses.
        let escapes = g.escapes;
        g.funcs.push(Func { name, params, ret, escapes });
    }
    if g.in_module {
        g.indent = 0;
        g.out.push_str("}\n\n");
        if g.rng.chance(50) {
            g.out.push_str("use helpers::*;\n\n");
        } else {
            g.call_prefix = "helpers::";
        }
        g.in_module = false;
    }
    for i in 0..g.structs.len() {
        if g.values[i] {
            value_fn(&mut g, i);
        }
    }
    let log = g.builtin("log_u64");
    g.out.push_str(&format!("fn tick(k: u64, v: u64) -> u64 {{\n    {log}(k, v, 0, 0, 0);\n    v\n}}\n\n"));
    for i in 0..g.rng.below(3) {
        tuple_fn(&mut g, i);
    }
    let fuel = 4 + g.rng.below(14) as usize;
    g.entry = true;
    g.function("entrypoint", &[], Ty::U64, fuel);
    g.out
}

/// The generic functions every program has.
const GENERICS: &str = "fn gsel<T>(c: bool, a: T, b: T) -> T {
    if c { a } else { b }
}

fn gmax<T>(a: T, b: T) -> T {
    if a > b { a } else { b }
}

fn gpick<T>(c: bool, a: &mut T, b: &mut T) -> &mut T {
    if c { a } else { b }
}

fn gswap<T, U>(a: T, b: U) -> (U, T) {
    (b, a)
}

fn gsize<T>() -> u64 {
    T::SIZE
}

fn gcount<const N: usize>(x: u64) -> u64 {
    x % (N as u64 + 1) + N
}

";

/// `fn vI(mut a: SI, n: u64, b: &mut SI) -> SI`: changes its copy, and
/// returns it, a copy of `*b`, or a value made in its own frame.
fn value_fn(g: &mut Gen, i: usize) {
    let fields = g.structs[i].clone();
    let mut body = Vec::new();
    for (k, f) in fields.iter().enumerate() {
        match *f {
            Fld::Scalar(Ty::Bool) => body.push(format!("a.f{k} = !a.f{k};")),
            Fld::Scalar(Ty::Ref(_)) => {}
            Fld::Scalar(t) => body.push(format!("a.f{k} = a.f{k} ^ (n as {});", t.name())),
            Fld::Embed(_) if g.rng.chance(50) => body.push(format!("a.f{k} = b.f{k};")),
            // Its lists change too: the copy is its own.
            Fld::List(t, _) if g.rng.chance(60) => {
                let v = if t == Ty::Bool { "n % 2 == 0".to_string() } else { format!("n as {}", t.name()) };
                body.push(match g.rng.below(3) {
                    0 => format!("a.f{k}.pop();"),
                    1 => format!("if !a.f{k}.is_empty() {{ a.f{k}[0] = {v}; }}"),
                    _ => format!("if !a.f{k}.is_full() {{ a.f{k}.push({v}); }}"),
                });
            }
            Fld::Lists(..) if g.rng.chance(60) => body.push(if g.rng.chance(50) {
                format!("if !a.f{k}.is_full() {{ a.f{k}.push_zeroed(); }}")
            } else {
                format!("a.f{k}.pop();")
            }),
            _ => {}
        }
    }
    let k = g.rng.below(fields.len() as u64);
    let made = match fields[k as usize] {
        Fld::Scalar(t) if t != Ty::Bool && !matches!(t, Ty::Ref(_)) => format!("c.f{k} = a.f{k} | (n as {});", t.name()),
        _ => String::new(),
    };
    let returns = if g.rng.chance(50) { format!("return *b;") } else { format!("return a;") };
    g.out.push_str(&format!(
        "fn v{i}(mut a: S{i}, n: u64, b: &mut S{i}) -> S{i} {{\n    {}\n    if n % 3 == 1 {{\n        {returns}\n    }}\n    if n % 3 == 2 {{\n        let mut c = S{i}::zeroed();\n        {made}\n        return c;\n    }}\n    a\n}}\n\n",
        body.join("\n    ")
    ));
}

impl Gen {
    /// A `SI` value: a literal, `zeroed`, a copy through `*`, of a value in
    /// scope or of a field holding one, a helper's, or a branch's.
    fn value(&mut self, i: usize, depth: u32) -> String {
        let mut opts = vec![1, 2];
        if self.literal[i] {
            opts.extend([0, 0, 0]);
        }
        let locals: Vec<String> = self.vlocals.iter().filter(|v| v.1 == i).map(|v| v.0.clone()).collect();
        if !locals.is_empty() {
            opts.extend([3, 3]);
        }
        let holders: Vec<(usize, usize)> = (0..self.structs.len())
            .flat_map(|j| self.structs[j].iter().enumerate().filter_map(move |(k, f)| matches!(f, Fld::Embed(e) if *e == i).then_some((j, k))))
            .collect();
        if !holders.is_empty() {
            opts.push(4);
        }
        if depth < 2 {
            opts.extend([5, 6, 7]);
        }
        match *self.rng.pick(&opts) {
            0 => {
                let fields = self.structs[i].clone();
                let mut ks: Vec<usize> = (0..fields.len()).collect();
                if self.rng.chance(50) {
                    ks.reverse();
                }
                let parts: Vec<String> = ks
                    .into_iter()
                    .map(|k| {
                        let v = match fields[k] {
                            Fld::Scalar(t) => self.expr(t, 2, true),
                            Fld::Embed(j) => self.value(j, depth + 1),
                            _ => unreachable!(),
                        };
                        format!("f{k}: {v}")
                    })
                    .collect();
                format!("S{i} {{ {} }}", parts.join(", "))
            }
            1 => format!("S{i}::zeroed()"),
            2 => format!("*({})", self.struct_ref(i)),
            3 => self.rng.pick(&locals).clone(),
            4 => {
                let (j, k) = *self.rng.pick(&holders);
                let outer: Vec<String> = self.vlocals.iter().filter(|v| v.1 == j).map(|v| v.0.clone()).collect();
                // Taken in place by a `let` or an assignment; read with `*`
                // anywhere.
                let star = if depth > 0 || self.rng.chance(30) { "*" } else { "" };
                if !outer.is_empty() && self.rng.chance(50) {
                    format!("{star}{}.f{k}", self.rng.pick(&outer))
                } else {
                    format!("{star}{}.f{k}", self.struct_ref(j))
                }
            }
            5 => {
                let a = self.value(i, depth + 1);
                let n = self.expr(Ty::U64, 1, true);
                let b = self.struct_ref(i);
                format!("v{i}({a}, {n}, {b})")
            }
            6 => {
                let c = self.bool_expr(1);
                let a = self.value(i, depth + 1);
                let b = self.value(i, depth + 1);
                format!("if {c} {{ {a} }} else {{ {b} }}")
            }
            _ => {
                // A generic function's instance for the struct: told from
                // the arguments when both surely are values of it.
                let c = self.bool_expr(1);
                let a = self.value(i, depth + 1);
                let b = self.value(i, depth + 1);
                let sure = |v: &str| v.starts_with(&format!("S{i} {{")) || v.starts_with(&format!("S{i}::zeroed")) || v.starts_with('*') || v.starts_with('v');
                if sure(&a) && sure(&b) && self.rng.chance(50) {
                    format!("gsel({c}, {a}, {b})")
                } else {
                    format!("gsel::<S{i}>({c}, {a}, {b})")
                }
            }
        }
    }

    /// A block with a struct value in it: changed, copied, passed, read,
    /// and copied back out to the heap.
    fn value_block(&mut self) {
        let is: Vec<usize> = (0..self.structs.len()).filter(|&i| self.values[i]).collect();
        let i = *self.rng.pick(&is);
        self.line("{");
        self.indent += 1;
        self.scopes.push(Vec::new());
        let mark = self.vlocals.len();
        let name = self.fresh("w");
        let m = self.rng.chance(75);
        let init = self.value(i, 0);
        // Unannotated, `r.f` holding a struct in place is a reference to
        // it: only what is surely a value goes without.
        let surely = init.starts_with(&format!("S{i} {{")) || init.starts_with(&format!("S{i}::zeroed")) || init.starts_with('*') || init.starts_with('v');
        let annotated = self.rng.chance(60) || !surely;
        let ty = if annotated { format!(": S{i}") } else { String::new() };
        self.line(&format!("let {}{name}{ty} = {init};", if m { "mut " } else { "" }));
        self.vlocals.push((name.clone(), i, m));
        for _ in 0..1 + self.rng.below(5) {
            match self.rng.below(9) {
                0 | 1 if m => {
                    let w = self.write_in(i, 0).replace("@B", &name);
                    self.line(&w);
                }
                2 if m => {
                    let v = self.value(i, 0);
                    self.line(&format!("{name} = {v};"));
                }
                3 => {
                    let r = self.struct_ref(i);
                    let v = if self.rng.chance(70) { name.clone() } else { self.value(i, 0) };
                    self.line(&format!("*({r}) = {v};"));
                }
                4 => {
                    // A field holding a struct in place, given a value.
                    let fields = self.structs[i].clone();
                    let embeds: Vec<(usize, usize)> = fields.iter().enumerate().filter_map(|(k, f)| match f {
                        Fld::Embed(j) => Some((k, *j)),
                        _ => None,
                    }).collect();
                    if embeds.is_empty() {
                        if let Some(w) = self.field_write() {
                            self.line(&w);
                        }
                    } else {
                        let (k, j) = *self.rng.pick(&embeds);
                        let place = if m && self.rng.chance(60) { format!("{name}.f{k}") } else { format!("{}.f{k}", self.struct_ref(i)) };
                        let v = self.value(j, 1);
                        self.line(&format!("{place} = {v};"));
                    }
                }
                5 => {
                    let other = self.fresh("w");
                    let v = self.value(i, 0);
                    let om = self.rng.chance(50);
                    self.line(&format!("let {}{other}: S{i} = {v};", if om { "mut " } else { "" }));
                    self.vlocals.push((other, i, om));
                }
                6 if m => {
                    // A helper given `&mut` the value.
                    let fs: Vec<usize> = (0..self.funcs.len()).filter(|&f| self.funcs[f].params.contains(&Ty::Ref(i)) && !self.funcs[f].escapes).collect();
                    if fs.is_empty() {
                        if let Some(w) = self.field_write() {
                            self.line(&w);
                        }
                        continue;
                    }
                    let f = *self.rng.pick(&fs);
                    let (fname, params) = (self.funcs[f].name.clone(), self.funcs[f].params.clone());
                    let mut given = false;
                    let args: Vec<String> = params
                        .iter()
                        .map(|&p| if p == Ty::Ref(i) && !given { given = true; format!("&mut {name}") } else { self.expr(p, 1, true) })
                        .collect();
                    let log = self.builtin("log_u64");
                    self.line(&format!("{log}({}{fname}({}) as u64, 0, 0, 0, 0);", self.call_prefix, args.join(", ")));
                }
                7 => {
                    if let Some(w) = self.field_write() {
                        self.line(&w);
                    }
                }
                _ => {
                    // A read may change a list (`pop`): of a `mut` value only.
                    let a = self.read_in(i, Ty::U64, 0).map(|r| r.replace("@B", &name)).filter(|r| m || !r.contains(".pop(")).unwrap_or(format!("S{i}::SIZE"));
                    let b = match self.vlocals.last().cloned() {
                        Some((o, j, om)) => self.read_in(j, Ty::U64, 0).map(|r| r.replace("@B", &o)).filter(|r| om || !r.contains(".pop(")).unwrap_or("7".into()),
                        None => "7".into(),
                    };
                    let log = self.builtin("log_u64");
                    self.line(&format!("{log}({a}, {b}, 0, 0, 0);"));
                }
            }
        }
        // Out to the heap, where later reads see it.
        let r = self.struct_ref(i);
        self.line(&format!("*({r}) = {name};"));
        self.vlocals.truncate(mark);
        self.pop_scope();
        self.indent -= 1;
        self.line("}");
    }
}

// -------------------------------------------------------------- comparison

/// Every case runs as the same program id, so the interpreter can be given
/// the same input as the VM.
const PROGRAM_ID: [u8; 32] = [7; 32];

struct VmRun {
    ok: bool,
    logs: Vec<String>,
    err: String,
    /// Solana keeps at most 10 KB of logs and then logs "Log truncated".
    truncated: bool,
}

fn run_vm(program: &[u8]) -> VmRun {
    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_from_array(PROGRAM_ID);
    svm.add_program(id, program).expect("the VM accepts the program");
    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), 1_000_000_000).unwrap();
    let ix = Instruction { program_id: id, accounts: vec![], data: vec![] };
    let msg = Message::new(&[ix], Some(&payer.pubkey()));
    let tx = Transaction::new(&[&payer], msg, svm.latest_blockhash());
    let (ok, logs, err) = match svm.send_transaction(tx) {
        Ok(meta) => (true, meta.logs, String::new()),
        // Past the log limit the runtime's "exceeded CUs" is dropped too;
        // the units used say it ran out.
        Err(failed) if failed.meta.compute_units_consumed >= 200_000 => (false, failed.meta.logs, "ComputationalBudgetExceeded".to_string()),
        Err(failed) => (false, failed.meta.logs, format!("{:?}", failed.err)),
    };
    // Past the limit the runtime drops each message that doesn't fit, but
    // keeps a later shorter one; compare only what came before.
    let cut = logs.iter().position(|l| l == "Log truncated");
    let truncated = cut.is_some();
    let logs = logs[..cut.unwrap_or(logs.len())].iter().filter_map(|l| l.strip_prefix("Program log: ").map(str::to_string)).collect();
    VmRun { ok, logs, err, truncated }
}

enum Verdict {
    /// Both agree; how the run ended.
    Same(Ending, Option<String>),
    /// The VM ran out of compute units, which the interpreter doesn't model.
    OutOfCompute,
    Differ(String),
}

#[derive(Clone, Copy)]
enum Ending {
    Success,
    Code,
    Abort,
}

/// The least work (`interp::Outcome::work`) the interpreter must do on a
/// run the VM stops for compute: its 200,000 units, over a generous
/// 16 units per step.
const OUT_OF_COMPUTE_WORK: u64 = 200_000 / 16;

fn check(src: &str) -> Verdict {
    let program = match rattlec::compile(src) {
        Ok(p) => p,
        Err(e) => return Verdict::Differ(format!("doesn't compile: {e}")),
    };
    let ast = rattlec::parse_program(src).unwrap();
    // The input of a call with no accounts and no instruction data.
    let mut input = vec![0u8; 16];
    input.extend_from_slice(&PROGRAM_ID);
    // The rent sysvar as the VM below has it.
    let want = interp::run(&ast, interp::Config { input, rent: (2575, 1.0), ..interp::Config::default() });
    let got = run_vm(&program);
    if got.logs.iter().any(|l| l.contains("exceeded CUs")) || got.err.contains("ComputationalBudgetExceeded") {
        if std::env::var("RATTLE_DIFF_SHOW_WORK").is_ok() {
            eprintln!("out of compute: interpreter work {}, {} logs, vm {} logs", want.work, want.logs.len(), got.logs.len());
        }
        // The VM ran out where the interpreter has no limit: what it did up
        // to then must still agree, and the interpreter must have done
        // enough to plausibly need the units.
        if !want.logs.starts_with(&got.logs) {
            return Verdict::Differ(format!("out of compute, after logs the interpreter didn't make:\n  interpreter {:#?}\n  vm {:#?}", want.logs, got.logs));
        }
        if want.work < OUT_OF_COMPUTE_WORK && !matches!(want.result, Err(Stop::StepLimit)) {
            return Verdict::Differ(format!("out of compute, though the interpreter did only {} units of work: {:?}", want.work, want.result));
        }
        return Verdict::OutOfCompute;
    }
    let outcome_ok = match &want.result {
        Ok(0) => got.ok,
        Ok(code) => !got.ok && got.err.contains(&format!("Custom({code})")),
        Err(Stop::Panic | Stop::Abort) => !got.ok && !got.err.contains("Custom("),
        Err(other) => return Verdict::Differ(format!("the interpreter stopped with {other:?}")),
    };
    // When the VM stopped keeping logs, what it kept must start the same.
    let logs_ok = if got.truncated { want.logs.starts_with(&got.logs) } else { want.logs == got.logs };
    if !outcome_ok || !logs_ok {
        return Verdict::Differ(format!(
            "interpreter: {:?}\n  logs {:#?}\nvm: ok={} err={}\n  logs {:#?}",
            want.result, want.logs, got.ok, got.err, got.logs
        ));
    }
    // For an abort, what stopped it: "attempt to add with overflow", ...
    let cause = match want.result {
        Err(Stop::Panic) => want.logs.last().and_then(|l| l.splitn(2, ": ").nth(1)).map(str::to_string),
        Err(_) => Some("abort".to_string()),
        Ok(_) => None,
    };
    let ending = match want.result {
        Ok(0) => Ending::Success,
        Ok(_) => Ending::Code,
        _ => Ending::Abort,
    };
    Verdict::Same(ending, cause)
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

#[test]
fn the_generator_is_deterministic() {
    assert_eq!(generate(7), generate(7));
    assert_ne!(generate(7), generate(8));
}

/// The generator reaches every construct it is meant to: within the first
/// few hundred programs, each of these appears.
#[test]
fn the_generator_covers_its_constructs() {
    let programs: Vec<String> = (0..3000).map(generate).collect();
    for needle in [
        "u128",
        "i128",
        ": i8 = ",
        "i16::MIN",
        "(-",
        ".abs()",
        ".unsigned_abs()",
        "(-1i",
        ".min(-1)",
        ": [i",
        "-> i32",
        "for k",
        "::MAX",
        "#[repr(C)]",
        "#[repr(C, packed)]",
        "::at(",
        "::SIZE",
        "::zeroed()",
        "(mut tp: (",
        "(tp: (",
        "    tp = (",
        "    return tp;",
        "let mut tup",
        "S0 { f0: ",
        "= *(S",
        "*(S0::at(",
        "(mut a: S0, n: u64, b: &mut S0) -> S0",
        "return *b;",
        "= v0(",
        "(&mut w",
        "} else { S",
        ": &mut S0,",
        "{ S1::at(",
        ": [u8;",
        "mod helpers {",
        "use super::*;",
        "use helpers::*;",
        "helpers::f0(",
        "pub fn f0(",
        "fn entrypoint(input: u64)",
        "load_u64(input + ",
        "load_u8(input + ",
        " + 4096);",
        "#[error]",
        "enum K1 {",
        "(match K",
        "(match {",
        " => ",
        " | ",
        "..=",
        " if ",
        "_ => ",
        ": K0 = K0::",
        "for k",
        ": [u16; ",
        ": [u128; ",
        ": [bool; ",
        "rent_minimum(",
        "sha256(",
        "    if n",
        "] = ",
        ") % ",
        "for _ in",
        "..=255 {",
        "..=127 {",
        "let mut arr",
        "-> (",
        "[tick(",
        "= tick(",
        "= (tick(",
        "let (",
        "return (",
        "in 0..arr",
        "for x",
        "] += ",
        ": [i64; ",
        ".unwrap_or(",
        "if let Some(x)",
        "::slice_at(",
        ": List<u",
        ": List<S0, ",
        ": [S0; ",
        ": S0,",
        ".push_zeroed()",
        ".swap_remove(",
        ".is_full()",
        ".contains(",
        ".pop()",
        ".get(",
        ".capacity()",
        // A value helper's lists, in its own copy.
        "{ a.f",
        // Generic functions: written and told arguments, types and consts.
        "gsel::<",
        "gsel(",
        "gmax::<",
        "gmax({ let g: ",
        "gpick::<S",
        "gpick(",
        "gswap::<",
        "gswap({ let g: ",
        "gsize::<S",
        "gcount::<",
        "gsel::<S",
    ] {
        assert!(programs.iter().any(|p| p.contains(needle)), "no generated program has `{needle}`");
    }
}

#[test]
fn compiled_programs_agree_with_the_interpreter() {
    let cases = env_u64("RATTLE_DIFF_CASES", 500);
    let first = env_u64("RATTLE_DIFF_SEED", 0);
    let threads = std::thread::available_parallelism().map(|n| n.get() as u64).unwrap_or(4).min(16);
    // [succeeded, returned a code, aborted, ran out of compute]
    type Causes = std::collections::BTreeMap<String, u64>;
    let results: Vec<([u64; 4], Causes, Vec<(u64, String, String)>)> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                s.spawn(move || {
                    let (mut counts, mut causes, mut failures) = ([0u64; 4], Causes::new(), Vec::new());
                    let mut seed = first + t;
                    while seed < first + cases {
                        let src = generate(seed);
                        match check(&src) {
                            Verdict::Same(ending, cause) => {
                                counts[ending as usize] += 1;
                                if let Some(c) = cause {
                                    *causes.entry(c).or_default() += 1;
                                }
                            }
                            Verdict::OutOfCompute => counts[3] += 1,
                            Verdict::Differ(why) => failures.push((seed, src, why)),
                        }
                        seed += threads;
                    }
                    (counts, causes, failures)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let total = |i: usize| -> u64 { results.iter().map(|r| r.0[i]).sum() };
    let out_of_cu = total(3);
    let failures: Vec<&(u64, String, String)> = results.iter().flat_map(|r| &r.2).collect();
    let mut causes = Causes::new();
    for (cause, n) in results.iter().flat_map(|r| &r.1) {
        *causes.entry(cause.clone()).or_default() += n;
    }
    println!(
        "{cases} cases from {first}: {} succeeded, {} returned a code, {} aborted, {out_of_cu} ran out of compute; {} differ",
        total(0),
        total(1),
        total(2),
        failures.len()
    );
    for (cause, n) in &causes {
        println!("  {n:>6}  {cause}");
    }
    if !failures.is_empty() {
        let dir = format!("{}/target/differential", env!("CARGO_MANIFEST_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        let mut report = String::new();
        for (i, (seed, src, why)) in failures.iter().take(50).enumerate() {
            std::fs::write(format!("{dir}/case-{seed}.rt"), src).unwrap();
            if i < 5 {
                let _ = writeln!(report, "case {seed} (target/differential/case-{seed}.rt): {why}\n");
            }
        }
        panic!("{} of {cases} cases differ; the first:\n\n{report}", failures.len());
    }
    assert!(out_of_cu * 20 <= cases, "too many cases ran out of compute units: {out_of_cu}");
}

/// One file, as `RATTLE_DIFF_FILE=path cargo test --test differential
/// one_file`: to reproduce a case, or to try a program by hand.
#[test]
fn one_file() {
    let Ok(path) = std::env::var("RATTLE_DIFF_FILE") else { return };
    let src = std::fs::read_to_string(&path).unwrap();
    if let Ok(program) = rattlec::compile(&src) {
        for line in run_vm(&program).logs {
            println!("  {line}");
        }
    }
    match check(&src) {
        Verdict::Same(_, cause) => println!("{path}: the same ({})", cause.unwrap_or_else(|| "returned".into())),
        Verdict::OutOfCompute => println!("{path}: out of compute"),
        Verdict::Differ(why) => panic!("{path}: {why}"),
    }
}

/// A run that fills the log and then runs out of compute is out of compute,
/// though the log limit drops the runtime's message saying so (case
/// 10145532 had been reported as a difference).
#[test]
fn out_of_compute_past_the_log_limit() {
    // Logs past Solana's 10 KB, then a loop that never ends in time (written
    // out, not a generator seed, which moves whenever the generator does).
    let chatty = "use sol::*;\nfn entrypoint() -> u64 {\n    let mut i: u64 = 0;\n    while i < 400 {\n        log_u64(i, i, i, i, i);\n        i += 1;\n    }\n    let mut s: u64 = 0;\n    while i < 100000000 {\n        s = s ^ i;\n        i += 1;\n    }\n    s & 1\n}\n";
    assert!(matches!(check(chatty), Verdict::OutOfCompute));
    // A tight loop runs out too, with little to log.
    let spin = "use sol::*;\nfn entrypoint() -> u64 {\n    let mut i: u64 = 0;\n    let mut s: u64 = 0;\n    while i < 10000000 {\n        s = s ^ i;\n        i += 1;\n    }\n    s & 1\n}\n";
    assert!(matches!(check(spin), Verdict::OutOfCompute));
}
