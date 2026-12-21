//! A small, typed contract language. Only typed terms go to the solver.

use super::{unsupported, Checked, Constants};
use crate::ast::{FnDef, Type};
use crate::error::Pos;
use crate::lexer::{Tok, Token};

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Number,
    Proposition,
}

impl Sort {
    fn of(ty: Type) -> Self {
        if ty == Type::Bool {
            Self::Proposition
        } else {
            Self::Number
        }
    }
}

enum Term {
    Number(u128),
    Truth(bool),
    Input(usize, Sort),
    Result(Sort),
    Not(Box<Term>),
    Binary(&'static str, Box<Term>, Box<Term>),
}

impl Term {
    fn sort(&self) -> Sort {
        match self {
            Self::Number(_) | Self::Binary("+" | "-" | "*", ..) => Sort::Number,
            Self::Input(_, ty) | Self::Result(ty) => *ty,
            _ => Sort::Proposition,
        }
    }

    fn smt(&self, result: &str) -> String {
        match self {
            Self::Number(n) => n.to_string(),
            Self::Truth(b) => b.to_string(),
            Self::Input(i, _) => format!("x{i}"),
            Self::Result(_) => result.to_owned(),
            Self::Not(x) => format!("(not {})", x.smt(result)),
            Self::Binary(op, a, b) => {
                let op = match *op {
                    "↔" => "=",
                    "≠" => "distinct",
                    "≤" => "<=",
                    "≥" => ">=",
                    "→" => "=>",
                    "∧" => "and",
                    "∨" => "or",
                    other => other,
                };
                format!("({op} {} {})", a.smt(result), b.smt(result))
            }
        }
    }
}

pub(super) struct Clause {
    pub label: String,
    pub pos: Pos,
    pub requires: bool,
    term: Term,
}

impl Clause {
    pub fn smt(&self, result: &str) -> String {
        self.term.smt(result)
    }
}

struct Parser<'a> {
    f: &'a FnDef,
    constants: &'a Constants,
    tokens: &'a [Token],
    requires: bool,
}

/// Parse exactly one clause starting at its original keyword. The compiler
/// already checked the braces. Reject any nested proof syntax we do not model.
pub(super) fn parse(f: &FnDef, constants: &Constants, tokens: &[Token]) -> Checked<Clause> {
    let pos = tokens[0].pos;
    let Tok::Ident(kind) = &tokens[0].tok else {
        return Err(unsupported(pos, "contract keyword"));
    };
    let requires = kind == "requires";
    let (label, open) = if let Tok::Ident(name) = &tokens[1].tok {
        (format!("{kind} {name}"), 2)
    } else {
        (kind.clone(), 1)
    };
    let end = tokens
        .iter()
        .position(|t| t.tok == Tok::Punct("}"))
        .ok_or_else(|| unsupported(pos, "unclosed clause"))?;
    if end <= open || end >= 256 || tokens[open].tok != Tok::Punct("{") {
        return Err(unsupported(
            pos,
            "contract shape or size (at most 256 tokens)",
        ));
    }
    let mut p = Parser {
        f,
        constants,
        tokens: &tokens[open + 1..=end],
        requires,
    };
    let term = p.expression(0)?;
    if p.tokens.len() != 1 {
        return Err(unsupported(
            p.tokens[0].pos,
            format!("unexpected token in `{label}`"),
        ));
    }
    if term.sort() != Sort::Proposition {
        return Err(unsupported(pos, format!("`{label}` must be a proposition")));
    }
    Ok(Clause {
        label,
        pos,
        requires,
        term,
    })
}

fn operator(tok: &Tok) -> Option<(&'static str, u8)> {
    use Tok::*;
    Some(match tok {
        Other('↔') => ("↔", 1),
        Other('→') => ("→", 2),
        Other('∨') | Punct("||") => ("∨", 3),
        Other('∧') | Punct("&&") => ("∧", 4),
        Other('≡') | Punct("==") => ("=", 5),
        Other('≠') | Punct("!=") => ("≠", 5),
        Punct("<") => ("<", 6),
        Punct(">") => (">", 6),
        Other('≤') | Punct("<=") => ("≤", 6),
        Other('≥') | Punct(">=") => ("≥", 6),
        Punct("+") => ("+", 7),
        Punct("-") => ("-", 7),
        Punct("*") | Other('·') => ("*", 8),
        _ => return None,
    })
}

impl Parser<'_> {
    fn expression(&mut self, precedence: u8) -> Checked<Term> {
        use Sort::*;
        let mut a = self.atom()?;
        while let Some((op, rank)) = operator(&self.tokens[0].tok) {
            if rank < precedence {
                break;
            }
            let pos = self.tokens[0].pos;
            self.tokens = &self.tokens[1..];
            let b = self.expression(if op == "→" { rank } else { rank + 1 })?;
            let (left, right) = (a.sort(), b.sort());
            let op = match (op, left, right) {
                ("=", Proposition, Proposition) => "↔",
                ("≠", Proposition, Proposition) => {
                    a = Term::Not(Box::new(Term::Binary("↔", Box::new(a), Box::new(b))));
                    continue;
                }
                ("↔" | "→" | "∧" | "∨", Proposition, Proposition) => op,
                ("=" | "≠" | "+" | "-" | "*" | "<" | "≤" | ">" | "≥", Number, Number) => op,
                _ => return Err(unsupported(pos, format!("operand types for `{op}`"))),
            };
            a = Term::Binary(op, Box::new(a), Box::new(b));
        }
        Ok(a)
    }

    fn atom(&mut self) -> Checked<Term> {
        let token = &self.tokens[0];
        let pos = token.pos;
        self.tokens = &self.tokens[1..];
        match &token.tok {
            Tok::Punct("(") => {
                let inner = self.expression(0)?;
                if self.tokens[0].tok != Tok::Punct(")") {
                    return Err(unsupported(self.tokens[0].pos, "expected `)` in contract"));
                }
                self.tokens = &self.tokens[1..];
                Ok(inner)
            }
            Tok::Other('¬') | Tok::Punct("!") => {
                let inner = self.atom()?;
                if inner.sort() != Sort::Proposition {
                    return Err(unsupported(pos, "logical negation needs a proposition"));
                }
                Ok(Term::Not(Box::new(inner)))
            }
            Tok::Int(n, None) => {
                // The bound 2 ^ 128 is one past the largest source literal.
                if *n == 2 && self.tokens[0].tok == Tok::Punct("^") {
                    if let Some(Token {
                        tok: Tok::Int(k @ 0..=128, None),
                        ..
                    }) = self.tokens.get(1)
                    {
                        self.tokens = &self.tokens[2..];
                        if *k == 128 {
                            return Ok(Term::Binary(
                                "+",
                                Box::new(Term::Number(u128::MAX)),
                                Box::new(Term::Number(1)),
                            ));
                        }
                        return Ok(Term::Number(1u128 << *k as u32));
                    }
                    return Err(unsupported(pos, "power (use 2 ^ N for N up to 128)"));
                }
                Ok(Term::Number(*n))
            }
            Tok::Ident(name) => match name.as_str() {
                "true" | "false" => Ok(Term::Truth(name == "true")),
                "result" if self.requires => Err(unsupported(pos, "`result` in a precondition")),
                "result" => Ok(Term::Result(Sort::of(self.f.ret))),
                "u64" | "u128"
                    if self.tokens[0].tok == Tok::Punct("::")
                        && matches!(self.tokens.get(1).map(|t|&t.tok), Some(Tok::Ident(s)) if s == "MAX") =>
                {
                    self.tokens = &self.tokens[2..];
                    Ok(Term::Number(if name == "u128" {
                        u128::MAX
                    } else {
                        u64::MAX.into()
                    }))
                }
                _ => {
                    if let Some((i, p)) = self
                        .f
                        .params
                        .iter()
                        .enumerate()
                        .find(|(_, p)| p.name == *name)
                    {
                        return Ok(Term::Input(i, Sort::of(p.ty)));
                    }
                    let key = match self.f.name.rsplit_once("::") {
                        Some((prefix, _)) => format!("{prefix}::{name}"),
                        None => name.clone(),
                    };
                    if let Some(&(v, Type::U64 | Type::U128)) = self.constants.get(&key) {
                        return Ok(Term::Number(v));
                    }
                    Err(unsupported(pos, format!("unknown contract name `{name}`")))
                }
            },
            _ => Err(unsupported(pos, "expected a contract expression")),
        }
    }
}
