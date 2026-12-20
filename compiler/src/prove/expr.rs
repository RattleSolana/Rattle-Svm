//! Translate the resolved executable AST. User identifiers never become solver terms.

use super::{unsupported, Checked, Constants, Functions};
use crate::ast::{BinOp, Block, Expr, ExprKind, FnDef, Stmt, Type, UnOp};
use crate::error::Pos;

pub(super) fn sort(ty: Type, pos: Pos) -> Checked<&'static str> {
    match ty {
        Type::U64 => Ok("Int"),
        Type::Bool => Ok("Bool"),
        _ => Err(unsupported(
            pos,
            format!("type `{}` (expected u64 or bool)", ty.name()),
        )),
    }
}

pub(super) struct Model {
    pub term: String,
    pub calls: Vec<usize>,
}

pub(super) fn model(f: &FnDef, constants: &Constants, functions: &Functions<'_>) -> Checked<Model> {
    let mut ctx = Context {
        names: Vec::new(),
        constants,
        functions,
        calls: Vec::new(),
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
    let (ty, term) = ctx.block(&f.body)?;
    if ty != f.ret {
        return Err(unsupported(f.pos, "result type"));
    }
    Ok(Model {
        term,
        calls: ctx.calls,
    })
}

struct Context<'a> {
    names: Vec<(&'a str, Type, String)>,
    constants: &'a Constants,
    functions: &'a Functions<'a>,
    calls: Vec<usize>,
}

impl<'a> Context<'a> {
    fn block(&mut self, block: &'a Block) -> Checked<(Type, String)> {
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
            let (inferred, term) = self.term(init)?;
            if ty.is_some_and(|t| t != inferred) {
                return Err(unsupported(*pos, "local type"));
            }
            let local = format!("v{}", self.names.len());
            bindings.push((local.clone(), term, sort(inferred, *pos)?));
            self.names.push((name, inferred, local));
        }
        let tail = block
            .tail
            .as_deref()
            .ok_or_else(|| unsupported(block.pos, "block without a final expression"))?;
        let (ty, mut term) = self.term(tail)?;
        let ret = sort(ty, tail.pos)?;
        self.names.truncate(base);
        for (name, init, ty) in bindings.into_iter().rev() {
            term = format!("(let (({name} {init})) (after{ret} (ok{ty} {name}) {term}))");
        }
        Ok((ty, term))
    }

    fn term(&mut self, e: &'a Expr) -> Checked<(Type, String)> {
        use ExprKind::*;
        use Type::{Bool as B, U64 as N};
        let literal = |n: u128| (N, format!("(intResult {n} true)"));
        match &e.kind {
            Int(n, None | Some(N)) if *n <= u64::MAX as u128 => Ok(literal(*n)),
            Bool(value) => Ok((B, format!("(boolResult {value} true)"))),
            Path(path) => {
                if let [name] = path.as_slice() {
                    if let Some((_, ty, local)) =
                        self.names.iter().rev().find(|(n, _, _)| n == name)
                    {
                        return Ok((*ty, local.clone()));
                    }
                    if let Some((n, N)) = self.constants.get(name) {
                        return Ok(literal(*n));
                    }
                }
                if let Some((n, N)) = Type::assoc_const(path) {
                    return Ok(literal(n));
                }
                Err(unsupported(e.pos, format!("name `{}`", path.join("::"))))
            }
            Unary(UnOp::Not, x) => {
                let (ty, a) = self.term(x)?;
                if ty != B {
                    return Err(unsupported(e.pos, "bitwise negation"));
                }
                Ok((B, format!("(negate {a})")))
            }
            Binary(op, lhs, rhs) => {
                let (ty, a) = self.term(lhs)?;
                let (other, b) = self.term(rhs)?;
                if ty != other {
                    return Err(unsupported(e.pos, "mixed operand types"));
                }
                use BinOp::*;
                let result = match (ty, op) {
                    (N, Add) => (N, format!("(add64 {a} {b})")),
                    (N, Sub) => (N, format!("(sub64 {a} {b})")),
                    (N, Mul) => (N, format!("(mul64 {a} {b})")),
                    (N, Div) => (N, format!("(div64 {a} {b})")),
                    (N, Rem) => (N, format!("(rem64 {a} {b})")),
                    (B, And) => (B, format!("(chooseBool {a} {b} (boolResult false true))")),
                    (B, Or) => (B, format!("(chooseBool {a} (boolResult true true) {b})")),
                    (_, Eq | Ne) | (N, Lt | Le | Gt | Ge) => {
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
                let (ct, cond) = self.term(c)?;
                let (yt, left) = self.block(yes)?;
                let (nt, right) = self.term(no)?;
                if ct != B || yt != nt {
                    return Err(unsupported(e.pos, "conditional types"));
                }
                Ok((
                    yt,
                    format!("(choose{} {cond} {left} {right})", sort(yt, e.pos)?),
                ))
            }
            Block(b) => self.block(b),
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
                    let (ty, value) = self.term(arg)?;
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
                "expression outside the pure u64 and bool subset",
            )),
        }
    }
}
