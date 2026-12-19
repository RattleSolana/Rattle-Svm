//! Generic functions, made concrete: each generic function is a template,
//! and each set of generic arguments a program uses it with becomes a
//! function of its own, named for them (`largest<u64>`), whose body is the
//! template's with the arguments in place of the parameters. The code
//! generator and the interpreter see only those functions, so the
//! operations a body does are checked for each type it is used with: there
//! are no traits. This runs after modules are resolved, on the whole
//! program.

use crate::ast::*;
use crate::error::{Error, Pos};
use std::collections::HashMap;

/// The most instances of one generic function.
pub const MAX_INSTANCES: usize = 64;
/// How deep instances may make others (a generic function calling one).
pub const MAX_DEPTH: u32 = 8;

/// A generic argument, once known.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Arg {
    Ty(Type),
    Const(u128),
}

impl Arg {
    fn text(self) -> String {
        match self {
            Arg::Ty(Type::Val(s, _)) => s.to_string(),
            Arg::Ty(t) => t.name().to_string(),
            Arg::Const(n) => n.to_string(),
        }
    }
}

/// Makes every generic function's instances, and points each call at its
/// instance; the templates themselves are dropped.
pub fn expand(program: &mut Program) -> Result<(), Error> {
    let mut templates: HashMap<String, FnDef> = HashMap::new();
    let mut items = Vec::new();
    for item in std::mem::take(&mut program.items) {
        match item {
            Item::Fn(f) if !f.generics.is_empty() => {
                templates.insert(f.name.clone(), f);
            }
            other => items.push(other),
        }
    }
    program.items = items;
    let consts = crate::codegen::const_values(program)?;
    let mut m = Mono { templates, consts, sigs: HashMap::new(), structs: HashMap::new(), made: HashMap::new(), count: HashMap::new(), new: Vec::new() };
    for item in &program.items {
        match item {
            Item::Fn(f) => {
                m.sigs.insert(f.name.clone(), (f.params.iter().map(|p| p.ty).collect(), f.ret));
            }
            Item::Struct(s) => {
                m.structs.insert(s.name.clone(), s.fields.iter().map(|f| (f.name.clone(), f.ty)).collect());
            }
            _ => {}
        }
    }
    // The functions there are, then the instances they make, and theirs.
    let mut errors = Vec::new();
    for item in &mut program.items {
        if let Item::Fn(f) = item {
            if let Err(e) = m.function(f, 0) {
                errors.push(e);
            }
        }
    }
    let mut done = 0;
    while done < m.new.len() && errors.is_empty() {
        let (mut f, depth) = m.new[done].clone();
        if let Err(e) = m.function(&mut f, depth) {
            errors.push(e);
        }
        m.new[done].0 = f;
        done += 1;
    }
    if let Some(e) = Error::several(errors) {
        return Err(e);
    }
    program.items.extend(m.new.into_iter().map(|(f, _)| Item::Fn(f)));
    Ok(())
}

struct Mono {
    templates: HashMap<String, FnDef>,
    consts: HashMap<String, (u128, Type)>,
    /// Each function's parameter types and return type.
    sigs: HashMap<String, (Vec<Type>, Type)>,
    /// Each struct's fields' types.
    structs: HashMap<String, Vec<(String, FieldTy)>>,
    /// Instances made: by name.
    made: HashMap<String, ()>,
    /// How many each template has.
    count: HashMap<String, usize>,
    /// The instances, in the order made, with their depth.
    new: Vec<(FnDef, u32)>,
}

/// The types of the variables in scope while walking a body, and the
/// lengths of local arrays.
#[derive(Clone)]
struct Env {
    scopes: Vec<HashMap<String, (Type, Option<u64>)>>,
}

impl Env {
    fn get(&self, name: &str) -> Option<(Type, Option<u64>)> {
        self.scopes.iter().rev().find_map(|s| s.get(name).copied())
    }
    fn set(&mut self, name: &str, t: Option<Type>, len: Option<u64>) {
        let s = self.scopes.last_mut().unwrap();
        match t {
            Some(t) => {
                s.insert(name.to_string(), (t, len));
            }
            // Unknown: hides an outer one of the same name.
            None => {
                s.insert(name.to_string(), (Type::Unit, None));
            }
        }
    }
}

impl Mono {
    fn function(&mut self, f: &mut FnDef, depth: u32) -> Result<(), Error> {
        let mut env = Env { scopes: vec![HashMap::new()] };
        for p in &f.params {
            env.set(&p.name, Some(p.ty), None);
        }
        let origin = f.origin.clone();
        self.block(&mut f.body, &mut env, depth).map_err(|mut e| {
            if let Some((t, at)) = &origin {
                let ctx = format!("in `{}`, the instance of `{t}` made for the call at line {}", f.name, at.line);
                e.help = Some(match e.help.take() {
                    Some(h) => format!("{h}; {ctx}"),
                    None => ctx,
                });
            }
            e
        })
    }

    fn block(&mut self, b: &mut Block, env: &mut Env, depth: u32) -> Result<(), Error> {
        env.scopes.push(HashMap::new());
        for s in &mut b.stmts {
            match s {
                Stmt::Let { name, ty, init, .. } => {
                    self.expr(init, env, depth)?;
                    let (t, len) = self.let_type(*ty, init, env);
                    let name = name.clone();
                    env.set(&name, t, len);
                }
                Stmt::Expr(e) => self.expr(e, env, depth)?,
            }
        }
        if let Some(t) = &mut b.tail {
            self.expr(t, env, depth)?;
        }
        env.scopes.pop();
        Ok(())
    }

    /// What `let` gives its variable: its type, where this pass can tell,
    /// and its length if it is an array.
    fn let_type(&self, ty: Option<Type>, init: &Expr, env: &Env) -> (Option<Type>, Option<u64>) {
        let len = match &init.kind {
            ExprKind::Array(v) => Some(v.len() as u64),
            ExprKind::Repeat(_, n) => self.number(n),
            _ => None,
        };
        let t = match (ty, &init.kind) {
            (Some(t), _) => Some(t),
            // An array: its elements' type, `u64` if no element says (as
            // the code generator reads it).
            (None, ExprKind::Array(v)) => Some(v.iter().find_map(|x| self.type_of(x, env)).unwrap_or(Type::U64)),
            (None, ExprKind::Repeat(x, _)) => Some(self.type_of(x, env).unwrap_or(Type::U64)),
            (None, _) => self.type_of(init, env),
        };
        (t, len)
    }

    fn expr(&mut self, e: &mut Expr, env: &mut Env, depth: u32) -> Result<(), Error> {
        let pos = e.pos;
        match &mut e.kind {
            ExprKind::Int(..) | ExprKind::Bool(_) | ExprKind::Str(_) | ExprKind::Break | ExprKind::Continue | ExprKind::Path(_) => {}
            ExprKind::Call(p, args) => {
                for a in args.iter_mut() {
                    self.expr(a, env, depth)?;
                }
                if p.len() == 1 && self.templates.contains_key(&p[0]) {
                    let name = self.instance(&p[0], &[], args, env, depth, pos)?;
                    *p = vec![name];
                }
            }
            ExprKind::Generic(p, gargs, args) => {
                for a in args.iter_mut() {
                    self.expr(a, env, depth)?;
                }
                let name = p.join("::");
                if !self.templates.contains_key(&name) {
                    return Err(Error::at(pos, format!("`{name}` isn't a generic function")).help(format!("call it without `::<..>`: `{name}(..)`")));
                }
                let given = gargs.clone();
                let inst = self.instance(&name, &given, args, env, depth, pos)?;
                e.kind = ExprKind::Call(vec![inst], std::mem::take(args));
            }
            ExprKind::Unary(_, x) | ExprKind::Field(x, _) | ExprKind::Cast(x, _) => self.expr(x, env, depth)?,
            ExprKind::Array(v) | ExprKind::Tuple(v) => {
                for a in v {
                    self.expr(a, env, depth)?;
                }
            }
            ExprKind::StructLit(_, fields) => {
                for (_, a) in fields {
                    self.expr(a, env, depth)?;
                }
            }
            ExprKind::Repeat(a, b) | ExprKind::Binary(_, a, b) | ExprKind::Assign(a, _, b) | ExprKind::Index(a, b) => {
                self.expr(a, env, depth)?;
                self.expr(b, env, depth)?;
            }
            ExprKind::MethodCall(r, _, args) => {
                self.expr(r, env, depth)?;
                for a in args {
                    self.expr(a, env, depth)?;
                }
            }
            ExprKind::If(c, then, other) => {
                self.expr(c, env, depth)?;
                self.block(then, env, depth)?;
                if let Some(o) = other {
                    self.expr(o, env, depth)?;
                }
            }
            ExprKind::While(c, body) => {
                self.expr(c, env, depth)?;
                self.block(body, env, depth)?;
            }
            ExprKind::Loop(body) | ExprKind::Block(body) => self.block(body, env, depth)?,
            ExprKind::Return(v) => {
                if let Some(v) = v {
                    self.expr(v, env, depth)?;
                }
            }
        }
        Ok(())
    }

    /// A number a const argument is: a literal, a `const`, or arithmetic
    /// on them (`{ N + 1 }` in an instance, where `N` is now a number).
    fn number(&self, e: &Expr) -> Option<u64> {
        match &e.kind {
            ExprKind::Int(v, _) => u64::try_from(*v).ok(),
            ExprKind::Path(p) if p.len() == 1 => self.consts.get(&p[0]).and_then(|c| u64::try_from(c.0).ok()),
            ExprKind::Block(b) if b.stmts.is_empty() => self.number(b.tail.as_ref()?),
            ExprKind::Binary(op, a, b) => {
                let (a, b) = (self.number(a)?, self.number(b)?);
                match op {
                    BinOp::Add => a.checked_add(b),
                    BinOp::Sub => a.checked_sub(b),
                    BinOp::Mul => a.checked_mul(b),
                    BinOp::Div => a.checked_div(b),
                    BinOp::Rem => a.checked_rem(b),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The instance of template `name` a call with `args` (and the generic
    /// arguments `given`, if written) uses, made if new; its name.
    fn instance(&mut self, name: &str, given: &[GenericArg], args: &[Expr], env: &Env, depth: u32, pos: Pos) -> Result<String, Error> {
        let t = self.templates[name].clone();
        let n = t.generics.len();
        let mut bound: Vec<Option<Arg>> = vec![None; n];
        if !given.is_empty() {
            if given.len() != n {
                return Err(Error::at(pos, format!("`{name}` takes {n} generic argument{}, given {}", if n == 1 { "" } else { "s" }, given.len())));
            }
            for (k, g) in given.iter().enumerate() {
                bound[k] = Some(match (g, t.consts[k]) {
                    (GenericArg::Type(ty), false) => Arg::Ty(*ty),
                    (GenericArg::Const(e), true) => Arg::Const(self.number(e).ok_or_else(|| {
                        Error::at(e.pos, format!("`{}` must be a number known when compiling", t.generics[k]))
                    })? as u128),
                    (GenericArg::Type(ty), true) => {
                        return Err(Error::at(pos, format!("`{}` is a `const` parameter, given the type `{}`", t.generics[k], Arg::Ty(*ty).text())));
                    }
                    (GenericArg::Const(_), false) => {
                        return Err(Error::at(pos, format!("`{}` is a type parameter, given a number", t.generics[k])));
                    }
                });
            }
        } else {
            if args.len() != t.params.len() {
                return Err(Error::at(pos, format!("`{name}` takes {} argument{}, given {}", t.params.len(), if t.params.len() == 1 { "" } else { "s" }, args.len())));
            }
            // From the arguments' types, where a parameter's type is `T`,
            // `&T`, `&[T]`, an `Option` or a tuple of them.
            let mut literal = vec![false; n];
            for (p, a) in t.params.iter().zip(args) {
                match self.type_of(a, env) {
                    Some(at) => self.unify(&t, p.ty, at, &mut bound, a.pos)?,
                    None => {
                        if let (Type::Val(g, _), ExprKind::Int(_, None)) = (p.ty, &a.kind) {
                            if let Some(k) = t.generics.iter().position(|x| x == g) {
                                literal[k] = true;
                            }
                        }
                    }
                }
            }
            // A number with no suffix: a `u64`, the machine word.
            for k in 0..n {
                if bound[k].is_none() && literal[k] {
                    bound[k] = Some(Arg::Ty(Type::U64));
                }
            }
            if let Some(k) = bound.iter().position(Option::is_none) {
                let written: Vec<&str> = t.generics.iter().map(String::as_str).collect();
                return Err(Error::at(pos, format!("can't tell what `{}` is in this call of `{name}`", t.generics[k]))
                    .help(format!("write it: `{name}::<{}>(..)`", written.join(", "))));
            }
        }
        let bound: Vec<Arg> = bound.into_iter().map(Option::unwrap).collect();
        let inst = format!("{name}<{}>", bound.iter().map(|a| a.text()).collect::<Vec<_>>().join(", "));
        if !self.made.contains_key(&inst) {
            if depth >= MAX_DEPTH {
                return Err(Error::at(pos, format!("`{inst}` would be the {}th generic function made to make another", depth + 1))
                    .help(format!("generic functions can make each other {MAX_DEPTH} deep: does one call itself with a bigger type?")));
            }
            let c = self.count.entry(name.to_string()).or_insert(0);
            *c += 1;
            if *c > MAX_INSTANCES {
                return Err(Error::at(pos, format!("`{name}` is used with more than {MAX_INSTANCES} sets of generic arguments")));
            }
            self.made.insert(inst.clone(), ());
            let f = self.substitute(&t, &bound, &inst, pos)?;
            self.sigs.insert(inst.clone(), (f.params.iter().map(|p| p.ty).collect(), f.ret));
            self.new.push((f, depth + 1));
        }
        Ok(inst)
    }

    /// Binds the generic parameters a parameter's type `p` names from an
    /// argument's type `a`.
    fn unify(&self, t: &FnDef, p: Type, a: Type, bound: &mut [Option<Arg>], pos: Pos) -> Result<(), Error> {
        let k_of = |g: &str| t.generics.iter().position(|x| x == g).filter(|&k| !t.consts[k]);
        let mut bind = |k: usize, v: Type| -> Result<(), Error> {
            let v = Arg::Ty(v);
            match bound[k] {
                Some(old) if old != v => Err(Error::at(pos, format!("`{}` is `{}` here, but `{}` before", t.generics[k], v.text(), old.text()))),
                _ => {
                    bound[k] = Some(v);
                    Ok(())
                }
            }
        };
        match (p, a) {
            (Type::Val(g, _), a) if k_of(g).is_some() => {
                let k = k_of(g).unwrap();
                match a {
                    Type::Val(s, _) => bind(k, Type::Val(s, false)),
                    a if a.is_int() || matches!(a, Type::Bool | Type::Tuple(_) | Type::Option(_)) => bind(k, a),
                    _ => Ok(()),
                }
            }
            (Type::Struct(g, _), Type::Struct(s, _) | Type::Val(s, _)) if k_of(g).is_some() => bind(k_of(g).unwrap(), Type::Val(s, false)),
            (Type::Slice(Type::Struct(g, _)), a) if k_of(g).is_some() => {
                let k = k_of(g).unwrap();
                match a {
                    Type::Bytes => bind(k, Type::U8),
                    Type::Slice(Type::Struct(s, _)) => bind(k, Type::Val(s, false)),
                    Type::Slice(e) if e.is_int() || *e == Type::Bool => bind(k, *e),
                    _ => Ok(()),
                }
            }
            (Type::Option(p), Type::Option(a)) => self.unify(t, *p, *a, bound, pos),
            (Type::Tuple(ps), Type::Tuple(as_)) if ps.len() == as_.len() => {
                for (p, a) in ps.iter().zip(as_.iter()) {
                    self.unify(t, *p, *a, bound, pos)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// The template `t` with `bound` in place of its parameters.
    fn substitute(&self, t: &FnDef, bound: &[Arg], inst: &str, pos: Pos) -> Result<FnDef, Error> {
        let s = Subst { names: &t.generics, bound, pos };
        let mut f = t.clone();
        f.name = inst.to_string();
        f.generics = Vec::new();
        f.consts = Vec::new();
        f.origin = Some((t.name.clone(), pos));
        for p in &mut f.params {
            p.ty = s.ty(p.ty, p.pos)?;
        }
        f.ret = s.ty(f.ret, f.pos)?;
        s.block(&mut f.body)?;
        Ok(f)
    }

    /// The type of an expression, where this pass can tell; `None` where it
    /// can't (an unsuffixed number, among others).
    fn type_of(&self, e: &Expr, env: &Env) -> Option<Type> {
        let t = match &e.kind {
            ExprKind::Int(_, t) => *t,
            ExprKind::Bool(_) => Some(Type::Bool),
            ExprKind::Str(_) => Some(Type::Str),
            ExprKind::Path(p) if p.len() == 1 => match env.get(&p[0]) {
                Some((Type::Unit, _)) => None,
                // A local array, read (`&a` is `a`): a slice of it.
                Some((t, Some(_))) => Some(Type::slice(t)),
                Some((t, None)) => Some(t),
                None => self.consts.get(&p[0]).map(|c| c.1),
            },
            ExprKind::Path(p) if p.len() == 2 && self.structs.contains_key(&p[0]) => Some(Type::U64),
            ExprKind::Path(p) => Type::assoc_const(p).map(|c| c.1),
            ExprKind::Unary(UnOp::Ref(m), x) => match self.type_of(x, env)? {
                Type::Val(s, _) => Some(Type::struct_ref(s, *m)),
                t => Some(t),
            },
            ExprKind::Unary(UnOp::Deref, x) => match self.type_of(x, env)? {
                Type::Struct(s, _) => Some(Type::Val(s, false)),
                _ => None,
            },
            ExprKind::Unary(UnOp::Not, x) | ExprKind::Unary(UnOp::Neg, x) => self.type_of(x, env),
            ExprKind::Binary(op, a, b) => match op {
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::And | BinOp::Or => Some(Type::Bool),
                BinOp::Shl | BinOp::Shr => self.type_of(a, env),
                _ => self.type_of(a, env).or_else(|| self.type_of(b, env)),
            },
            ExprKind::Cast(_, t) => Some(*t),
            ExprKind::Call(p, args) => {
                let last = p.last().map(String::as_str).unwrap_or("");
                if p.len() == 1 && p[0] == "Some" {
                    args.first().and_then(|a| self.type_of(a, env)).map(Type::option)
                } else if p.len() == 1 {
                    match self.sigs.get(&p[0]) {
                        Some((_, ret)) => Some(match ret {
                            Type::Val(s, _) => Type::Val(s, false),
                            t => *t,
                        }),
                        None => match last {
                            "load_u8" => Some(Type::U8),
                            "load_u16" => Some(Type::U16),
                            "load_u32" => Some(Type::U32),
                            "load_u64" | "slot" => Some(Type::U64),
                            "load_u128" => Some(Type::U128),
                            _ => None,
                        },
                    }
                } else if p.len() == 2 && self.structs.contains_key(&p[0]) {
                    let s: &'static str = Box::leak(p[0].clone().into_boxed_str());
                    match last {
                        "at" => Some(Type::struct_ref(s, true)),
                        "zeroed" => Some(Type::Val(s, false)),
                        "slice_at" => Some(Type::slice(Type::struct_ref(s, true))),
                        _ => None,
                    }
                } else if p.len() == 2 && last == "slice_at" {
                    match Type::from_name(&p[0]) {
                        Some(Type::U8) => Some(Type::Bytes),
                        Some(t) => Some(Type::slice(t)),
                        None => None,
                    }
                } else if p.len() == 2 && p[0] == "sol" {
                    self.type_of(&Expr { kind: ExprKind::Call(vec![p[1].clone()], args.clone()), pos: e.pos }, env)
                } else {
                    None
                }
            }
            ExprKind::MethodCall(r, m, _) => match m.as_str() {
                "len" | "capacity" => Some(Type::U64),
                "is_some" | "is_none" | "is_empty" | "is_full" | "contains" => Some(Type::Bool),
                "unwrap" | "expect" | "unwrap_or" => match self.type_of(r, env)? {
                    Type::Option(t) => Some(*t),
                    _ => None,
                },
                _ => None,
            },
            ExprKind::Field(b, name) => match self.type_of(b, env)? {
                Type::Tuple(ts) => name.parse::<usize>().ok().and_then(|i| ts.get(i).copied()),
                Type::Struct(s, _) | Type::Val(s, _) => {
                    let (_, ft) = self.structs.get(s)?.iter().find(|f| f.0 == *name)?;
                    match *ft {
                        FieldTy::Scalar(t) => Some(t),
                        FieldTy::Embed(t, ..) => Some(t),
                        FieldTy::Bytes(_) => Some(Type::Bytes),
                        FieldTy::Array(t, _) => Some(if t == Type::U8 { Type::Bytes } else { Type::slice(t) }),
                        FieldTy::Keys(_) => Some(Type::Slice(&Type::Bytes)),
                        FieldTy::Structs(t, ..) => Some(Type::slice(t)),
                        FieldTy::List(..) => None,
                    }
                }
                _ => None,
            },
            ExprKind::Index(b, _) => match self.type_of(b, env)? {
                Type::Bytes => Some(Type::U8),
                Type::Slice(t) => Some(*t),
                _ => None,
            },
            ExprKind::Tuple(v) => {
                let ts: Option<Vec<Type>> = v.iter().map(|x| self.type_of(x, env)).collect();
                Some(Type::tuple(ts?))
            }
            ExprKind::StructLit(name, _) => Some(Type::Val(Box::leak(name.clone().into_boxed_str()), false)),
            ExprKind::If(_, then, other) => then
                .tail
                .as_ref()
                .and_then(|t| self.type_of(t, env))
                .or_else(|| other.as_ref().and_then(|o| self.type_of(o, env))),
            // Its tail, with its own `let`s in scope.
            ExprKind::Block(b) if b.stmts.is_empty() => b.tail.as_ref().and_then(|t| self.type_of(t, env)),
            ExprKind::Block(b) => {
                let mut inner = env.clone();
                inner.scopes.push(HashMap::new());
                for s in &b.stmts {
                    if let Stmt::Let { name, ty, init, .. } = s {
                        let (t, len) = self.let_type(*ty, init, &inner);
                        inner.set(name, t, len);
                    }
                }
                b.tail.as_ref().and_then(|t| self.type_of(t, &inner))
            }
            _ => None,
        };
        t.filter(|t| *t != Type::Unit)
    }
}

/// Puts generic arguments in place of their parameters.
struct Subst<'a> {
    names: &'a [String],
    bound: &'a [Arg],
    pos: Pos,
}

impl Subst<'_> {
    fn get(&self, name: &str) -> Option<Arg> {
        self.names.iter().position(|n| n == name).map(|k| self.bound[k])
    }

    fn ty(&self, t: Type, pos: Pos) -> Result<Type, Error> {
        Ok(match t {
            Type::Val(g, m) => match self.get(g) {
                Some(Arg::Ty(Type::Val(s, _))) => Type::Val(s, m),
                Some(Arg::Ty(t)) => t,
                Some(Arg::Const(_)) => return Err(Error::at(pos, format!("`{g}` is a number, not a type"))),
                None => t,
            },
            Type::Struct(g, m) => match self.get(g) {
                Some(Arg::Ty(Type::Val(s, _))) => Type::struct_ref(s, m),
                Some(Arg::Ty(t)) => {
                    return Err(Error::at(pos, format!("`&{g}` with `{g}` a `{}`: a reference is to a struct", t.name()))
                        .help(format!("take the `{}` itself, `{g}`", t.name())));
                }
                Some(Arg::Const(_)) => return Err(Error::at(pos, format!("`{g}` is a number, not a type"))),
                None => t,
            },
            Type::Slice(Type::Struct(g, m)) => match self.get(g) {
                Some(Arg::Ty(Type::Val(s, _))) => Type::slice(Type::struct_ref(s, *m)),
                Some(Arg::Ty(Type::U8)) => Type::Bytes,
                Some(Arg::Ty(t)) => Type::slice(t),
                Some(Arg::Const(_)) => return Err(Error::at(pos, format!("`{g}` is a number, not a type"))),
                None => t,
            },
            Type::Option(inner) => Type::option(self.ty(*inner, pos)?),
            Type::Tuple(ts) => {
                let t = Type::tuple(ts.iter().map(|t| self.ty(*t, pos)).collect::<Result<_, _>>()?);
                if !Type::tuple_ok(t) {
                    return Err(Error::at(pos, format!("`{}`: a tuple holds integers, `bool`s and struct references, at most 4 words (a 128-bit integer takes 2)", t.name())));
                }
                t
            }
            t => t,
        })
    }

    fn block(&self, b: &mut Block) -> Result<(), Error> {
        for s in &mut b.stmts {
            match s {
                Stmt::Let { ty, init, pos, .. } => {
                    if let Some(t) = ty {
                        *t = self.ty(*t, *pos)?;
                    }
                    self.expr(init)?;
                }
                Stmt::Expr(e) => self.expr(e)?,
            }
        }
        if let Some(t) = &mut b.tail {
            self.expr(t)?;
        }
        Ok(())
    }

    /// `T`'s name in a path: a struct's, or an integer type's.
    fn path_head(&self, g: &str, pos: Pos) -> Result<Option<String>, Error> {
        Ok(match self.get(g) {
            Some(Arg::Ty(Type::Val(s, _))) => Some(s.to_string()),
            Some(Arg::Ty(t)) => Some(t.name().to_string()),
            Some(Arg::Const(_)) => return Err(Error::at(pos, format!("`{g}` is a number, not a type"))),
            None => None,
        })
    }

    fn expr(&self, e: &mut Expr) -> Result<(), Error> {
        let pos = e.pos;
        match &mut e.kind {
            ExprKind::Path(p) if p.len() == 1 => {
                if let Some(Arg::Const(n)) = self.get(&p[0]) {
                    e.kind = ExprKind::Int(n, Some(Type::U64));
                }
            }
            ExprKind::Path(p) if p.len() == 2 => {
                if let Some(Arg::Ty(t)) = self.get(&p[0]) {
                    // `T::SIZE` for an integer or `bool`: its width in bytes.
                    if p[1] == "SIZE" && (t.is_int() || t == Type::Bool) {
                        e.kind = ExprKind::Int(if t == Type::Bool { 1 } else { t.bits() as u128 / 8 }, Some(Type::U64));
                        return Ok(());
                    }
                }
                if let Some(h) = self.path_head(&p[0], pos)? {
                    p[0] = h;
                }
            }
            ExprKind::Int(..) | ExprKind::Bool(_) | ExprKind::Str(_) | ExprKind::Break | ExprKind::Continue | ExprKind::Path(_) => {}
            ExprKind::Call(p, args) => {
                if p.len() == 2 {
                    if let Some(h) = self.path_head(&p[0], pos)? {
                        p[0] = h;
                    }
                }
                for a in args {
                    self.expr(a)?;
                }
            }
            ExprKind::Generic(_, gargs, args) => {
                for g in gargs.iter_mut() {
                    let as_const = match g {
                        GenericArg::Type(Type::Val(n, _)) => match self.get(n) {
                            Some(Arg::Const(v)) => Some(v),
                            _ => None,
                        },
                        _ => None,
                    };
                    match (as_const, g) {
                        (Some(v), g) => *g = GenericArg::Const(Expr { kind: ExprKind::Int(v, Some(Type::U64)), pos }),
                        (None, GenericArg::Type(t)) => *t = self.ty(*t, self.pos)?,
                        (None, GenericArg::Const(c)) => self.expr(c)?,
                    }
                }
                for a in args {
                    self.expr(a)?;
                }
            }
            ExprKind::Cast(x, t) => {
                self.expr(x)?;
                *t = self.ty(*t, pos)?;
            }
            ExprKind::Unary(_, x) | ExprKind::Field(x, _) => self.expr(x)?,
            ExprKind::Array(v) | ExprKind::Tuple(v) => {
                for a in v {
                    self.expr(a)?;
                }
            }
            ExprKind::StructLit(name, fields) => {
                if let Some(Arg::Ty(Type::Val(s, _))) = self.get(name) {
                    *name = s.to_string();
                }
                for (_, a) in fields {
                    self.expr(a)?;
                }
            }
            ExprKind::Repeat(a, b) | ExprKind::Binary(_, a, b) | ExprKind::Assign(a, _, b) | ExprKind::Index(a, b) => {
                self.expr(a)?;
                self.expr(b)?;
            }
            ExprKind::MethodCall(r, _, args) => {
                self.expr(r)?;
                for a in args {
                    self.expr(a)?;
                }
            }
            ExprKind::If(c, then, other) => {
                self.expr(c)?;
                self.block(then)?;
                if let Some(o) = other {
                    self.expr(o)?;
                }
            }
            ExprKind::While(c, body) => {
                self.expr(c)?;
                self.block(body)?;
            }
            ExprKind::Loop(body) | ExprKind::Block(body) => self.block(body)?,
            ExprKind::Return(v) => {
                if let Some(v) = v {
                    self.expr(v)?;
                }
            }
        }
        Ok(())
    }
}
