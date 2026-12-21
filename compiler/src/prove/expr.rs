//! Translate the resolved executable AST. User identifiers never become solver terms.

use super::{unsupported, Checked, Constants, Functions};
use crate::ast::{BinOp, Block, Expr, ExprKind, FnDef, Stmt, Type, UnOp};
use crate::error::Pos;

pub(super) fn sort(ty: Type, pos: Pos) -> Checked<&'static str> {
    match ty {
        Type::U64 | Type::U128 => Ok("Int"),
        Type::Bool => Ok("Bool"),
        _ => Err(unsupported(
            pos,
            format!("type `{}` (expected u64, u128 or bool)", ty.name()),
        )),
    }
}

pub(super) struct Model {
    pub term: String,
    pub calls: Vec<usize>,
    pub abort_guards: bool,
}

pub(super) fn model(f: &FnDef, constants: &Constants, functions: &Functions<'_>) -> Checked<Model> {
    let mut ctx = Context {
        names: Vec::new(),
        constants,
        functions,
        calls: Vec::new(),
        abort_guards: false,
    };
    for (i, p) in f.params.iter().enumerate() {
        sort(p.ty, p.pos)?;
        if p.name == "result"
            || p.name == "true"
            || p.name == "false"
            || ctx.names.iter().any(|(n, _, _)| *n == p.name)
        {
            return Err(unsupported(
                p.pos,
                format!("ambiguous parameter `{}`", p.name),
            ));
        }
        let constructor = if p.ty == Type::Bool {
            "boolResult"
        } else {
            "intResult"
        };
        ctx.names
            .push((&p.name, p.ty, format!("({constructor} x{i} true)")));
    }
    let (ty, term) = ctx.block(&f.body, Some(f.ret))?;
    if ty != f.ret {
        return Err(unsupported(f.pos, "result type"));
    }
    Ok(Model {
        term,
        calls: ctx.calls,
        abort_guards: ctx.abort_guards,
    })
}

struct Context<'a> {
    names: Vec<(&'a str, Type, String)>,
    constants: &'a Constants,
    functions: &'a Functions<'a>,
    calls: Vec<usize>,
    abort_guards: bool,
}

impl<'a> Context<'a> {
    // Like codegen, take a literal's width from either operand before the
    // outer context. Do not guess through shadowing bindings. A mismatch at
    // an operator, binding, call or return always rejects the proof.
    fn hint(&self, expr: &Expr) -> Option<Type> {
        use ExprKind::*;
        match &expr.kind {
            Int(_, ty) => *ty,
            Cast(_, ty) => Some(*ty),
            Path(p) if p.len() == 1 => self
                .names
                .iter()
                .rev()
                .find(|(name, _, _)| *name == p[0])
                .map(|(_, t, _)| *t)
                .or_else(|| self.constants.get(&p[0]).map(|c| c.1)),
            Path(p) => Type::assoc_const(p).map(|c| c.1),
            Call(p, _) if p.len() == 1 => self.functions.get(p[0].as_str()).map(|(_, f)| f.ret),
            Binary(op, a, b) if !op.is_comparison() => self.hint(a).or_else(|| self.hint(b)),
            Block(b) | If(_, b, _) if b.stmts.is_empty() => self.hint(b.tail.as_deref()?),
            _ => None,
        }
    }

    // The only effectful arm we model must be unreachable on every valid
    // input. Recognize the builtins by their resolved names, including
    // unqualified imports only when no user function shadows them.
    fn aborts(&self, block: &Block) -> bool {
        let builtin = |path: &[String], name: &str| match path {
            [n] => n == name && !self.functions.contains_key(name),
            [module, n] => module == "sol" && n == name,
            _ => false,
        };
        let Some((Stmt::Expr(last), before)) = block.stmts.split_last() else {
            return false;
        };
        block.tail.is_none()
            && matches!(&last.kind, ExprKind::Call(p, args) if builtin(p, "abort") && args.is_empty())
            && before.iter().all(|s| matches!(s, Stmt::Expr(Expr { kind: ExprKind::Call(p, args), .. })
                if builtin(p, "log") && matches!(args.as_slice(), [Expr { kind: ExprKind::Str(_), .. }])))
    }

    fn block(&mut self, block: &'a Block, expected: Option<Type>) -> Checked<(Type, String)> {
        let base = self.names.len();
        let mut bindings = Vec::new();
        for stmt in &block.stmts {
            let (name, mutable, ty, init, pos) = match stmt {
                Stmt::Let {
                    name,
                    mutable,
                    ty,
                    init,
                    pos,
                } => (name, mutable, ty, init, pos),
                Stmt::Expr(Expr {
                    kind: ExprKind::If(test, body, None),
                    ..
                }) if self.aborts(body) => {
                    self.abort_guards = true;
                    let (ty, cond) = self.term(test, Some(Type::Bool))?;
                    if ty != Type::Bool {
                        return Err(unsupported(test.pos, "abort condition"));
                    }
                    let local = format!("guard{}", bindings.len());
                    let valid = format!("(and (okBool {local}) (not (valBool {local})))");
                    bindings.push((local, cond, valid));
                    continue;
                }
                Stmt::Expr(e) => {
                    return Err(unsupported(
                        e.pos,
                        "statement (use an immutable let and a final expression)",
                    ))
                }
            };
            if *mutable {
                return Err(unsupported(*pos, "mutable local"));
            }
            let (inferred, term) = self.term(init, *ty)?;
            if ty.is_some_and(|t| t != inferred) {
                return Err(unsupported(*pos, "local type"));
            }
            let local = format!("v{}", self.names.len());
            let valid = format!("(ok{} {local})", sort(inferred, *pos)?);
            bindings.push((local.clone(), term, valid));
            self.names.push((name, inferred, local));
        }
        let tail = block
            .tail
            .as_deref()
            .ok_or_else(|| unsupported(block.pos, "block without a final expression"))?;
        let (ty, mut term) = self.term(tail, expected)?;
        let ret = sort(ty, tail.pos)?;
        self.names.truncate(base);
        for (name, init, valid) in bindings.into_iter().rev() {
            term = format!("(let (({name} {init})) (after{ret} {valid} {term}))");
        }
        Ok((ty, term))
    }

    fn term(&mut self, e: &'a Expr, expected: Option<Type>) -> Checked<(Type, String)> {
        use ExprKind::*;
        use Type::{Bool as B, U128 as W, U64 as N};
        let literal = |n: u128, ty: Type| (ty, format!("(intResult {n} true)"));
        match &e.kind {
            Int(n, suffix) => {
                let ty = suffix.or(expected.filter(|t| t.is_int())).unwrap_or(N);
                if !matches!(ty, N | W) || *n > ty.max() {
                    return Err(unsupported(e.pos, "integer literal width"));
                }
                Ok(literal(*n, ty))
            }
            Bool(value) => Ok((B, format!("(boolResult {value} true)"))),
            Path(path) => {
                if let [name] = path.as_slice() {
                    if let Some((_, ty, local)) =
                        self.names.iter().rev().find(|(n, _, _)| n == name)
                    {
                        return Ok((*ty, local.clone()));
                    }
                    if let Some(&(n, ty @ (N | W))) = self.constants.get(name) {
                        return Ok(literal(n, ty));
                    }
                }
                if let Some((n, ty @ (N | W))) = Type::assoc_const(path) {
                    return Ok(literal(n, ty));
                }
                Err(unsupported(e.pos, format!("name `{}`", path.join("::"))))
            }
            Unary(UnOp::Not, x) => {
                let (ty, a) = self.term(x, Some(B))?;
                if ty != B {
                    return Err(unsupported(e.pos, "bitwise negation"));
                }
                Ok((B, format!("(negate {a})")))
            }
            Cast(x, to @ (N | W)) => {
                // A cast cannot widen the arithmetic that precedes it.
                let (from, a) = self.term(x, None)?;
                match (from, to) {
                    (W, N) => Ok((N, format!("(low64 {a})"))),
                    (N | W, _) => Ok((*to, a)),
                    _ => Err(unsupported(e.pos, "cast from a non-integer")),
                }
            }
            Binary(op, lhs, rhs) => {
                let operand = self
                    .hint(lhs)
                    .or_else(|| self.hint(rhs))
                    .or(if op.is_comparison() { None } else { expected });
                let (ty, a) = self.term(lhs, operand)?;
                let (other, b) = self.term(rhs, Some(ty))?;
                if ty != other {
                    return Err(unsupported(e.pos, "mixed operand types"));
                }
                use BinOp::*;
                let result = match (ty, op) {
                    (N | W, Add | Sub | Mul | Div | Rem) => {
                        let operation = match op {
                            Add => "addInt",
                            Sub => "subInt",
                            Mul => "mulInt",
                            Div => "divInt",
                            Rem => "remInt",
                            _ => unreachable!(),
                        };
                        (ty, format!("({operation} {a} {b} {})", ty.max()))
                    }
                    (B, And) => (B, format!("(chooseBool {a} {b} (boolResult false true))")),
                    (B, Or) => (B, format!("(chooseBool {a} (boolResult true true) {b})")),
                    (_, Eq | Ne) | (N | W, Lt | Le | Gt | Ge) => {
                        let relation = match op {
                            Eq => "=",
                            Ne => "distinct",
                            Lt => "<",
                            Le => "<=",
                            Gt => ">",
                            Ge => ">=",
                            _ => unreachable!(),
                        };
                        let ty = sort(ty, e.pos)?;
                        (
                            B,
                            format!(
                                "(let ((left {a}) (right {b})) (boolResult \
                            ({relation} (val{ty} left) (val{ty} right)) \
                            (and (ok{ty} left) (ok{ty} right))))"
                            ),
                        )
                    }
                    _ => return Err(unsupported(e.pos, "binary operator")),
                };
                Ok(result)
            }
            If(c, yes, Some(no)) => {
                let (ct, cond) = self.term(c, Some(B))?;
                let (yt, left) = self.block(yes, expected)?;
                let (nt, right) = self.term(no, Some(yt))?;
                if ct != B || yt != nt {
                    return Err(unsupported(e.pos, "conditional types"));
                }
                Ok((
                    yt,
                    format!("(choose{} {cond} {left} {right})", sort(yt, e.pos)?),
                ))
            }
            Block(b) => self.block(b, expected),
            Call(path, args) => {
                // The resolver gives user functions one fully qualified segment.
                let callee = match path.as_slice() {
                    [name] => self.functions.get(name.as_str()),
                    _ => None,
                };
                let Some(&(i, f)) = callee else {
                    return Err(unsupported(
                        e.pos,
                        format!(
                            "call to `{}` (only pure Rattle functions can be called)",
                            path.join("::")
                        ),
                    ));
                };
                if args.len() != f.params.len() {
                    return Err(unsupported(e.pos, "call arity"));
                }
                let mut values = Vec::new();
                for (arg, p) in args.iter().zip(&f.params) {
                    let (ty, value) = self.term(arg, Some(p.ty))?;
                    if ty != p.ty {
                        return Err(unsupported(arg.pos, "argument type"));
                    }
                    values.push(value);
                }
                self.calls.push(i);
                Ok((f.ret, super::apply(&format!("call{i}"), &values)))
            }
            _ => Err(unsupported(
                e.pos,
                "expression outside the pure u64, u128 and bool subset",
            )),
        }
    }
}
