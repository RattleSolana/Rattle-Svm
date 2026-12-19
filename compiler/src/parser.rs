//! Parses the Rattle subset into a syntax tree.
//!
//! Rattle's proof-only syntax is accepted and set aside, so one `.rt` file can
//! go both to Rattle's prover and to rattle-svm:
//!
//! * inner attributes such as `#![dialect(Rust)]` and `#![targets(..)]`;
//! * outer attributes such as `#[total]` and `#[never_panics]` (their names
//!   are kept, and `#[entrypoint]` marks the program's entry point);
//! * `requires { .. }` and `ensures name { .. }` clauses, kept as text;
//! * `ghost { .. };` items and statements, and `prove! { .. };` statements.

use crate::ast::*;
use crate::error::{Error, Pos};
use crate::lexer::{Tok, Token};

/// The deepest the syntax tree may be. Real programs stay far below it.
const MAX_DEPTH: usize = 256;

/// Keywords a statement can start with, for suggestions on misspellings.
const KEYWORDS: [&str; 12] = ["return", "let", "mut", "if", "else", "while", "loop", "break", "continue", "const", "struct", "match"];

pub fn parse(tokens: Vec<Token>) -> Result<Program, Error> {
    let mut p = Parser { tokens, i: 0, depth: 0 };
    let items = p.items(false)?;
    Ok(Program { items })
}

struct Parser {
    tokens: Vec<Token>,
    i: usize,
    /// How deep the tree being built is, roughly: nesting plus operator
    /// chains. Capped, because every later pass walks the tree recursively
    /// and a too-deep tree would overflow the stack (and crash the
    /// playground's browser tab) instead of giving an error.
    depth: usize,
}

impl Parser {
    /// One level deeper; an error past the limit.
    fn deeper(&mut self) -> Result<(), Error> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Error::at(self.pos(), format!("this is nested too deeply (more than {MAX_DEPTH} levels)"))
                .help("split it up with `let` bindings or helper functions"));
        }
        Ok(())
    }

    fn peek(&self) -> &Tok {
        &self.tokens[self.i].tok
    }

    fn peek_at(&self, n: usize) -> &Tok {
        &self.tokens[(self.i + n).min(self.tokens.len() - 1)].tok
    }

    fn pos(&self) -> Pos {
        self.tokens[self.i].pos
    }

    fn at_eof(&self) -> bool {
        matches!(self.peek(), Tok::Eof)
    }

    fn bump(&mut self) -> Token {
        let t = self.tokens[self.i].clone();
        if !self.at_eof() {
            self.i += 1;
        }
        t
    }

    fn is_punct(&self, p: &str) -> bool {
        matches!(self.peek(), Tok::Punct(q) if *q == p)
    }

    fn is_ident(&self, word: &str) -> bool {
        matches!(self.peek(), Tok::Ident(w) if w == word)
    }

    fn eat_punct(&mut self, p: &str) -> bool {
        if self.is_punct(p) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn eat_ident(&mut self, word: &str) -> bool {
        if self.is_ident(word) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect_punct(&mut self, p: &str) -> Result<(), Error> {
        if self.eat_punct(p) {
            Ok(())
        } else {
            Err(self.unexpected(&format!("`{p}`")))
        }
    }

    fn ident(&mut self) -> Result<String, Error> {
        match self.peek().clone() {
            Tok::Ident(w) => {
                self.bump();
                Ok(w)
            }
            _ => Err(self.unexpected("a name")),
        }
    }

    fn unexpected(&self, wanted: &str) -> Error {
        let found = match self.peek() {
            Tok::Ident(w) => format!("`{w}`"),
            Tok::Int(v, _) => format!("`{v}`"),
            Tok::Str(_) => "a string".to_string(),
            Tok::Punct(p) => format!("`{p}`"),
            Tok::Other(c) => format!("`{c}`"),
            Tok::Eof => "the end of the file".to_string(),
        };
        let e = Error::at(self.pos(), format!("expected {wanted}, found {found}"));
        let prev = |k: usize| self.i.checked_sub(k).map(|i| &self.tokens[i].tok);
        match (self.peek(), prev(1)) {
            (Tok::Punct(p @ ("+" | "-" | ";" | ")")), Some(Tok::Punct(q @ ("+" | "-")))) if (*p == *q) || prev(2) == Some(&Tok::Punct(q)) => {
                e.help(format!("Rattle has no `{q}{q}`; write `x {q}= 1`"))
            }
            (Tok::Eof, _) => e.help("a closing `}` or `)` may be missing"),
            // A misspelt keyword reads as a name followed by something a
            // name can't be followed by: `retrn 0`, `whlie x < 3 {`.
            (_, Some(Tok::Ident(w))) if crate::error::closest(w, KEYWORDS).is_some() => {
                e.help(format!("`{w}` isn't a keyword; did you mean `{}`?", crate::error::closest(w, KEYWORDS).unwrap()))
            }
            _ if wanted == "`;`" => e.help("end the previous statement with `;`"),
            _ => e,
        }
    }

    /// Skips a balanced group that starts at the current `(`, `[` or `{`, and
    /// returns its text roughly as written.
    fn skip_group(&mut self) -> Result<String, Error> {
        let start = self.pos();
        let (open, close) = match self.peek() {
            Tok::Punct("(") => ("(", ")"),
            Tok::Punct("[") => ("[", "]"),
            Tok::Punct("{") => ("{", "}"),
            _ => return Err(self.unexpected("`(`, `[` or `{`")),
        };
        let mut depth = 0usize;
        let mut text = String::new();
        loop {
            if self.at_eof() {
                return Err(Error::at(start, format!("unclosed `{open}`")));
            }
            let t = self.bump();
            match &t.tok {
                Tok::Punct(p) if *p == open => depth += 1,
                Tok::Punct(p) if *p == close => depth -= 1,
                _ => {}
            }
            text.push_str(&token_text(&t.tok));
            text.push(' ');
            if depth == 0 {
                return Ok(text.trim().to_string());
            }
        }
    }

    /// Outer attributes: `#[name(..)]`. Inner ones, `#![..]`, are skipped.
    fn attributes(&mut self) -> Result<Vec<String>, Error> {
        let mut names = Vec::new();
        while self.is_punct("#") {
            self.bump();
            let inner = self.eat_punct("!");
            if !self.is_punct("[") {
                return Err(self.unexpected("`[`"));
            }
            let text = self.skip_group()?;
            if !inner {
                let name = text.trim_start_matches('[').trim().split([' ', '(']).next().unwrap_or("");
                if name == "repr" && text.contains("packed") {
                    names.push("repr_packed".to_string());
                }
                // `#[path = "file.rt"]`, kept as `path=file.rt`.
                if name == "path" {
                    if let (Some(a), Some(b)) = (text.find('"'), text.rfind('"')) {
                        if b > a {
                            names.push(format!("path={}", &text[a + 1..b]));
                        }
                    }
                }
                names.push(name.to_string());
            }
        }
        Ok(names)
    }

    /// Items up to the end of the file, or to a `}` when `inner`.
    fn items(&mut self, inner: bool) -> Result<Vec<Item>, Error> {
        let base = self.depth;
        self.deeper()?;
        let r = self.items_inner(inner);
        self.depth = base;
        r
    }

    fn items_inner(&mut self, inner: bool) -> Result<Vec<Item>, Error> {
        let mut items = Vec::new();
        while !self.at_eof() && !(inner && self.is_punct("}")) {
            if let Some(item) = self.item()? {
                items.push(item);
            }
        }
        Ok(items)
    }

    fn item(&mut self) -> Result<Option<Item>, Error> {
        let attrs = self.attributes()?;
        if self.at_eof() {
            return Ok(None);
        }
        // `ghost { .. };` exists only for the prover.
        if self.is_ident("ghost") {
            self.bump();
            self.skip_group()?;
            self.eat_punct(";");
            return Ok(None);
        }
        let public = self.eat_ident("pub");
        let pos = self.pos();
        if self.eat_ident("mod") {
            let name = self.ident()?;
            let path = attrs.iter().find_map(|a| a.strip_prefix("path=").map(str::to_string));
            if self.eat_punct(";") {
                return Ok(Some(Item::Mod(ModDef { name, items: None, path, public, pos })));
            }
            self.expect_punct("{")?;
            let items = self.items(true)?;
            self.expect_punct("}")?;
            return Ok(Some(Item::Mod(ModDef { name, items: Some(items), path, public, pos })));
        }
        if self.eat_ident("use") {
            let mut path = vec![self.ident()?];
            while self.eat_punct("::") {
                if self.eat_punct("*") {
                    path.push("*".into());
                } else if self.is_punct("{") {
                    // `use a::{b, c};` becomes one use per name.
                    self.bump();
                    let mut names = Vec::new();
                    while !self.eat_punct("}") {
                        names.push(self.ident()?);
                        if !self.eat_punct(",") {
                            self.expect_punct("}")?;
                            break;
                        }
                    }
                    self.expect_punct(";")?;
                    let paths = names
                        .into_iter()
                        .map(|n| {
                            let mut p = path.clone();
                            p.push(n);
                            p
                        })
                        .collect();
                    return Ok(Some(Item::Use(paths, pos)));
                } else {
                    path.push(self.ident()?);
                }
            }
            self.expect_punct(";")?;
            return Ok(Some(Item::Use(vec![path], pos)));
        }
        if self.eat_ident("const") {
            let name = self.ident()?;
            self.expect_punct(":")?;
            let ty = self.ty()?;
            self.expect_punct("=")?;
            let value = self.expr()?;
            self.expect_punct(";")?;
            return Ok(Some(Item::Const(ConstDef { name, ty, value, public, pos })));
        }
        if self.eat_ident("fn") {
            let mut f = self.function(attrs, pos)?;
            f.public = public;
            return Ok(Some(Item::Fn(f)));
        }
        if self.eat_ident("struct") {
            let name = self.ident()?;
            self.expect_punct("{")?;
            let mut fields = Vec::new();
            while !self.eat_punct("}") {
                let fpos = self.pos();
                self.eat_ident("pub");
                let fname = self.ident()?;
                self.expect_punct(":")?;
                let ty = self.field_ty()?;
                fields.push(FieldDef { name: fname, ty, pos: fpos });
                if !self.eat_punct(",") {
                    self.expect_punct("}")?;
                    break;
                }
            }
            let packed = attrs.iter().any(|a| a == "repr_packed");
            return Ok(Some(Item::Struct(StructDef { name, fields, packed, public, pos })));
        }
        Err(self.unexpected("`fn`, `const`, `struct`, `mod`, `use` or `ghost`"))
    }

    fn function(&mut self, attrs: Vec<String>, pos: Pos) -> Result<FnDef, Error> {
        let name = self.ident()?;
        self.expect_punct("(")?;
        let mut params = Vec::new();
        while !self.eat_punct(")") {
            let ppos = self.pos();
            self.eat_ident("mut");
            let pname = self.ident()?;
            self.expect_punct(":")?;
            let ty = self.ty()?;
            params.push(Param { name: pname, ty, pos: ppos });
            if !self.eat_punct(",") {
                self.expect_punct(")")?;
                break;
            }
        }
        let ret = if self.eat_punct("->") { self.ty()? } else { Type::Unit };
        // Contracts: `requires { .. }`, `ensures { .. }`, `ensures name { .. }`.
        let mut contracts = Vec::new();
        while self.is_ident("requires") || self.is_ident("ensures") {
            let kind = self.ident()?;
            let label = if let Tok::Ident(w) = self.peek().clone() {
                self.bump();
                format!(" {w}")
            } else {
                String::new()
            };
            let text = self.skip_group()?;
            contracts.push(format!("{kind}{label} {text}"));
        }
        let body = self.block()?;
        Ok(FnDef { name, params, ret, body, attrs, contracts, public: false, pos })
    }

    /// A struct field's type: an integer, `bool`, or `[u8; N]`.
    fn field_ty(&mut self) -> Result<FieldTy, Error> {
        let pos = self.pos();
        // `&S` or `&mut S`: the address of a struct, 8 bytes.
        if self.eat_punct("&") {
            let mutable = self.eat_ident("mut");
            let mut inner = self.ident()?;
            while self.eat_punct("::") {
                inner = format!("{inner}::{}", self.ident()?);
            }
            if Type::from_name(&inner).is_some() || inner == "str" {
                return Err(Error::at(pos, format!("a field can't be a `&{inner}`; only a reference to a struct")));
            }
            return Ok(FieldTy::Scalar(Type::struct_ref(&inner, mutable)));
        }
        if self.eat_punct("[") {
            let inner = self.ident()?;
            self.expect_punct(";")?;
            let n = match self.bump().tok {
                Tok::Int(n, _) => n,
                _ => return Err(Error::at(pos, "an array field's length must be a number")),
            };
            self.expect_punct("]")?;
            if inner != "u8" {
                return Err(Error::at(pos, format!("`[{inner}; N]` fields are not supported yet; use `[u8; N]`")));
            }
            if n == 0 || n > 10240 {
                return Err(Error::at(pos, "an array field holds 1 to 10,240 bytes"));
            }
            return Ok(FieldTy::Bytes(n as u64));
        }
        let name = self.ident()?;
        match Type::from_name(&name) {
            Some(t) => Ok(FieldTy::Scalar(t)),
            None => Err(Error::at(pos, format!("a field can't be a `{name}`: use an integer, `bool`, `[u8; N]` or `&Struct`"))),
        }
    }

    fn ty(&mut self) -> Result<Type, Error> {
        let pos = self.pos();
        if self.eat_punct("(") {
            self.expect_punct(")")?;
            return Ok(Type::Unit);
        }
        if self.eat_punct("&") {
            if self.eat_punct("[") {
                let inner = self.ident()?;
                self.expect_punct("]")?;
                if inner == "u8" {
                    return Ok(Type::Bytes);
                }
                return Err(Error::at(pos, format!("`&[{inner}]` is not supported yet; use `&[u8]`")));
            }
            let mutable = self.eat_ident("mut");
            let mut inner = self.ident()?;
            while self.eat_punct("::") {
                inner = format!("{inner}::{}", self.ident()?);
            }
            if inner == "str" && !mutable {
                return Ok(Type::Str);
            }
            if Type::from_name(&inner).is_some() || inner == "str" {
                return Err(Error::at(pos, format!("`&{inner}` is not supported yet")));
            }
            // A reference to a struct; the code generator checks it exists.
            return Ok(Type::struct_ref(&inner, mutable));
        }
        let name = self.ident()?;
        Type::from_name(&name).ok_or_else(|| {
            let e = Error::at(pos, format!("type `{name}` is not supported yet"));
            match name.as_str() {
                "usize" | "isize" => e.help("use `u64`, the machine word"),
                "i8" | "i16" | "i32" | "i64" | "i128" => e.help(format!("signed integers aren't supported yet; use `u{}`", &name[1..])),
                "String" => e.help("use `&str`"),
                "Vec" | "Pubkey" => e.help("use `&[u8]`, or an address as a `u64`"),
                _ => e.maybe_help(crate::error::did_you_mean(&name, ["u8", "u16", "u32", "u64", "u128", "bool"])),
            }
        })
    }

    fn block(&mut self) -> Result<Block, Error> {
        let base = self.depth;
        self.deeper()?;
        let r = self.block_inner();
        self.depth = base;
        r
    }

    fn block_inner(&mut self) -> Result<Block, Error> {
        let pos = self.pos();
        self.expect_punct("{")?;
        let mut stmts = Vec::new();
        let mut tail = None;
        loop {
            if self.eat_punct("}") {
                break;
            }
            // `ghost { .. };` and `prove! { .. };` exist only for the prover.
            if self.is_ident("ghost") && matches!(self.peek_at(1), Tok::Punct("{")) {
                self.bump();
                self.skip_group()?;
                self.eat_punct(";");
                continue;
            }
            if self.is_ident("prove") && matches!(self.peek_at(1), Tok::Punct("!")) {
                self.bump();
                self.bump();
                self.skip_group()?;
                self.eat_punct(";");
                continue;
            }
            if self.eat_punct(";") {
                continue;
            }
            if self.is_ident("let") {
                let lpos = self.pos();
                self.bump();
                let mutable = self.eat_ident("mut");
                let name = self.ident()?;
                let ty = if self.eat_punct(":") { Some(self.ty()?) } else { None };
                self.expect_punct("=")?;
                let init = self.expr()?;
                self.expect_punct(";")?;
                stmts.push(Stmt::Let { name, mutable, ty, init, pos: lpos });
                continue;
            }
            let e = self.expr()?;
            if self.eat_punct(";") {
                stmts.push(Stmt::Expr(e));
            } else if self.is_punct("}") {
                tail = Some(Box::new(e));
            } else if ends_with_block(&e) {
                stmts.push(Stmt::Expr(e));
            } else {
                return Err(self.unexpected("`;` or `}`"));
            }
        }
        Ok(Block { stmts, tail, pos })
    }

    fn expr(&mut self) -> Result<Expr, Error> {
        let base = self.depth;
        self.deeper()?;
        let r = self.expr_inner();
        self.depth = base;
        r
    }

    fn expr_inner(&mut self) -> Result<Expr, Error> {
        self.assignment()
    }

    fn assignment(&mut self) -> Result<Expr, Error> {
        let base = self.depth;
        let r = self.assignment_inner();
        self.depth = base;
        r
    }

    fn assignment_inner(&mut self) -> Result<Expr, Error> {
        let lhs = self.binary(0)?;
        let pos = self.pos();
        let op = match self.peek() {
            Tok::Punct("=") => None,
            Tok::Punct("+=") => Some(BinOp::Add),
            Tok::Punct("-=") => Some(BinOp::Sub),
            Tok::Punct("*=") => Some(BinOp::Mul),
            Tok::Punct("/=") => Some(BinOp::Div),
            Tok::Punct("%=") => Some(BinOp::Rem),
            Tok::Punct("&=") => Some(BinOp::BitAnd),
            Tok::Punct("|=") => Some(BinOp::BitOr),
            Tok::Punct("^=") => Some(BinOp::BitXor),
            Tok::Punct("<<=") => Some(BinOp::Shl),
            Tok::Punct(">>=") => Some(BinOp::Shr),
            _ => return Ok(lhs),
        };
        self.bump();
        self.deeper()?;
        let rhs = self.assignment()?;
        Ok(Expr { kind: ExprKind::Assign(Box::new(lhs), op, Box::new(rhs)), pos })
    }

    /// Binary operators by precedence climbing, lowest level first.
    fn binary(&mut self, level: usize) -> Result<Expr, Error> {
        let base = self.depth;
        let r = self.binary_inner(level);
        self.depth = base;
        r
    }

    fn binary_inner(&mut self, level: usize) -> Result<Expr, Error> {
        const LEVELS: [&[(&str, BinOp)]; 9] = [
            &[("||", BinOp::Or)],
            &[("&&", BinOp::And)],
            &[
                ("==", BinOp::Eq),
                ("!=", BinOp::Ne),
                ("<=", BinOp::Le),
                (">=", BinOp::Ge),
                ("<", BinOp::Lt),
                (">", BinOp::Gt),
            ],
            &[("|", BinOp::BitOr)],
            &[("^", BinOp::BitXor)],
            &[("&", BinOp::BitAnd)],
            &[("<<", BinOp::Shl), (">>", BinOp::Shr)],
            &[("+", BinOp::Add), ("-", BinOp::Sub)],
            &[("*", BinOp::Mul), ("/", BinOp::Div), ("%", BinOp::Rem)],
        ];
        if level == LEVELS.len() {
            return self.cast();
        }
        let mut lhs = self.binary(level + 1)?;
        loop {
            let found = LEVELS[level].iter().find(|(p, _)| self.is_punct(p));
            let Some(&(_, op)) = found else { break };
            self.deeper()?;
            let pos = self.pos();
            self.bump();
            let rhs = self.binary(level + 1)?;
            lhs = Expr { kind: ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)), pos };
            // Comparisons don't chain, as in Rust.
            if op.is_comparison() {
                break;
            }
        }
        Ok(lhs)
    }

    fn cast(&mut self) -> Result<Expr, Error> {
        let base = self.depth;
        let r = self.cast_inner();
        self.depth = base;
        r
    }

    fn cast_inner(&mut self) -> Result<Expr, Error> {
        let mut e = self.unary()?;
        while self.is_ident("as") {
            self.deeper()?;
            let pos = self.pos();
            self.bump();
            let ty = self.ty()?;
            e = Expr { kind: ExprKind::Cast(Box::new(e), ty), pos };
        }
        Ok(e)
    }

    fn unary(&mut self) -> Result<Expr, Error> {
        let base = self.depth;
        let r = self.unary_inner();
        self.depth = base;
        r
    }

    fn unary_inner(&mut self) -> Result<Expr, Error> {
        let pos = self.pos();
        if self.eat_punct("!") {
            self.deeper()?;
            let e = self.unary()?;
            return Ok(Expr { kind: ExprKind::Unary(UnOp::Not, Box::new(e)), pos });
        }
        if self.eat_punct("-") {
            self.deeper()?;
            let e = self.unary()?;
            return Ok(Expr { kind: ExprKind::Unary(UnOp::Neg, Box::new(e)), pos });
        }
        if self.is_punct("&") {
            // `&expr` borrows; slices and string literals are already references.
            self.bump();
            self.deeper()?;
            return self.unary();
        }
        self.postfix()
    }

    fn postfix(&mut self) -> Result<Expr, Error> {
        let base = self.depth;
        let r = self.postfix_inner();
        self.depth = base;
        r
    }

    fn postfix_inner(&mut self) -> Result<Expr, Error> {
        let mut e = self.primary()?;
        let mut first = true;
        loop {
            // Each `.f`, `(..)` or `[..]` after the first wraps the tree once more.
            if !first {
                self.deeper()?;
            }
            first = false;
            let pos = self.pos();
            if self.eat_punct(".") {
                let name = self.ident()?;
                e = if self.is_punct("(") {
                    let args = self.args()?;
                    Expr { kind: ExprKind::MethodCall(Box::new(e), name, args), pos }
                } else {
                    Expr { kind: ExprKind::Field(Box::new(e), name), pos }
                };
            } else if self.eat_punct("[") {
                let idx = self.expr()?;
                self.expect_punct("]")?;
                e = Expr { kind: ExprKind::Index(Box::new(e), Box::new(idx)), pos };
            } else {
                return Ok(e);
            }
        }
    }

    fn args(&mut self) -> Result<Vec<Expr>, Error> {
        self.expect_punct("(")?;
        let mut args = Vec::new();
        while !self.eat_punct(")") {
            args.push(self.expr()?);
            if !self.eat_punct(",") {
                self.expect_punct(")")?;
                break;
            }
        }
        Ok(args)
    }

    fn primary(&mut self) -> Result<Expr, Error> {
        let pos = self.pos();
        match self.peek().clone() {
            Tok::Int(v, suffix) => {
                self.bump();
                let ty = match suffix {
                    None => None,
                    Some(s) => Some(
                        Type::from_name(&s)
                            .filter(|t| t.is_int())
                            .ok_or_else(|| Error::at(pos, format!("unsupported literal suffix `{s}`")))?,
                    ),
                };
                Ok(Expr { kind: ExprKind::Int(v, ty), pos })
            }
            Tok::Str(s) => {
                self.bump();
                Ok(Expr { kind: ExprKind::Str(s), pos })
            }
            Tok::Punct("(") => {
                self.bump();
                if self.eat_punct(")") {
                    return Ok(Expr { kind: ExprKind::Block(Block { stmts: vec![], tail: None, pos }), pos });
                }
                let e = self.expr()?;
                self.expect_punct(")")?;
                Ok(e)
            }
            Tok::Punct("{") => Ok(Expr { kind: ExprKind::Block(self.block()?), pos }),
            Tok::Ident(w) => match w.as_str() {
                "true" | "false" => {
                    self.bump();
                    Ok(Expr { kind: ExprKind::Bool(w == "true"), pos })
                }
                "if" => self.if_expr(),
                "while" => {
                    self.bump();
                    let cond = self.cond()?;
                    let body = self.block()?;
                    Ok(Expr { kind: ExprKind::While(Box::new(cond), body), pos })
                }
                "loop" => {
                    self.bump();
                    Ok(Expr { kind: ExprKind::Loop(self.block()?), pos })
                }
                "break" => {
                    self.bump();
                    Ok(Expr { kind: ExprKind::Break, pos })
                }
                "continue" => {
                    self.bump();
                    Ok(Expr { kind: ExprKind::Continue, pos })
                }
                "return" => {
                    self.bump();
                    let value = if self.is_punct(";") || self.is_punct("}") {
                        None
                    } else {
                        Some(Box::new(self.expr()?))
                    };
                    Ok(Expr { kind: ExprKind::Return(value), pos })
                }
                "for" => Err(Error::at(pos, "`for` loops are not supported yet; use `while`")),
                "match" => Err(Error::at(pos, "`match` is not supported yet; use `if`")),
                _ => {
                    let mut path = vec![self.ident()?];
                    while self.eat_punct("::") {
                        path.push(self.ident()?);
                    }
                    if self.is_punct("!") {
                        let e = Error::at(pos, format!("macro `{}!` is not supported", path.join("::")));
                        return Err(match path.last().map(String::as_str) {
                            Some("println" | "print" | "msg" | "eprintln") => e.help("log with `sol::log(\"..\")` or `sol::log_u64(..)`"),
                            Some("panic" | "assert" | "require") => e.help("log a message and call `sol::abort()`, or return an error code"),
                            _ => e,
                        });
                    }
                    if self.is_punct("(") {
                        let args = self.args()?;
                        return Ok(Expr { kind: ExprKind::Call(path, args), pos });
                    }
                    Ok(Expr { kind: ExprKind::Path(path), pos })
                }
            },
            _ => Err(self.unexpected("an expression")),
        }
    }

    /// The condition of `if` or `while`, which can't be a bare block.
    fn cond(&mut self) -> Result<Expr, Error> {
        self.expr()
    }

    fn if_expr(&mut self) -> Result<Expr, Error> {
        let pos = self.pos();
        self.bump();
        let cond = self.cond()?;
        let then = self.block()?;
        let els = if self.eat_ident("else") {
            let epos = self.pos();
            if self.is_ident("if") {
                Some(Box::new(self.if_expr()?))
            } else {
                Some(Box::new(Expr { kind: ExprKind::Block(self.block()?), pos: epos }))
            }
        } else {
            None
        };
        Ok(Expr { kind: ExprKind::If(Box::new(cond), then, els), pos })
    }
}

/// Whether an expression statement may leave out its `;`, as in Rust.
fn ends_with_block(e: &Expr) -> bool {
    matches!(e.kind, ExprKind::If(..) | ExprKind::While(..) | ExprKind::Loop(..) | ExprKind::Block(..))
}

fn token_text(t: &Tok) -> String {
    match t {
        Tok::Ident(w) => w.clone(),
        Tok::Int(v, s) => format!("{v}{}", s.clone().unwrap_or_default()),
        Tok::Str(s) => format!("{:?}", String::from_utf8_lossy(s)),
        Tok::Punct(p) => p.to_string(),
        Tok::Other(c) => c.to_string(),
        Tok::Eof => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;

    fn parse_src(src: &str) -> Program {
        parse(lex(src).unwrap()).unwrap()
    }

    #[test]
    fn keeps_code_and_sets_aside_proofs() {
        let p = parse_src(
            "#![dialect(Rust)]\n\
             ghost { from native.List use get_elem? };\n\
             #[total]\n\
             pub fn add(x: u64, y: u64) -> u64\n\
                 requires { x + y < 2 ^ 64 }\n\
                 ensures sum { result ≡ x + y }\n\
             {\n\
                 prove! { x ≤ x + y };\n\
                 x + y\n\
             }",
        );
        assert_eq!(p.items.len(), 1);
        let Item::Fn(f) = &p.items[0] else { panic!() };
        assert_eq!(f.name, "add");
        assert_eq!(f.attrs, vec!["total"]);
        assert_eq!(f.contracts.len(), 2);
        assert!(f.contracts[1].starts_with("ensures sum"));
        assert!(f.body.stmts.is_empty());
        assert!(f.body.tail.is_some());
    }

    #[test]
    fn precedence_follows_rust() {
        let p = parse_src("fn f() -> u64 { 1 + 2 * 3 << 1 }");
        let Item::Fn(f) = &p.items[0] else { panic!() };
        let tail = f.body.tail.as_ref().unwrap();
        // (1 + (2 * 3)) << 1
        let ExprKind::Binary(BinOp::Shl, lhs, _) = &tail.kind else { panic!("{tail:?}") };
        assert!(matches!(lhs.kind, ExprKind::Binary(BinOp::Add, _, _)));
    }
}
