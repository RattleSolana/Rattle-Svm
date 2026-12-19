//! Parses the Rattle subset into a syntax tree.
//!
//! Rattle's proof-only syntax is accepted and set aside, so one `.rt` file can
//! go both to Rattle's prover and to rattlec:
//!
//! * inner attributes such as `#![dialect(Rust)]` and `#![targets(..)]`;
//! * outer attributes such as `#[total]` and `#[never_panics]` (their names
//!   are kept, and `#[entrypoint]` marks the program's entry point);
//! * `requires { .. }` and `ensures name { .. }` clauses, kept as text;
//! * `ghost { .. };` items and statements, and `prove! { .. };` statements.

use crate::accounts;
use crate::ast::*;
use crate::error::{Error, Pos};
use crate::lexer::{Tok, Token};

/// A number as written in an attribute: decimal or `0x` hex, with `_`s.
fn parse_number(text: &str) -> Option<u64> {
    let t = text.trim().replace('_', "");
    match t.strip_prefix("0x") {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => t.parse().ok(),
    }
}

/// The deepest the syntax tree may be. Real programs stay far below it.
const MAX_DEPTH: usize = 256;

/// Keywords a statement can start with, for suggestions on misspellings.
const KEYWORDS: [&str; 12] = ["return", "let", "mut", "if", "else", "while", "loop", "break", "continue", "const", "struct", "match"];

pub fn parse(tokens: Vec<Token>) -> Result<Program, Error> {
    // A program's own names can't start with `__`: the compiler's code
    // (a `for` loop's index, `if let`'s value, a list method's names) uses
    // them, and a program naming one could read or change it. `sol::__x`
    // is refused separately (`internal_calls`).
    for (k, tok) in tokens.iter().enumerate() {
        if let Tok::Ident(name) = &tok.tok {
            let in_sol = k >= 2 && matches!(tokens[k - 1].tok, Tok::Punct("::")) && matches!(&tokens[k - 2].tok, Tok::Ident(s) if s == "sol");
            if name.starts_with("__") && !in_sol {
                return Err(Error::at(tok.pos, format!("`{name}`: names starting with `__` are the compiler's own")).help("rename it"));
            }
        }
    }
    let mut p = Parser::new(tokens);
    let mut items = p.items(false)?;
    if let Some(e) = Error::several(std::mem::take(&mut p.errors)) {
        return Err(e);
    }
    if let Some(e) = internal_calls(&items, &p.made_at) {
        return Err(e);
    }
    if let Some(e) = stack_addresses(&items, &p.made_at) {
        return Err(e);
    }
    let mut warnings = Vec::new();
    if !p.interface.instructions.is_empty() || !p.interface.structs.is_empty() {
        warnings = reserved_stores(&items, &p.made_at);
    }
    // Sizes of the structs held in place, as far as this file knows them;
    // `modules::load` finishes the job.
    crate::ast::size_structs(&mut items, false)?;
    // The `#[instruction]` functions get an entry point that dispatches.
    if let Some(first) = p.interface.instructions.first() {
        let pos = first.pos;
        let own_entry = items.iter().find_map(|i| match i {
            Item::Fn(f) if f.name == "entrypoint" || f.attrs.iter().any(|a| a == "entrypoint") => Some(f.pos),
            _ => None,
        });
        if let Some(epos) = own_entry {
            return Err(Error::at(epos, "a program with `#[instruction]` functions gets its entry point from them")
                .help("remove this entry point; the instructions are dispatched by their first data byte"));
        }
        let mut src = String::new();
        if !p.top_helpers {
            src.push_str(&accounts::helpers(false));
        }
        let structs: Vec<StructDef> = items.iter().filter_map(|i| if let Item::Struct(s) = i { Some(s.clone()) } else { None }).collect();
        src.push_str(&accounts::dispatcher(&p.interface.instructions, &p.interface.errors, &structs)?);
        items.extend(p.generated(&src, pos)?);
    }
    Ok(Program { items, interface: p.interface, files: Vec::new(), warnings })
}

/// A call in the program's own code of one of the builtins only the
/// compiler's own Rattle uses (`sol::__assert`, `sol::__addr`).
fn internal_calls(items: &[Item], made_at: &[Pos]) -> Option<Error> {
    let mut found = None;
    let mut each = |e: &Expr| {
        if let ExprKind::Call(path, _) = &e.kind {
            if path.len() == 2 && path[0] == "sol" && path[1].starts_with("__") && !made_at.contains(&e.pos) && found.is_none() {
                found = Some(Error::at(e.pos, format!("`sol` has no `{}`", path[1])));
            }
        }
    };
    for item in items {
        match item {
            Item::Fn(f) => crate::codegen::visit_block(&f.body, &mut each),
            // An inline module's items are the program's own too.
            Item::Mod(m) => {
                if let Some(e) = m.items.as_deref().and_then(|inner| internal_calls(inner, made_at)) {
                    return Some(found.unwrap_or(e));
                }
            }
            _ => {}
        }
    }
    found
}

/// The first place the program's own code gives a builtin that reaches
/// memory (`load_u64`, `store_u8`, `memcpy`, a syscall), `S::at` or
/// `T::slice_at` a constant in the stack region: the stack is the
/// compiler's own, whose slots the optimizer keeps in registers and whose
/// stores it may drop (LANGUAGE.md, the memory map). A constant made of
/// literals, `+`, `-`, casts and `const`s; generated code is exempt.
fn stack_addresses(items: &[Item], made_at: &[Pos]) -> Option<Error> {
    // The stack: 64 frames of 4 KiB from 0x2_0000_0000. Past them nothing
    // is mapped, and an access faults like any other.
    const FROM: u128 = 0x2_0000_0000;
    const TO: u128 = 0x2_0004_0000;
    fn consts(items: &[Item], out: &mut std::collections::HashMap<String, Expr>) {
        for item in items {
            match item {
                Item::Const(c) => {
                    out.insert(c.name.clone(), c.value.clone());
                }
                Item::Mod(m) => consts(m.items.as_deref().unwrap_or(&[]), out),
                _ => {}
            }
        }
    }
    fn constant(e: &Expr, named: &std::collections::HashMap<String, Expr>, depth: u32) -> Option<u128> {
        if depth > 32 {
            return None;
        }
        match &e.kind {
            ExprKind::Int(v, _) => Some(*v),
            ExprKind::Cast(a, _) => constant(a, named, depth + 1),
            ExprKind::Binary(BinOp::Add, a, b) => constant(a, named, depth + 1)?.checked_add(constant(b, named, depth + 1)?),
            ExprKind::Binary(BinOp::Sub, a, b) => constant(a, named, depth + 1)?.checked_sub(constant(b, named, depth + 1)?),
            ExprKind::Path(p) if p.len() == 1 => constant(named.get(&p[0])?, named, depth + 1),
            _ => None,
        }
    }
    let mut named = std::collections::HashMap::new();
    consts(items, &mut named);
    let mut found = None;
    let mut each = |e: &Expr| {
        let ExprKind::Call(path, args) = &e.kind else { return };
        let name = path.last().map(String::as_str).unwrap_or("");
        let builtin = (path.len() == 1 || (path.len() == 2 && path[0] == "sol")) && crate::codegen::address_args(name).is_some_and(|a| !a.is_empty());
        let at = path.len() == 2 && matches!(name, "at" | "slice_at");
        if !(builtin || at) || made_at.contains(&e.pos) || found.is_some() {
            return;
        }
        // The arguments that are addresses (a stored value or a length is a
        // number, whatever it is), from the builtins' signatures.
        let addresses: &[usize] = if at { &[0] } else { crate::codegen::address_args(name).unwrap_or(&[]) };
        for a in addresses.iter().filter_map(|&i| args.get(i)) {
            if let Some(v) = constant(a, &named, 0).filter(|v| (FROM..TO).contains(v)) {
                found = Some(
                    Error::at(a.pos, format!("`{name}` is given {v:#x}, which is in the stack (0x2_0000_0000 up to 0x2_0004_0000), the compiler's own"))
                        .help("keep data in a local, the heap (from 0x3_0000_0000) or account data"),
                );
                return;
            }
        }
    };
    fn walk(items: &[Item], each: &mut dyn FnMut(&Expr)) {
        for item in items {
            match item {
                Item::Fn(f) => crate::codegen::visit_block(&f.body, each),
                Item::Mod(m) => walk(m.items.as_deref().unwrap_or(&[]), each),
                _ => {}
            }
        }
    }
    walk(items, &mut each);
    found
}

/// The stores (`store_u8` to `store_u128`, `memcpy`) the program's own
/// code makes to a constant address in the heap's last 4 KiB, which the
/// generated code keeps its state in when the program has instructions or
/// loads `#[accounts]` (LANGUAGE.md, the memory map): each a warning.
/// `made_at` are the places generated code was made at, which is exempt.
fn reserved_stores(items: &[Item], made_at: &[Pos]) -> Vec<Error> {
    const FROM: u128 = 0x3_0000_7000;
    const TO: u128 = 0x3_0000_8000;
    fn constant(e: &Expr) -> Option<u128> {
        match &e.kind {
            ExprKind::Int(v, _) => Some(*v),
            ExprKind::Binary(BinOp::Add, a, b) => Some(constant(a)?.checked_add(constant(b)?)?),
            _ => None,
        }
    }
    let mut out = Vec::new();
    let mut each = |e: &Expr| {
        let ExprKind::Call(path, args) = &e.kind else { return };
        let name = path.last().map(String::as_str).unwrap_or("");
        let store = name.starts_with("store_u") || name == "memcpy";
        if !store || made_at.contains(&e.pos) || (path.len() == 2 && path[0] != "sol") || path.len() > 2 {
            return;
        }
        if let Some(at) = args.first().and_then(constant) {
            if (FROM..TO).contains(&at) {
                out.push(
                    Error::at(e.pos, format!("`{name}` writes at {at:#x}, in 0x3_0000_7000 to 0x3_0000_8000, where the generated code keeps instruction arguments, events, loaded accounts and its table"))
                        .help("use the heap below 0x3_0000_7000, or account data"),
                );
            }
        }
    };
    let mut nested = Vec::new();
    for item in items {
        match item {
            Item::Fn(f) => crate::codegen::visit_block(&f.body, &mut each),
            Item::Mod(m) => nested.extend(m.items.as_deref().map_or(Vec::new(), |inner| reserved_stores(inner, made_at))),
            _ => {}
        }
    }
    out.extend(nested);
    out
}

struct Parser {
    tokens: Vec<Token>,
    i: usize,
    /// How deep the tree being built is, roughly: nesting plus operator
    /// chains. Capped, because every later pass walks the tree recursively
    /// and a too-deep tree would overflow the stack (and crash the
    /// playground's browser tab) instead of giving an error.
    depth: usize,
    /// Items an item expanded into, beyond the one it returned.
    pending: Vec<Item>,
    /// For each module being parsed, innermost last: whether it already
    /// has the helpers an `#[accounts]` struct needs.
    helpers: Vec<bool>,
    /// The places generated source was made at (`generated`).
    made_at: Vec<Pos>,
    /// The length of the `&[S; N]` that `ty` read last, as written, for a
    /// parameter to check.
    array_len: Option<(String, u64)>,
    /// With `array_len`: the name its length is, when not a number.
    array_len_name: Option<String>,
    /// In a generic function: its type parameters' names.
    generic_names: Vec<String>,
    /// Whether the file's top level got them.
    top_helpers: bool,
    interface: accounts::Interface,
    /// The file's enums and their variants, wherever they are declared in
    /// it: an enum's name is a type (`u64`) and `match` checks coverage.
    enums: Vec<(String, Vec<String>)>,
    /// Counts `match` expressions, to name their scrutinees.
    matches: usize,
    /// Errors in items already skipped, to report with any later ones.
    errors: Vec<Error>,
    /// The inline modules the parser is in, outermost first.
    mod_path: Vec<String>,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Parser {
        let enums = scan_enums(&tokens);
        Parser { tokens, i: 0, depth: 0, pending: Vec::new(), helpers: Vec::new(), top_helpers: false, interface: Default::default(), enums, matches: 0, errors: Vec::new(), mod_path: Vec::new(), made_at: Vec::new(), array_len: None, array_len_name: None, generic_names: Vec::new() }
    }

    fn is_enum(&self, name: &str) -> bool {
        self.enums.iter().any(|e| e.0 == name)
    }

    /// Parses generated source as items, every token placed at `pos` so that
    /// an error in it points at what it was generated from.
    fn generated(&mut self, src: &str, pos: Pos) -> Result<Vec<Item>, Error> {
        self.made_at.push(pos);
        let mut tokens = crate::lexer::lex(src)?;
        for t in &mut tokens {
            t.pos = pos;
        }
        let mut p = Parser::new(tokens);
        let items = p.items(false)?;
        match Error::several(p.errors) {
            Some(e) => Err(e),
            None => Ok(items),
        }
    }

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

    #[inline(never)]
    fn unexpected(&self, wanted: &str) -> Error {
        let found = match self.peek() {
            Tok::Ident(w) => format!("`{w}`"),
            Tok::Int(v, _) => format!("`{v}`"),
            Tok::Str(_) => "a string".to_string(),
            Tok::Punct(p) => format!("`{p}`"),
            Tok::Other(c) => format!("`{c}`"),
            Tok::Eof => "the end of the file".to_string(),
        };
        let prev = |k: usize| self.i.checked_sub(k).map(|i| &self.tokens[i].tok);
        // A missing `;` at the end of a line: point just after the line's
        // last token, where it goes, not at the start of the next line.
        if wanted.contains("`;`") {
            if let Some(last) = self.i.checked_sub(1).map(|i| &self.tokens[i]) {
                if last.pos.line < self.pos().line {
                    let at = Pos { col: last.pos.col + token_text(&last.tok).chars().count() as u32, ..last.pos };
                    return Error::at(at, format!("expected {wanted}, found {found} on the next line")).help("add a `;` here");
                }
            }
        }
        let e = Error::at(self.pos(), format!("expected {wanted}, found {found}"));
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

    /// After an error in the item that started at token `start`: skips to
    /// the next line that starts an item at that item's column (or to the
    /// end of the enclosing module, a line left of it), so that the items
    /// after it are checked too. Errors there are independent of this one.
    fn skip_to_next_item(&mut self, start: usize, start_pos: Pos) {
        self.i = self.i.max(start + 1).min(self.tokens.len() - 1);
        let mut line = 0;
        while !self.at_eof() {
            let t = &self.tokens[self.i];
            let first_on_line = t.pos.line != line && (self.i == 0 || self.tokens[self.i - 1].pos.line < t.pos.line);
            line = t.pos.line;
            if first_on_line && t.pos.line > start_pos.line {
                if t.pos.col < start_pos.col {
                    return;
                }
                let starts_item = match &t.tok {
                    Tok::Ident(w) => matches!(w.as_str(), "fn" | "struct" | "const" | "enum" | "mod" | "use" | "pub" | "ghost"),
                    Tok::Punct("#") => true,
                    _ => false,
                };
                if starts_item && t.pos.col == start_pos.col {
                    return;
                }
            }
            self.i += 1;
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
                if name == "instruction" {
                    let inside = text.split_once('(').and_then(|(_, r)| r.rsplit_once(')')).map(|(n, _)| n.trim().to_string());
                    let tag = inside.as_deref().and_then(parse_number).filter(|n| *n <= 255);
                    match tag {
                        Some(n) => names.push(format!("instruction={n}")),
                        None => return Err(Error::at(self.pos(), "`#[instruction(N)]` takes a number from 0 to 255")),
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
        self.helpers.push(false);
        while !self.at_eof() && !(inner && self.is_punct("}")) {
            let (start, start_pos, depth) = (self.i, self.pos(), self.depth);
            match self.item() {
                Ok(Some(item)) => items.push(item),
                Ok(None) => {}
                Err(e) => {
                    self.errors.push(e);
                    if self.errors.len() >= crate::error::MAX_ERRORS {
                        break;
                    }
                    self.depth = depth;
                    self.skip_to_next_item(start, start_pos);
                }
            }
            items.append(&mut self.pending);
        }
        if self.helpers.len() == 1 {
            self.top_helpers = self.helpers[0];
        }
        self.helpers.pop();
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
            self.mod_path.push(name.clone());
            let items = self.items(true);
            self.mod_path.pop();
            let items = items?;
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
            if let Some(tag) = f.attrs.iter().find_map(|a| a.strip_prefix("instruction=")) {
                self.instruction(&f, tag.parse().unwrap_or(0))?;
            }
            return Ok(Some(Item::Fn(f)));
        }
        if self.eat_ident("struct") {
            if attrs.iter().any(|a| a == "accounts") {
                return self.accounts_struct(public, pos).map(Some);
            }
            let name = self.ident()?;
            if self.is_punct("<") {
                return Err(Error::at(self.pos(), "generic structs aren't supported yet").help("generic functions are: `fn f<T>(x: &T)`"));
            }
            self.expect_punct("{")?;
            let mut fields = Vec::new();
            while !self.eat_punct("}") {
                let fpos = self.pos();
                self.eat_ident("pub");
                let fname = self.ident()?;
                self.expect_punct(":")?;
                let ty = self.field_ty()?;
                let pubkey = matches!(self.tokens[self.i - 1].tok, Tok::Ident(ref w) if w == "Pubkey");
                fields.push(FieldDef { name: fname, ty, pos: fpos, pubkey });
                if !self.eat_punct(",") {
                    self.expect_punct("}")?;
                    break;
                }
            }
            let packed = attrs.iter().any(|a| a == "repr_packed");
            if attrs.iter().any(|a| a == "event") {
                // Its `emit!` function, after it.
                let src = accounts::event_fn(&name, public, &fields, pos)?;
                let items = self.generated(&src, pos)?;
                self.pending.extend(items);
            }
            return Ok(Some(Item::Struct(StructDef { name, fields, packed, public, pos })));
        }
        if let Tok::Ident(w) = self.peek() {
            let not_yet = match w.as_str() {
                "impl" => Some(("`impl` blocks aren't supported yet", "write a function whose first parameter is `&S` or `&mut S`")),
                "trait" => Some(("traits aren't supported yet", "write the functions for each type")),
                "type" => Some(("type aliases aren't supported yet", "write the type itself")),
                "static" => Some(("`static` items aren't supported", "use a `const`, or keep state in an account")),
                "union" => Some(("unions aren't supported", "use a struct, and read its bytes with `load_*`")),
                "extern" => Some(("`extern` isn't supported", "call another program with `sol::invoke`")),
                "macro_rules" => Some(("macros aren't supported", "write a function")),
                "unsafe" => Some(("`unsafe` isn't needed in Rattle", "`S::at`, `load_*` and `store_*` reach memory directly")),
                _ => None,
            };
            if let Some((what, help)) = not_yet {
                return Err(Error::at(pos, what).help(help));
            }
        }
        if self.eat_ident("enum") {
            let error = attrs.iter().any(|a| a == "error");
            return self.enum_item(public, error, pos).map(Some);
        }
        Err(self.unexpected("`fn`, `const`, `struct`, `enum`, `mod`, `use` or `ghost`"))
    }

    /// `enum E { A, B = 5, C }`: a module `E` of `u64` constants, `E::A` and
    /// so on, numbered from 0 (from 6000 for an `#[error]` enum) or from the
    /// last explicit value. The name `E` is a type, `u64`.
    fn enum_item(&mut self, public: bool, error: bool, pos: Pos) -> Result<Item, Error> {
        let name = self.ident()?;
        self.expect_punct("{")?;
        let mut variants: Vec<(String, u64, Pos)> = Vec::new();
        let mut docs: Vec<(String, String)> = Vec::new();
        let mut next: u128 = if error { 6000 } else { 0 };
        while !self.eat_punct("}") {
            let doc = self.tokens[self.i].doc.clone();
            self.attributes()?;
            let vpos = self.pos();
            let v = self.ident()?;
            if let Some(d) = doc.filter(|_| error) {
                docs.push((v.clone(), d));
            }
            if self.is_punct("(") || self.is_punct("{") {
                return Err(Error::at(self.pos(), format!("`{name}::{v}`: enum variants with data aren't supported yet"))
                    .help("an enum's variants are numbers; keep the data in a struct"));
            }
            if self.eat_punct("=") {
                let neg = self.eat_punct("-");
                match self.bump().tok {
                    Tok::Int(n, _) if !neg => next = n,
                    _ => return Err(Error::at(vpos, format!("`{name}::{v}`: a variant's value is a number from 0 to 2^64 - 1"))),
                }
            }
            if next > u64::MAX as u128 {
                return Err(Error::at(vpos, format!("`{name}::{v}` would be {next}, past the largest `u64`")));
            }
            if variants.iter().any(|x| x.0 == v) {
                return Err(Error::at(vpos, format!("`{name}` has two variants named `{v}`")));
            }
            if let Some(x) = variants.iter().find(|x| x.1 == next as u64) {
                return Err(Error::at(vpos, format!("`{name}::{v}` and `{name}::{}` are both {next}", x.0)));
            }
            variants.push((v, next as u64, vpos));
            next += 1;
            if !self.eat_punct(",") {
                self.expect_punct("}")?;
                break;
            }
        }
        if variants.is_empty() {
            return Err(Error::at(pos, format!("enum `{name}` has no variants")));
        }
        if error {
            self.interface.error_enums.push(name.clone());
            for (v, code, vpos) in &variants {
                // 0 is success; 100 to 2999 are the generated checks'; past
                // 2^32 - 1 a code reads as one of the runtime's own errors.
                if *code == 0 || *code > u32::MAX as u64 {
                    return Err(Error::at(*vpos, format!("`{name}::{v}` is {code}: an error code is 1 to 4294967295")));
                }
                if (100..=2999).contains(code) {
                    return Err(Error::at(*vpos, format!("`{name}::{v}` is {code}, in 100 to 2999, which are reserved for the generated checks"))
                        .help("number program errors from 6000, the default, or below 100"));
                }
                if self.interface.errors.iter().any(|e| e.1 == *code) {
                    return Err(Error::at(*vpos, format!("error code {code} (`{name}::{v}`) is used twice")));
                }
                self.interface.errors.push((v.clone(), *code));
                if let Some((_, d)) = docs.iter().find(|d| d.0 == *v) {
                    self.interface.error_msgs.push((*code, d.clone()));
                }
            }
        }
        let items = variants
            .into_iter()
            .map(|(v, value, vpos)| {
                let value = Expr { kind: ExprKind::Int(value as u128, Some(Type::U64)), pos: vpos };
                Item::Const(ConstDef { name: v, ty: Type::U64, value, public: true, pos: vpos })
            })
            .collect();
        Ok(Item::Mod(ModDef { name, items: Some(items), path: None, public, pos }))
    }

    /// Records an `#[instruction(N)]` function: its first parameter is its
    /// `#[accounts]` struct, the rest its arguments.
    fn instruction(&mut self, f: &FnDef, tag: u8) -> Result<(), Error> {
        if self.helpers.len() != 1 {
            return Err(Error::at(f.pos, "`#[instruction]` functions belong at the top level of the root file"));
        }
        let Some(Type::Struct(accounts, _)) = f.params.first().map(|p| p.ty) else {
            return Err(Error::at(f.pos, format!("`{}`: an instruction's first parameter is its accounts, `&S` for an `#[accounts] struct S`", f.name)));
        };
        if f.ret != Type::U64 {
            return Err(Error::at(f.pos, format!("`{}`: an instruction returns a `u64`: 0, or an error code", f.name)));
        }
        let args = f.params[1..].iter().map(|p| (p.name.clone(), p.ty)).collect();
        let shapes = f.params[1..].iter().map(|p| p.shape.clone()).collect();
        self.interface.instructions.push(accounts::Instr { tag, name: f.name.clone(), accounts: accounts.to_string(), args, shapes, pos: f.pos });
        Ok(())
    }

    /// `#[name(args)]` attributes of an `#[accounts]` field: name, the text
    /// inside the parentheses, and where.
    fn field_attributes(&mut self) -> Result<Vec<(String, String, Pos)>, Error> {
        let mut out = Vec::new();
        while self.is_punct("#") {
            let pos = self.pos();
            self.bump();
            if !self.is_punct("[") {
                return Err(self.unexpected("`[`"));
            }
            let text = self.skip_group()?;
            let inner = text.trim();
            let inner = inner.strip_prefix('[').unwrap_or(inner);
            let inner = inner.strip_suffix(']').unwrap_or(inner).trim();
            let (name, args) = match inner.split_once('(') {
                Some((n, rest)) => (n.trim().to_string(), rest.trim_end().strip_suffix(')').unwrap_or(rest).trim().to_string()),
                None => (inner.to_string(), String::new()),
            };
            out.push((name, args, pos));
        }
        Ok(out)
    }

    /// `#[accounts] struct S { #[signer] user: Account, pool: Account<Pool>, .. }`,
    /// after `struct`: the items it expands into.
    fn accounts_struct(&mut self, public: bool, pos: Pos) -> Result<Item, Error> {
        let name = self.ident()?;
        self.expect_punct("{")?;
        let mut fields: Vec<accounts::AccField> = Vec::new();
        while !self.eat_punct("}") {
            let attrs = self.field_attributes()?;
            let fpos = self.pos();
            self.eat_ident("pub");
            let fname = self.ident()?;
            self.expect_punct(":")?;
            let tpos = self.pos();
            let ty = self.ident()?;
            if ty != "Account" {
                return Err(Error::at(tpos, format!("an `#[accounts]` field is an `Account` or an `Account<T>`, not a `{ty}`")));
            }
            let data = if self.eat_punct("<") {
                let mut t = self.ident()?;
                while self.eat_punct("::") {
                    t = format!("{t}::{}", self.ident()?);
                }
                self.expect_punct(">")?;
                Some(t)
            } else {
                None
            };
            if fields.iter().any(|f| f.name == fname) {
                return Err(Error::at(fpos, format!("`{name}` has two accounts named `{fname}`")));
            }
            let owner = if data.is_some() { accounts::Owner::Program } else { accounts::Owner::Any };
            let mut f = accounts::AccField {
                name: fname,
                data,
                signer: false,
                writable: false,
                owner,
                address: None,
                discriminator: None,
                init: false,
                payer: None,
                space: None,
                close: None,
                has_one: Vec::new(),
                constraints: Vec::new(),
                realloc: None,
                seeds: None,
                token: None,
                mint: false,
                no_extensions: false,
                pos: fpos,
            };
            let attrs_owner = attrs.iter().any(|(a, _, _)| a == "owner");
            for (a, args, apos) in attrs {
                let quoted = || args.strip_prefix('"').and_then(|s| s.strip_suffix('"')).map(str::to_string);
                match a.as_str() {
                    "signer" => f.signer = true,
                    "writable" | "mut" => f.writable = true,
                    "init" if args.is_empty() => f.init = true,
                    "init" => {
                        f.init = true;
                        for part in split_args(&args) {
                            match part.split_once('=').map(|(k, v)| (k.trim(), v.trim().to_string())) {
                                Some(("payer", v)) if !v.is_empty() && v.chars().all(|c| c.is_alphanumeric() || c == '_') => f.payer = Some(v),
                                Some(("space", v)) if !v.is_empty() && v.chars().all(|c| c.is_alphanumeric() || " _:+*()".contains(c)) => f.space = Some(v),
                                _ => return Err(Error::at(apos, "`#[init(..)]` takes `payer = account` and `space = bytes`")),
                            }
                        }
                        if f.payer.is_none() {
                            return Err(Error::at(apos, "`#[init(..)]` creates the account: it needs `payer = account`"));
                        }
                    }
                    "owner" if args == "program" => f.owner = accounts::Owner::Program,
                    "owner" => {
                        let text = quoted().ok_or_else(|| Error::at(apos, "`#[owner(..)]` takes `program` or a base58 address in quotes"))?;
                        let words = accounts::base58(&text, apos)?;
                        f.owner = accounts::Owner::Key(text, words);
                    }
                    "address" => {
                        let text = quoted().ok_or_else(|| Error::at(apos, "`#[address(..)]` takes a base58 address in quotes"))?;
                        let words = accounts::base58(&text, apos)?;
                        f.address = Some((text, words));
                    }
                    "discriminator" => {
                        let d = parse_number(&args).ok_or_else(|| Error::at(apos, "`#[discriminator(N)]` takes a number"))?;
                        if d == 0 {
                            return Err(Error::at(apos, "a discriminator can't be 0: every new, zeroed account would pass as initialized"));
                        }
                        f.discriminator = Some(d);
                    }
                    "seeds" => {
                        let mut seeds = Vec::new();
                        for part in split_args(&args) {
                            // `args . seed`, as the attribute's tokens print, is `args.seed`.
                            let part = if part.starts_with('"') { part } else { part.split_whitespace().collect::<String>() };
                            let seed = match part.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                                Some(text) if text.contains(['\\', '"']) => return Err(Error::at(apos, "a seed is plain text, without escapes")),
                                Some(text) if text.len() <= 32 => accounts::Seed::Str(text.to_string()),
                                Some(_) => return Err(Error::at(apos, "a seed is at most 32 bytes")),
                                None if !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_') => accounts::Seed::Account(part),
                                None if part.strip_prefix("args.").is_some_and(|a| !a.is_empty() && a.chars().all(|c| c.is_alphanumeric() || c == '_')) => {
                                    accounts::Seed::Arg(part["args.".len()..].to_string())
                                }
                                None => return Err(Error::at(apos, "`#[seeds(..)]` takes strings in quotes, the names of other accounts and instruction arguments as `args.name`")),
                            };
                            seeds.push(seed);
                        }
                        // The bump is one more: the runtime takes 16 in all.
                        if seeds.is_empty() || seeds.len() > 15 {
                            return Err(Error::at(apos, "`#[seeds(..)]` takes 1 to 15 seeds, leaving room for the bump"));
                        }
                        f.seeds = Some(seeds);
                    }
                    "close" => match args.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
                        Some(("to", v)) if !v.is_empty() && v.chars().all(|c| c.is_alphanumeric() || c == '_') => f.close = Some(v.to_string()),
                        _ => return Err(Error::at(apos, "`#[close(..)]` takes `to = account`, which receives the lamports")),
                    },
                    "has_one" | "constraint" => {
                        // The condition, then the error after the last
                        // top-level comma, if it is a path.
                        let mut depth = 0i32;
                        let mut cut = None;
                        for (i, c) in args.char_indices() {
                            match c {
                                '(' | '[' | '{' => depth += 1,
                                ')' | ']' | '}' => depth -= 1,
                                ',' if depth == 0 => cut = Some(i),
                                _ => {}
                            }
                        }
                        let (head, err) = match cut {
                            Some(i) => (args[..i].trim().to_string(), Some(args[i + 1..].split_whitespace().collect::<String>())),
                            None => (args.trim().to_string(), None),
                        };
                        if let Some(e) = &err {
                            if !e.contains("::") || !e.chars().all(|c| c.is_alphanumeric() || c == '_' || c == ':') {
                                return Err(Error::at(apos, format!("`#[{a}(..)]`: after the comma comes an error, such as `MyError::Denied`")));
                            }
                        }
                        if head.is_empty() {
                            return Err(Error::at(apos, format!("`#[{a}(..)]` needs {}", if a == "has_one" { "a field's name" } else { "a condition" })));
                        }
                        if a == "has_one" {
                            if !head.chars().all(|c| c.is_alphanumeric() || c == '_') {
                                return Err(Error::at(apos, "`#[has_one(..)]` takes the name of a field of the account's data, which is also the name of an account"));
                            }
                            f.has_one.push((head, err));
                        } else {
                            f.constraints.push((head, err));
                        }
                    }
                    "realloc" => {
                        let (mut space, mut payer, mut zero) = (None, None, false);
                        for part in split_args(&args) {
                            match part.split_once('=').map(|(k, v)| (k.trim(), v.trim().to_string())) {
                                Some(("payer", v)) if !v.is_empty() && v.chars().all(|c| c.is_alphanumeric() || c == '_') => payer = Some(v),
                                Some(("space", v)) if !v.is_empty() && v.chars().all(|c| c.is_alphanumeric() || " _:+*()".contains(c)) => space = Some(v),
                                None if part == "zero" => zero = true,
                                _ => return Err(Error::at(apos, "`#[realloc(..)]` takes `space = bytes`, `payer = account` and `zero`")),
                            }
                        }
                        match (space, payer) {
                            (Some(s), Some(p)) => f.realloc = Some((s, p, zero)),
                            _ => return Err(Error::at(apos, "`#[realloc(..)]` needs `space = bytes` and `payer = account`")),
                        }
                    }
                    "mint" if args.is_empty() => f.mint = true,
                    "mint" if args == "no_extensions" => {
                        f.mint = true;
                        f.no_extensions = true;
                    }
                    "token" => {
                        let mut check = accounts::TokenCheck::default();
                        for part in split_args(&args) {
                            match part.split_once('=').map(|(k, v)| (k.trim(), v.trim().to_string())) {
                                Some(("mint", v)) => check.mint = Some(v),
                                Some(("authority", v)) => check.authority = Some(v),
                                None if part == "allow_frozen" => check.allow_frozen = true,
                                None if part == "no_extensions" => f.no_extensions = true,
                                _ => return Err(Error::at(apos, "`#[token(..)]` takes `mint = account`, `authority = account`, `allow_frozen` and `no_extensions`")),
                            }
                        }
                        f.token = Some(check);
                    }
                    other => {
                        return Err(Error::at(apos, format!("an `#[accounts]` field has no `#[{other}]`"))
                            .maybe_help(crate::error::did_you_mean(other, ["signer", "writable", "owner", "address", "discriminator", "init", "seeds", "token", "mint", "close", "has_one", "constraint", "realloc"])));
                    }
                }
            }
            if f.payer.is_some() && attrs_owner {
                return Err(Error::at(fpos, format!("`{}`: `#[owner(..)]` can't go with `#[init(payer = ..)]`, which makes this program its owner", f.name)));
            }
            if f.init && (f.data.is_none() || !f.writable) {
                return Err(Error::at(fpos, format!("`{}`: `#[init]` is for a `#[writable]` `Account<T>`, whose discriminator it writes", f.name)));
            }
            if f.init && !f.signer && f.seeds.is_none() {
                return Err(Error::at(fpos, format!("`{}`: `#[init]` needs `#[signer]` or `#[seeds(..)]`", f.name)).help(
                    "else anyone could initialize an account created but not yet initialized: a new keypair account signs, and is created in the same transaction; a PDA is the address of its seeds",
                ));
            }
            if (f.token.is_some() || f.mint) && f.data.is_some() {
                return Err(Error::at(fpos, format!("`{}`: a token account or mint is an `Account`, its data the token program's", f.name)));
            }
            fields.push(f);
            if !self.eat_punct(",") {
                self.expect_punct("}")?;
                break;
            }
        }
        let mut src = String::new();
        let first_here = !self.helpers.last().copied().unwrap_or(true);
        if first_here {
            src.push_str(&accounts::helpers(public));
            if let Some(h) = self.helpers.last_mut() {
                *h = true;
            }
        }
        src.push_str(&accounts::expand(&name, public, &fields, pos)?);
        // Known by its path in the file: `b::Ctx` in `mod b { .. }`.
        let full = self.mod_path.iter().chain([&name]).cloned().collect::<Vec<_>>().join("::");
        self.interface.structs.push(accounts::AccStruct { name: full, fields });
        let mut items = self.generated(&src, pos)?;
        let first = items.remove(0);
        self.pending.extend(items);
        Ok(first)
    }

    fn function(&mut self, attrs: Vec<String>, pos: Pos) -> Result<FnDef, Error> {
        let name = self.ident()?;
        // `<T, U, const N: usize>`: no bounds, as there are no traits.
        let (mut generics, mut consts) = (Vec::new(), Vec::new());
        if self.eat_punct("<") {
            while !self.is_punct(">") {
                let gpos = self.pos();
                let is_const = self.eat_ident("const");
                let g = self.ident()?;
                if is_const {
                    self.expect_punct(":")?;
                    let t = self.ident()?;
                    if !matches!(t.as_str(), "usize" | "u64") {
                        return Err(Error::at(gpos, format!("`const {g}: {t}`: a const parameter is a `usize`")));
                    }
                } else if self.is_punct(":") {
                    return Err(Error::at(gpos, format!("`{g}` has a bound, and there are no traits"))
                        .help(format!("write `{g}` alone: what the function does with it is checked for each type it is used with")));
                }
                if !g.starts_with(|c: char| c.is_ascii_uppercase()) {
                    return Err(Error::at(gpos, format!("a generic parameter's name starts with a capital: `{}`", g.to_uppercase())));
                }
                if generics.contains(&g) {
                    return Err(Error::at(gpos, format!("`{g}` is a parameter twice")));
                }
                generics.push(g);
                consts.push(is_const);
                if !self.eat_punct(",") {
                    break;
                }
            }
            self.close_angle()?;
            if let Some(a) = attrs.iter().find(|a| a.starts_with("instruction") || *a == "entrypoint") {
                return Err(Error::at(pos, format!("a `#[{}]` function can't be generic: it is called with bytes, not types", a.split(['(', '=']).next().unwrap_or(a))));
            }
        }
        self.expect_punct("(")?;
        self.generic_names = generics.iter().zip(&consts).filter(|g| !*g.1).map(|g| g.0.clone()).collect();
        let r = self.function_rest(name, attrs, pos, generics, consts);
        self.generic_names.clear();
        r
    }

    fn function_rest(&mut self, name: String, attrs: Vec<String>, pos: Pos, generics: Vec<String>, consts: Vec<bool>) -> Result<FnDef, Error> {
        let mut params = Vec::new();
        // `&[S; N]` parameters, to check their length on entry.
        let mut sized = Vec::new();
        while !self.eat_punct(")") {
            let ppos = self.pos();
            let pmut = self.eat_ident("mut");
            let pname = self.ident()?;
            self.expect_punct(":")?;
            self.array_len = None;
            let (ty, shape) = self.param_type()?;
            // `mut p: S`: the function's own copy, which it can change.
            let ty = match ty {
                Type::Val(s, _) if pmut => Type::Val(s, true),
                t => t,
            };
            if let Some((written, n)) = self.array_len.take() {
                // `&[T; N]` with `N` a name: a const parameter, or a `const`.
                let len = match self.array_len_name.take() {
                    Some(g) => Expr { kind: ExprKind::Path(vec![g]), pos: ppos },
                    None => Expr { kind: ExprKind::Int(n as u128, Some(Type::U64)), pos: ppos },
                };
                sized.push((pname.clone(), written, len, ppos));
            }
            params.push(Param { name: pname, ty, shape, mutable: pmut, pos: ppos });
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
        let mut body = self.block()?;
        // `sol::__assert(xs.len() == N, "..")` for each, first.
        for (k, (pname, written, n, ppos)) in sized.into_iter().enumerate() {
            let e = |kind| Expr { kind, pos: ppos };
            let len = e(ExprKind::MethodCall(Box::new(e(ExprKind::Path(vec![pname.clone()]))), "len".into(), vec![]));
            let test = e(ExprKind::Binary(BinOp::Eq, Box::new(len), Box::new(n)));
            let msg = e(ExprKind::Str(format!("`{pname}` is a `{written}` but has another length").into_bytes()));
            let call = e(ExprKind::Call(vec!["sol".into(), "__assert".into()], vec![test, msg]));
            self.made_at.push(ppos);
            body.stmts.insert(k, Stmt::Expr(call));
        }
        Ok(FnDef { name, params, ret, body, attrs, contracts, public: false, pos, generics, consts, origin: None })
    }

    /// A struct field's type: an integer, `bool`, or `[u8; N]`.
    fn field_ty(&mut self) -> Result<FieldTy, Error> {
        let pos = self.pos();
        if self.is_punct("(") {
            return Err(Error::at(pos, "a struct field can't be a tuple: a tuple has no layout in memory")
                .help("use a struct of its elements, or one field for each"));
        }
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
            let mut inner = self.ident()?;
            while self.eat_punct("::") {
                inner = format!("{inner}::{}", self.ident()?);
            }
            self.expect_punct(";")?;
            let n = match self.bump().tok {
                Tok::Int(n, _) => n,
                _ => return Err(Error::at(pos, "an array field's length must be a number")),
            };
            self.expect_punct("]")?;
            if n == 0 || n > 10240 {
                return Err(Error::at(pos, "an array field holds 1 to 10,240 bytes"));
            }
            let n = n as u64;
            let elem = if self.is_enum(&inner) { Some(Type::U64) } else { Type::from_name(&inner) };
            let ft = match elem {
                Some(Type::U8) => FieldTy::Bytes(n),
                Some(t) if t.is_int() || t == Type::Bool => FieldTy::Array(t, n),
                Some(t) => return Err(Error::at(pos, format!("`[{}; N]` fields are not supported: an array holds integers, `bool`s, `Pubkey`s or structs", t.name()))),
                None if inner == "Pubkey" => FieldTy::Keys(n),
                None => FieldTy::Structs(Type::struct_ref(&inner, false), n, 0, 0),
            };
            if ft.size() > 10240 {
                return Err(Error::at(pos, "an array field holds 1 to 10,240 bytes"));
            }
            return Ok(ft);
        }
        let mut name = self.ident()?;
        let mut full = name.clone();
        while self.eat_punct("::") {
            name = self.ident()?;
            full = format!("{full}::{name}");
        }
        if name == "List" && self.eat_punct("<") {
            return self.list_field(pos);
        }
        if self.is_enum(&name) {
            return Ok(FieldTy::Scalar(Type::U64));
        }
        if name == "Pubkey" {
            return Ok(FieldTy::Bytes(32));
        }
        match Type::from_name(&name) {
            Some(t) if t.is_int() || t == Type::Bool => Ok(FieldTy::Scalar(t)),
            Some(t) => Err(Error::at(pos, format!("a field can't be a `{}`: use an integer, `bool`, `[T; N]`, `List<T, N>`, a struct or `&Struct`", t.name()))),
            // Another struct, held in place.
            None => Ok(FieldTy::Embed(Type::struct_ref(&full, false), 0, 0)),
        }
    }

    /// `List<T, N>`, after the `<`: a `u32` length and room for N `T`s.
    fn list_field(&mut self, pos: Pos) -> Result<FieldTy, Error> {
        let mut inner = self.ident()?;
        while self.eat_punct("::") {
            inner = format!("{inner}::{}", self.ident()?);
        }
        self.expect_punct(",")?;
        let n = match self.bump().tok {
            Tok::Int(n, _) if (1..=10240).contains(&n) => n as u64,
            _ => return Err(Error::at(pos, "a `List`'s capacity is a number from 1 to 10,240")),
        };
        self.close_angle()?;
        let elem = if self.is_enum(&inner) { Some(Type::U64) } else { Type::from_name(&inner) };
        let ft = match elem {
            Some(t) if t.is_int() || t == Type::Bool => {
                let s = FieldTy::Scalar(t);
                FieldTy::List(t, n, s.size(), s.align())
            }
            Some(t) => return Err(Error::at(pos, format!("a `List` holds integers, `bool`s, `Pubkey`s or structs, not `{}`s", t.name()))),
            None if inner == "Pubkey" => FieldTy::List(Type::Bytes, n, 32, 1),
            None => FieldTy::List(Type::struct_ref(&inner, false), n, 0, 0),
        };
        if ft.size() > 10240 {
            return Err(Error::at(pos, "a `List` holds at most 10,240 bytes"));
        }
        Ok(ft)
    }

    fn ty(&mut self) -> Result<Type, Error> {
        let pos = self.pos();
        if self.eat_punct("(") {
            if self.eat_punct(")") {
                return Ok(Type::Unit);
            }
            // `(T)` is `T`; `(A, B, ..)` a tuple.
            let mut types = vec![self.ty()?];
            while self.eat_punct(",") {
                if self.is_punct(")") {
                    break;
                }
                types.push(self.ty()?);
            }
            self.expect_punct(")")?;
            if types.len() == 1 {
                return Ok(types[0]);
            }
            let t = Type::tuple(types);
            // A generic function's `T` is checked in each instance.
            let generic = matches!(t, Type::Tuple(ts) if ts.iter().any(|e| matches!(e, Type::Val(g, _) if self.generic_names.iter().any(|n| n == g))));
            if !generic && !Type::tuple_ok(t) {
                return Err(Error::at(pos, format!("`{}`: a tuple holds integers, `bool`s and struct references, at most 4 words (a 128-bit integer takes 2)", t.name())));
            }
            return Ok(t);
        }
        if self.eat_punct("&") {
            let mut_slice = self.is_ident("mut") && matches!(self.tokens.get(self.i + 1).map(|t| &t.tok), Some(Tok::Punct("[")));
            if mut_slice {
                self.i += 1;
            }
            if self.eat_punct("[") {
                let mut inner = self.ident()?;
                while self.eat_punct("::") {
                    inner = format!("{inner}::{}", self.ident()?);
                }
                let builtin = Type::from_name(&inner).is_some();
                if self.eat_punct(";") {
                    // `&[T; N]` is a slice of them whose length is checked to
                    // be N when the function starts.
                    match self.bump().tok {
                        Tok::Int(n, _) => self.array_len = Some((format!("&{}[{inner}; {n}]", if mut_slice { "mut " } else { "" }), n as u64)),
                        // A const parameter's name, or a `const`'s.
                        Tok::Ident(g) if g.starts_with(|c: char| c.is_ascii_uppercase()) => {
                            self.array_len = Some((format!("&{}[{inner}; {g}]", if mut_slice { "mut " } else { "" }), 0));
                            self.array_len_name = Some(g);
                        }
                        _ => return Err(Error::at(pos, "an array's length must be a number")),
                    }
                }
                self.expect_punct("]")?;
                if mut_slice && (builtin || inner == "Pubkey") {
                    return Err(Error::at(pos, format!("`&mut [{inner}]` isn't supported: a slice of integers or `Pubkey`s is read only")));
                }
                return Ok(match Type::from_name(&inner) {
                    Some(t) => Type::slice(t),
                    None if inner == "Pubkey" => Type::Slice(&Type::Bytes),
                    // A slice of structs: each element a `&S` (`&mut S`).
                    None => Type::slice(Type::struct_ref(&inner, mut_slice)),
                });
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
        let mut name = self.ident()?;
        let mut full = name.clone();
        while self.eat_punct("::") {
            name = self.ident()?;
            full = format!("{full}::{name}");
            let value = name.starts_with(|c: char| c.is_ascii_uppercase());
            if !self.is_punct("::") && !self.is_enum(&name) && !value {
                return Err(Error::at(pos, format!("type `{name}` is not supported yet")));
            }
        }
        if self.is_enum(&name) {
            return Ok(Type::U64);
        }
        if name == "Option" && self.eat_punct("<") {
            let inner = self.ty()?;
            self.close_angle()?;
            return option_of(inner, pos);
        }
        // An address: 32 bytes, as a `&[u8]`.
        if name == "Pubkey" {
            return Ok(Type::Bytes);
        }
        // A struct value; the code generator checks the struct exists.
        let known = matches!(name.as_str(), "String" | "Result" | "Vec" | "Option" | "Self" | "Box" | "HashMap");
        if name.starts_with(|c: char| c.is_ascii_uppercase()) && !known && !self.is_punct("<") {
            return Ok(Type::Val(Box::leak(full.into_boxed_str()), false));
        }
        Type::from_name(&name).ok_or_else(|| {
            let e = Error::at(pos, format!("type `{name}` is not supported yet"));
            match name.as_str() {
                "usize" | "isize" => e.help("use `u64`, the machine word"),
                "String" => e.help("use `&str`"),
                "Result" => e.help("return a `u64`: 0 for success, or an error code"),
                "Vec" => e.help("a `Vec<T>` is only an `#[instruction]` argument; elsewhere use a slice, `&[T]`"),
                _ => e.maybe_help(crate::error::did_you_mean(&name, ["u8", "u16", "u32", "u64", "u128", "bool"])),
            }
        })
    }

    /// A parameter's type, and its layout as an `#[instruction]` argument:
    /// also `[u8; N]` (a `&[u8]` of length N), `Pubkey` and `Vec<T>`.
    fn param_type(&mut self) -> Result<(Type, ArgShape), Error> {
        let pos = self.pos();
        if self.eat_punct("[") {
            let inner = self.ident()?;
            self.expect_punct(";")?;
            let n = match self.peek().clone() {
                Tok::Int(n, None) if n > 0 && n <= 10_240 => {
                    self.bump();
                    n as u64
                }
                _ => return Err(self.unexpected("a length from 1 to 10240")),
            };
            self.expect_punct("]")?;
            if inner != "u8" {
                return Err(Error::at(pos, format!("`[{inner}; N]` can't be a parameter")).help("a parameter can be `[u8; N]` (read as a `&[u8]`), or a slice `&[T]`"));
            }
            return Ok((Type::Bytes, ArgShape::ByteArray(n)));
        }
        if self.is_ident("Vec") && matches!(self.peek_at(1), Tok::Punct("<")) {
            self.bump();
            self.bump();
            // `Vec<S>`: the structs themselves, each read through a `&S`.
            let bare_struct = matches!(self.peek(), Tok::Ident(w) if Type::from_name(w).is_none() && !matches!(w.as_str(), "Pubkey" | "Option" | "Vec") && !self.is_enum(w));
            let (t, shape) = if bare_struct {
                let mut name = self.ident()?;
                while self.eat_punct("::") {
                    name = format!("{name}::{}", self.ident()?);
                }
                (Type::struct_ref(&name, false), ArgShape::Struct(name))
            } else {
                self.param_type()?
            };
            self.close_angle()?;
            let ok = matches!(shape, ArgShape::Int(_) | ArgShape::Pubkey | ArgShape::Struct(_));
            if !ok {
                return Err(Error::at(pos, format!("`Vec<{}>`: a `Vec`'s elements are integers, `bool`s, `Pubkey`s or structs", t.name())));
            }
            let elem = match (t, &shape) {
                (Type::Bytes, ArgShape::Pubkey) => Type::Slice(&Type::Bytes),
                (t, _) => Type::slice(t),
            };
            return Ok((elem, if t == Type::U8 { ArgShape::Bytes } else { ArgShape::Vec(Box::new(shape)) }));
        }
        if self.is_ident("Option") && matches!(self.peek_at(1), Tok::Punct("<")) {
            self.bump();
            self.bump();
            let (t, shape) = self.param_type()?;
            self.close_angle()?;
            return Ok((option_of(t, pos)?, ArgShape::Option(Box::new(shape))));
        }
        let is_pubkey = self.is_ident("Pubkey");
        let t = self.ty()?;
        let shape = match t {
            Type::Bytes if is_pubkey => ArgShape::Pubkey,
            Type::Bytes => ArgShape::Bytes,
            Type::Str => ArgShape::Str,
            Type::Struct(s, false) => ArgShape::Struct(s.to_string()),
            t if t.is_int() || t == Type::Bool => ArgShape::Int(t),
            _ => ArgShape::Other,
        };
        Ok((t, shape))
    }

    /// `<A, 4, B>` after `f::`: types, and numbers (or `{ expression }`)
    /// for const parameters.
    fn generic_args(&mut self) -> Result<Vec<GenericArg>, Error> {
        self.expect_punct("<")?;
        let mut out = Vec::new();
        while !self.is_punct(">") && !self.is_punct(">>") {
            let pos = self.pos();
            if let Tok::Int(v, _) = self.peek().clone() {
                self.bump();
                out.push(GenericArg::Const(Expr { kind: ExprKind::Int(v, Some(Type::U64)), pos }));
            } else if self.eat_punct("{") {
                let e = self.expr()?;
                self.expect_punct("}")?;
                out.push(GenericArg::Const(e));
            } else {
                out.push(GenericArg::Type(self.ty()?));
            }
            if !self.eat_punct(",") {
                break;
            }
        }
        self.close_angle()?;
        Ok(out)
    }

    /// The `>` that closes `<..>`, also as the first half of a `>>`.
    fn close_angle(&mut self) -> Result<(), Error> {
        if self.is_punct(">>") {
            self.tokens[self.i].tok = Tok::Punct(">");
            return Ok(());
        }
        self.expect_punct(">")
    }

    /// `if let PATTERN = value { .. } else ..` and `while let`, for an
    /// `Option`: as blocks of plain `if`, `loop` and `let`. PATTERN is
    /// `Some(x)`, `Some(mut x)`, `Some(_)` or `None`.
    fn if_let(&mut self, is_while: bool) -> Result<Expr, Error> {
        let pos = self.pos();
        self.bump(); // if / while
        self.bump(); // let
        let ppos = self.pos();
        let pat = self.ident()?;
        let binding = match pat.as_str() {
            "Some" => {
                self.expect_punct("(")?;
                let mutable = self.eat_ident("mut");
                let name = self.ident()?;
                self.expect_punct(")")?;
                Some((name, mutable))
            }
            "None" => None,
            _ => {
                return Err(Error::at(ppos, format!("`{} let` matches an `Option`: `Some(x)` or `None`, not `{pat}`", if is_while { "while" } else { "if" })));
            }
        };
        self.expect_punct("=")?;
        let value = self.cond()?;
        let body = self.block()?;
        let hidden = format!("__opt{}_{}", pos.line, pos.col);
        let path = |p: Pos| Expr { kind: ExprKind::Path(vec![hidden.clone()]), pos: p };
        let test = Expr { kind: ExprKind::MethodCall(Box::new(path(pos)), if binding.is_some() { "is_some" } else { "is_none" }.into(), vec![]), pos };
        let mut inner = body;
        if let Some((name, mutable)) = binding.filter(|b| b.0 != "_") {
            let init = Expr { kind: ExprKind::MethodCall(Box::new(path(ppos)), "__some".into(), vec![]), pos: ppos };
            inner.stmts.insert(0, Stmt::Let { name, mutable, ty: None, init, pos: ppos });
        }
        let bind = Stmt::Let { name: hidden.clone(), mutable: false, ty: None, init: value, pos };
        if is_while {
            // loop { let t = value; if test { body } else { break; } }
            let brk = Block { stmts: vec![Stmt::Expr(Expr { kind: ExprKind::Break, pos })], tail: None, pos };
            let els = Expr { kind: ExprKind::Block(brk), pos };
            let step = Expr { kind: ExprKind::If(Box::new(test), inner, Some(Box::new(els))), pos };
            let body = Block { stmts: vec![bind, Stmt::Expr(step)], tail: None, pos };
            return Ok(Expr { kind: ExprKind::Loop(body), pos });
        }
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
        let branch = Expr { kind: ExprKind::If(Box::new(test), inner, els), pos };
        Ok(Expr { kind: ExprKind::Block(Block { stmts: vec![bind], tail: Some(Box::new(branch)), pos }), pos })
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
            if self.is_ident("let") && matches!(self.peek_at(1), Tok::Punct("(")) {
                // `let (a, mut b, _) = value;`: the tuple in a hidden
                // local, then each name its element.
                let lpos = self.pos();
                self.bump();
                self.bump();
                let mut names = Vec::new();
                while !self.eat_punct(")") {
                    let mutable = self.eat_ident("mut");
                    let name = self.ident()?;
                    names.push((name, mutable));
                    if !self.eat_punct(",") {
                        self.expect_punct(")")?;
                        break;
                    }
                }
                let ty = if self.eat_punct(":") { Some(self.ty()?) } else { None };
                self.expect_punct("=")?;
                let init = self.expr()?;
                self.expect_punct(";")?;
                let tmp = format!("__tuple{}", self.matches);
                self.matches += 1;
                stmts.push(Stmt::Let { name: tmp.clone(), mutable: false, ty, init, pos: lpos });
                for (i, (name, mutable)) in names.into_iter().enumerate() {
                    if name == "_" {
                        continue;
                    }
                    let base = Expr { kind: ExprKind::Path(vec![tmp.clone()]), pos: lpos };
                    let init = Expr { kind: ExprKind::Field(Box::new(base), i.to_string()), pos: lpos };
                    stmts.push(Stmt::Let { name, mutable, ty: None, init, pos: lpos });
                }
                continue;
            }
            if self.is_ident("let") {
                let lpos = self.pos();
                self.bump();
                let mutable = self.eat_ident("mut");
                let name = self.ident()?;
                // `let a: [T; N] = ..`: the element type, and the length,
                // which must agree with the value's.
                let mut array_len = None;
                let ty = if !self.eat_punct(":") {
                    None
                } else if self.is_punct("[") {
                    self.bump();
                    let t = self.ty()?;
                    self.expect_punct(";")?;
                    let n = match self.peek().clone() {
                        Tok::Int(n, None) => {
                            self.bump();
                            n
                        }
                        _ => return Err(self.unexpected("the array's length, a number")),
                    };
                    self.expect_punct("]")?;
                    array_len = Some(n);
                    Some(t)
                } else {
                    Some(self.ty()?)
                };
                self.expect_punct("=")?;
                let init = self.expr()?;
                self.expect_punct(";")?;
                let given = match &init.kind {
                    ExprKind::Array(v) => Some(Some(v.len() as u128)),
                    ExprKind::Repeat(_, n) => Some(match n.kind {
                        ExprKind::Int(n, _) => Some(n),
                        _ => None,
                    }),
                    _ => None,
                };
                match (array_len, given) {
                    (Some(want), Some(Some(n))) if want != n => {
                        return Err(Error::at(init.pos, format!("`{name}` is declared with {want} elements but is given {n}")));
                    }
                    (Some(_), None) => return Err(Error::at(init.pos, format!("`{name}` is declared as an array but is given something else"))),
                    (None, Some(_)) if ty.is_some() => {
                        return Err(Error::at(init.pos, format!("`{name}` is declared as one value but is given an array")).help("declare it `[T; N]`"))
                    }
                    _ => {}
                }
                stmts.push(Stmt::Let { name, mutable, ty, init, pos: lpos });
                continue;
            }
            // As in Rust, a statement that starts with `if`, a loop or a
            // block ends with it (method calls aside): `if c { .. }` then
            // `*r = v` on the next line is two statements, not a product.
            let block_like = matches!(self.peek(), Tok::Ident(w) if matches!(w.as_str(), "if" | "while" | "loop" | "for" | "match")) || self.is_punct("{");
            let saved = (self.i, self.pending.len(), self.made_at.len(), self.matches, self.errors.len());
            let mut e = if block_like { self.postfix()? } else { self.expr()? };
            // `{ .. }.f = v`: a block reached into, which goes on as an
            // expression; parsed again, whole.
            if block_like && !ends_with_block(&e) && !self.is_punct(";") && !self.is_punct("}") {
                self.i = saved.0;
                self.pending.truncate(saved.1);
                self.made_at.truncate(saved.2);
                self.matches = saved.3;
                self.errors.truncate(saved.4);
                e = self.expr()?;
            }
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
        // Precedence climbing: an operand, then each operator at `level` or
        // tighter, its right side parsed one level tighter, so operators of
        // one level associate to the left. One frame per operand, not one
        // per level, keeps deep nesting within a small stack (WebAssembly's).
        let mut lhs = self.cast()?;
        let mut compared = false;
        loop {
            let found = LEVELS.iter().enumerate().skip(level).find_map(|(l, ops)| ops.iter().find(|(p, _)| self.is_punct(p)).map(|&(_, op)| (l, op)));
            let Some((l, op)) = found else { break };
            // Comparisons don't chain, as in Rust: `a < b < c` stops here.
            if op.is_comparison() && compared {
                break;
            }
            self.deeper()?;
            let pos = self.pos();
            self.bump();
            let rhs = self.binary(l + 1)?;
            // What binds looser than a comparison ends the chain of them.
            compared = op.is_comparison() || (compared && l > 2);
            lhs = Expr { kind: ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)), pos };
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
        if self.eat_punct("*") {
            self.deeper()?;
            let e = self.unary()?;
            return Ok(Expr { kind: ExprKind::Unary(UnOp::Deref, Box::new(e)), pos });
        }
        if self.is_punct("&") && matches!(self.peek_at(1), Tok::Ident(w) if w == "mut") {
            // `&mut x`: a reference that can change what it points at.
            self.bump();
            self.bump();
            self.deeper()?;
            let e = self.unary()?;
            return Ok(Expr { kind: ExprKind::Unary(UnOp::Ref(true), Box::new(e)), pos });
        }
        if self.is_punct("&") {
            // `&expr` borrows; slices, string literals and struct
            // references are already references, and a struct value read
            // through `&` is as good as a copy (nothing can change it
            // while the borrow lasts).
            self.bump();
            self.deeper()?;
            return self.unary();
        }
        self.postfix()
    }

    /// `S { a: x, b, .. }` after its name: each field once, `b` short
    /// for `b: b`.
    fn struct_lit(&mut self, name: String, pos: Pos) -> Result<Expr, Error> {
        self.expect_punct("{")?;
        let mut fields: Vec<(String, Expr)> = Vec::new();
        while !self.eat_punct("}") {
            let at = self.pos();
            let field = self.ident()?;
            let value = if self.eat_punct(":") {
                self.expr()?
            } else {
                Expr { kind: ExprKind::Path(vec![field.clone()]), pos: at }
            };
            if fields.iter().any(|f| f.0 == field) {
                return Err(Error::at(at, format!("`{field}` is given twice")));
            }
            fields.push((field, value));
            if !self.eat_punct(",") {
                self.expect_punct("}")?;
                break;
            }
        }
        Ok(Expr { kind: ExprKind::StructLit(name, fields), pos })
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
                // `t.0`: a tuple's element.
                if let Tok::Int(n, None) = self.peek().clone() {
                    self.bump();
                    e = Expr { kind: ExprKind::Field(Box::new(e), n.to_string()), pos };
                    continue;
                }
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
            } else if matches!(self.peek(), Tok::Other('?') | Tok::Punct("?")) {
                return Err(Error::at(pos, "the `?` operator isn't supported yet")
                    .help("check the value and `return` an error code: `if r != 0 { return r; }`"));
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
            Tok::Punct("[") => {
                // `[a, b, c]` or `[value; n]`.
                self.bump();
                if self.is_punct("]") {
                    return Err(Error::at(pos, "an array needs at least one element"));
                }
                let first = self.expr()?;
                if self.eat_punct(";") {
                    let n = self.expr()?;
                    self.expect_punct("]")?;
                    return Ok(Expr { kind: ExprKind::Repeat(Box::new(first), Box::new(n)), pos });
                }
                let mut elems = vec![first];
                while self.eat_punct(",") {
                    if self.is_punct("]") {
                        break;
                    }
                    elems.push(self.expr()?);
                }
                self.expect_punct("]")?;
                Ok(Expr { kind: ExprKind::Array(elems), pos })
            }
            Tok::Punct("(") => {
                self.bump();
                if self.eat_punct(")") {
                    return Ok(Expr { kind: ExprKind::Block(Block { stmts: vec![], tail: None, pos }), pos });
                }
                let e = self.expr()?;
                if self.is_punct(",") {
                    let mut elems = vec![e];
                    while self.eat_punct(",") {
                        if self.is_punct(")") {
                            break;
                        }
                        elems.push(self.expr()?);
                    }
                    self.expect_punct(")")?;
                    if elems.len() == 1 {
                        return Ok(elems.pop().unwrap());
                    }
                    return Ok(Expr { kind: ExprKind::Tuple(elems), pos });
                }
                self.expect_punct(")")?;
                Ok(e)
            }
            Tok::Punct("{") => Ok(Expr { kind: ExprKind::Block(self.block()?), pos }),
            Tok::Ident(w) => match w.as_str() {
                "true" | "false" => {
                    self.bump();
                    Ok(Expr { kind: ExprKind::Bool(w == "true"), pos })
                }
                "if" | "while" if matches!(self.peek_at(1), Tok::Ident(l) if l == "let") => self.if_let(w == "while"),
                "unsafe" => Err(self.no_expression(pos)),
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
                "for" => self.for_expr(),
                "match" => self.match_expr(),
                _ => {
                    let mut path = vec![self.ident()?];
                    let mut generic = None;
                    while self.eat_punct("::") {
                        // `f::<A, 4>(..)`: a generic function's arguments.
                        if self.is_punct("<") {
                            generic = Some(self.generic_args()?);
                            break;
                        }
                        path.push(self.ident()?);
                    }
                    if let Some(gargs) = generic {
                        if !self.is_punct("(") {
                            return Err(self.unexpected("`(` after a generic function's arguments"));
                        }
                        let args = self.args()?;
                        return Ok(Expr { kind: ExprKind::Generic(path, gargs, args), pos });
                    }
                    if path == ["emit"] && self.is_punct("!") {
                        // `emit!(E { a: x, b })`: a call of `E`'s emit
                        // function, the fields in the order written.
                        self.bump();
                        self.expect_punct("(")?;
                        let mut ev = vec![self.ident()?];
                        while self.eat_punct("::") {
                            ev.push(self.ident()?);
                        }
                        self.expect_punct("{")?;
                        let (mut names, mut args) = (Vec::new(), Vec::new());
                        while !self.eat_punct("}") {
                            let fpos = self.pos();
                            let name = self.ident()?;
                            let value = if self.eat_punct(":") { self.expr()? } else { Expr { kind: ExprKind::Path(vec![name.clone()]), pos: fpos } };
                            names.push(name);
                            args.push(value);
                            if !self.eat_punct(",") {
                                self.expect_punct("}")?;
                                break;
                            }
                        }
                        self.expect_punct(")")?;
                        ev.push(format!("__emit__{}", names.join("__")));
                        return Ok(Expr { kind: ExprKind::Call(ev, args), pos });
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
                    // `S { a: 1 }`: a struct value.
                    let upper = path.last().is_some_and(|n| n.starts_with(|c: char| c.is_ascii_uppercase()));
                    if upper && self.is_punct("{") && matches!(self.peek_at(1), Tok::Ident(_)) && matches!(self.peek_at(2), Tok::Punct(":" | ",")) {
                        return self.struct_lit(path.join("::"), pos);
                    }
                    Ok(Expr { kind: ExprKind::Path(path), pos })
                }
            },
            _ => Err(self.no_expression(pos)),
        }
    }

    /// `match x { P => e, .. }` becomes `{ let m = x; if m == P { e } else .. }`.
    /// A pattern is a number, `true` or `false`, a constant or enum variant
    /// (a path), a range `a..=b` or `a..b`, several joined by `|`, `_`, or a
    /// lowercase name that binds the value; an arm can have an `if` guard.
    #[inline(never)]
    fn match_expr(&mut self) -> Result<Expr, Error> {
        let pos = self.pos();
        self.bump();
        let scrutinee = self.cond()?;
        let m = format!("__match{}", self.matches);
        self.matches += 1;
        let var = |pos| Expr { kind: ExprKind::Path(vec![m.clone()]), pos };
        self.expect_punct("{")?;
        // Each arm: its test (None for one that matches anything), a name
        // it binds, and its body.
        let mut arms: Vec<(Option<Expr>, Option<String>, Expr, Pos)> = Vec::new();
        let mut covered: Vec<(String, String)> = Vec::new();
        let mut bools = [false, false];
        let mut total = false;
        while !self.eat_punct("}") {
            let apos = self.pos();
            if total {
                return Err(Error::at(apos, "this arm is never reached: an arm before it matches every value"));
            }
            let mut test: Option<Expr> = None;
            let mut binds = None;
            let mut any = false;
            let mut alts = Vec::new();
            loop {
                let ppos = self.pos();
                let (t, is_any, bind, path) = self.pattern(&var)?;
                if is_any {
                    any = true;
                }
                if bind.is_some() {
                    binds = bind;
                }
                alts.push((t, path, ppos));
                if !self.eat_punct("|") {
                    break;
                }
            }
            if any && alts.len() > 1 {
                return Err(Error::at(apos, "`_` or a name matches everything, so it can't be joined with `|`"));
            }
            let guard = if self.eat_ident("if") { Some(self.expr()?) } else { None };
            self.expect_punct("=>")?;
            let body = self.expr()?;
            let block_body = ends_with_block(&body);
            if !self.eat_punct(",") && !block_body && !self.is_punct("}") {
                return Err(self.unexpected("`,` or `}`"));
            }
            for (t, path, _) in &alts {
                if guard.is_some() {
                    continue;
                }
                if let Some((e, v)) = path {
                    covered.push((e.clone(), v.clone()));
                }
                if let Some(Expr { kind: ExprKind::Binary(BinOp::Eq, _, rhs), .. }) = t {
                    if let ExprKind::Bool(b) = rhs.kind {
                        bools[b as usize] = true;
                    }
                }
            }
            for (t, _, ppos) in alts {
                if let Some(t) = t {
                    test = Some(match test {
                        None => t,
                        Some(prev) => Expr { kind: ExprKind::Binary(BinOp::Or, Box::new(prev), Box::new(t)), pos: ppos },
                    });
                }
            }
            if let Some(g) = guard {
                let gpos = g.pos;
                let g = match &binds {
                    // A guard can use the name: `{ let n = m; guard }`.
                    Some(n) => Expr {
                        kind: ExprKind::Block(Block { stmts: vec![Stmt::Let { name: n.clone(), mutable: false, ty: None, init: var(gpos), pos: gpos }], tail: Some(Box::new(g)), pos: gpos }),
                        pos: gpos,
                    },
                    None => g,
                };
                test = Some(match test {
                    None => g,
                    Some(t) => Expr { kind: ExprKind::Binary(BinOp::And, Box::new(t), Box::new(g)), pos: gpos },
                });
            } else if any {
                total = true;
            }
            arms.push((test, binds, body, apos));
        }
        if arms.is_empty() {
            return Err(Error::at(pos, "a `match` needs at least one arm"));
        }
        // Without a catch-all arm, the arms must cover every value: both
        // `bool`s, or every variant of an enum this file declares.
        if !total {
            let full_enum = covered.first().and_then(|(e, _)| {
                let vs = &self.enums.iter().find(|x| &x.0 == e)?.1;
                let all = covered.iter().all(|c| &c.0 == e);
                let missing: Vec<&String> = vs.iter().filter(|v| !covered.iter().any(|c| &c.1 == *v)).collect();
                Some((all, missing.iter().map(|v| format!("`{e}::{v}`")).collect::<Vec<_>>()))
            });
            let exhaustive = match &full_enum {
                Some((true, missing)) => missing.is_empty(),
                _ => bools == [true, true],
            };
            if !exhaustive {
                let e = Error::at(pos, "this `match` doesn't cover every value");
                return Err(match full_enum {
                    Some((true, missing)) => e.help(format!("add {}, or a `_ =>` arm", missing.join(", "))),
                    _ => e.help("add a `_ =>` arm"),
                });
            }
            // The last arm then needs no test.
            if let Some(last) = arms.last_mut() {
                last.0 = None;
            }
        }
        // Build the chain from the last arm back.
        let block_of = |body: Expr, binds: Option<String>, apos: Pos| {
            let mut stmts = Vec::new();
            if let Some(n) = binds {
                stmts.push(Stmt::Let { name: n, mutable: false, ty: None, init: var(apos), pos: apos });
            }
            match body.kind {
                ExprKind::Block(b) if stmts.is_empty() => b,
                _ => Block { stmts, tail: Some(Box::new(body)), pos: apos },
            }
        };
        let mut chain: Option<Expr> = None;
        for (test, binds, body, apos) in arms.into_iter().rev() {
            let block = block_of(body, binds, apos);
            chain = Some(match (test, chain) {
                (None, _) => Expr { kind: ExprKind::Block(block), pos: apos },
                (Some(t), els) => Expr { kind: ExprKind::If(Box::new(t), block, els.map(Box::new)), pos: apos },
            });
        }
        let chain = chain.expect("at least one arm");
        let stmts = vec![Stmt::Let { name: m.clone(), mutable: false, ty: None, init: scrutinee, pos }];
        Ok(Expr { kind: ExprKind::Block(Block { stmts, tail: Some(Box::new(chain)), pos }), pos })
    }

    /// `for i in a..b { body }` becomes
    /// `{ let mut n = a; let e = b; while n < e { let i = n; n += 1; body } }`;
    /// `a..=b` stops without stepping past `b`, so it can end at the type's
    /// largest value. A bound that is a bare number takes the other's type.
    #[inline(never)]
    fn for_expr(&mut self) -> Result<Expr, Error> {
        let pos = self.pos();
        self.bump();
        self.eat_ident("mut");
        let name = self.ident()?;
        if !self.eat_ident("in") {
            return Err(self.unexpected("`in`"));
        }
        let lo = self.cond()?;
        let inclusive = self.eat_punct("..=");
        if !inclusive && !self.eat_punct("..") {
            return self.for_each(name, lo, pos);
        }
        let hi = self.cond()?;
        let body = self.block()?;
        let k = self.matches;
        self.matches += 1;
        let (n, e, go) = (format!("__for{k}"), format!("__for{k}_end"), format!("__for{k}_go"));
        let path = |s: &str| Expr { kind: ExprKind::Path(vec![s.to_string()]), pos };
        let bin = |op, l, r| Expr { kind: ExprKind::Binary(op, Box::new(l), Box::new(r)), pos };
        let let_ = |name: &str, mutable, init| Stmt::Let { name: name.to_string(), mutable, ty: None, init, pos };
        let assign = |name: &str, op, value| Stmt::Expr(Expr { kind: ExprKind::Assign(Box::new(path(name)), op, Box::new(value)), pos });
        let one = || Expr { kind: ExprKind::Int(1, None), pos };
        let bare = |x: &Expr| match &x.kind {
            ExprKind::Int(_, None) => true,
            ExprKind::Unary(UnOp::Neg, x) => matches!(x.kind, ExprKind::Int(_, None)),
            _ => false,
        };
        // The counter and the end, evaluated `a` then `b`; a bare number
        // is assigned after, so that it takes its type from the other.
        let mut stmts = if bare(&lo) && !bare(&hi) {
            vec![let_(&e, false, hi), let_(&n, true, path(&e)), assign(&n, None, lo)]
        } else {
            vec![let_(&n, true, lo), let_(&e, true, path(&n)), assign(&e, None, hi)]
        };
        let mut inner = Vec::new();
        if name != "_" {
            inner.push(let_(&name, false, path(&n)));
        }
        let cond;
        if inclusive {
            stmts.push(let_(&go, true, bin(BinOp::Le, path(&n), path(&e))));
            cond = path(&go);
            inner.push(assign(&go, None, bin(BinOp::Lt, path(&n), path(&e))));
            let step = Block { stmts: vec![assign(&n, Some(BinOp::Add), one())], tail: None, pos };
            inner.push(Stmt::Expr(Expr { kind: ExprKind::If(Box::new(path(&go)), step, None), pos }));
        } else {
            cond = bin(BinOp::Lt, path(&n), path(&e));
            inner.push(assign(&n, Some(BinOp::Add), one()));
        }
        inner.push(Stmt::Expr(Expr { kind: ExprKind::Block(body), pos }));
        let w = Expr { kind: ExprKind::While(Box::new(cond), Block { stmts: inner, tail: None, pos }), pos };
        stmts.push(Stmt::Expr(w));
        Ok(Expr { kind: ExprKind::Block(Block { stmts, tail: None, pos }), pos })
    }

    /// `for x in s { body }` over anything with `len()` and `s[i]` (a
    /// slice, a `List`, an array): `{ let t = s; let mut i = 0; while i <
    /// t.len() { let x = t[i]; i += 1; body } }`. A local name is used as it
    /// is (an array can't be bound again); the length is read each time
    /// round, and each element is checked as `t[i]` is.
    fn for_each(&mut self, name: String, seq: Expr, pos: Pos) -> Result<Expr, Error> {
        let body = self.block()?;
        let k = self.matches;
        self.matches += 1;
        let path = |s: &str| Expr { kind: ExprKind::Path(vec![s.to_string()]), pos };
        let i = format!("__each{k}");
        let mut stmts = Vec::new();
        let seq = match &seq.kind {
            ExprKind::Path(p) if p.len() == 1 => seq,
            _ => {
                let t = format!("__each{k}_of");
                stmts.push(Stmt::Let { name: t.clone(), mutable: false, ty: None, init: seq, pos });
                path(&t)
            }
        };
        stmts.push(Stmt::Let { name: i.clone(), mutable: true, ty: Some(Type::U64), init: Expr { kind: ExprKind::Int(0, None), pos }, pos });
        let len = Expr { kind: ExprKind::MethodCall(Box::new(seq.clone()), "len".into(), vec![]), pos };
        let cond = Expr { kind: ExprKind::Binary(BinOp::Lt, Box::new(path(&i)), Box::new(len)), pos };
        let mut inner = Vec::new();
        if name != "_" {
            let elem = Expr { kind: ExprKind::Index(Box::new(seq), Box::new(path(&i))), pos };
            inner.push(Stmt::Let { name, mutable: false, ty: None, init: elem, pos });
        }
        let one = Expr { kind: ExprKind::Int(1, None), pos };
        inner.push(Stmt::Expr(Expr { kind: ExprKind::Assign(Box::new(path(&i)), Some(BinOp::Add), Box::new(one)), pos }));
        inner.push(Stmt::Expr(Expr { kind: ExprKind::Block(body), pos }));
        let w = Expr { kind: ExprKind::While(Box::new(cond), Block { stmts: inner, tail: None, pos }), pos };
        stmts.push(Stmt::Expr(w));
        Ok(Expr { kind: ExprKind::Block(Block { stmts, tail: None, pos }), pos })
    }

    /// One pattern of a `match` arm: its test against the scrutinee (None if
    /// it matches anything), whether it matches anything, the name it binds,
    /// and the enum variant it names, if it does.
    #[allow(clippy::type_complexity)]
    #[inline(never)]
    fn pattern(&mut self, var: &dyn Fn(Pos) -> Expr) -> Result<(Option<Expr>, bool, Option<String>, Option<(String, String)>), Error> {
        let pos = self.pos();
        let eq = |op, rhs: Expr| Some(Expr { kind: ExprKind::Binary(op, Box::new(var(pos)), Box::new(rhs)), pos });
        if self.is_ident("_") {
            self.bump();
            return Ok((None, true, None, None));
        }
        let mut lo = None;
        if let Tok::Ident(w) = self.peek().clone() {
            if w == "true" || w == "false" {
                self.bump();
                return Ok((eq(BinOp::Eq, Expr { kind: ExprKind::Bool(w == "true"), pos }), false, None, None));
            }
            let mut path = vec![self.ident()?];
            while self.eat_punct("::") {
                path.push(self.ident()?);
            }
            if self.is_punct("(") || self.is_punct("{") {
                return Err(Error::at(self.pos(), "patterns with data aren't supported yet"));
            }
            let lower = path.len() == 1 && path[0].starts_with(|c: char| c.is_ascii_lowercase());
            if lower && !KEYWORDS.contains(&path[0].as_str()) {
                return Ok((None, true, Some(path[0].clone()), None));
            }
            // `i64::MIN..=-1`: a constant starting a range.
            if !(self.is_punct("..=") || self.is_punct("..")) {
                let variant = if path.len() >= 2 { Some((path[path.len() - 2].clone(), path[path.len() - 1].clone())) } else { None };
                return Ok((eq(BinOp::Eq, Expr { kind: ExprKind::Path(path), pos }), false, None, variant));
            }
            lo = Some(Expr { kind: ExprKind::Path(path), pos });
        }
        let lo = match lo {
            Some(lo) => lo,
            None => self.pattern_number()?,
        };
        let inclusive = self.eat_punct("..=");
        if inclusive || self.eat_punct("..") {
            let hi = self.pattern_number()?;
            // A bound's value: a literal, perhaps negated.
            let value = |e: &Expr| match &e.kind {
                ExprKind::Int(v, _) => i128::try_from(*v).ok(),
                ExprKind::Unary(UnOp::Neg, x) => match &x.kind {
                    ExprKind::Int(v, _) => i128::try_from(*v).ok().map(|v| -v),
                    _ => None,
                },
                _ => None,
            };
            if let (Some(l), Some(h)) = (value(&lo), value(&hi)) {
                if l > h || (!inclusive && l == h) {
                    return Err(Error::at(pos, "this range matches nothing: its start must be below its end"));
                }
            }
            let ge = eq(BinOp::Ge, lo).unwrap();
            let hi = eq(if inclusive { BinOp::Le } else { BinOp::Lt }, hi).unwrap();
            return Ok((Some(Expr { kind: ExprKind::Binary(BinOp::And, Box::new(ge), Box::new(hi)), pos }), false, None, None));
        }
        Ok((eq(BinOp::Eq, lo), false, None, None))
    }

    fn pattern_number(&mut self) -> Result<Expr, Error> {
        if self.is_punct("-") && matches!(self.peek_at(1), Tok::Int(..)) {
            let pos = self.pos();
            self.bump();
            let e = self.primary()?;
            return Ok(Expr { kind: ExprKind::Unary(UnOp::Neg, Box::new(e)), pos });
        }
        match self.peek().clone() {
            Tok::Int(..) => self.primary(),
            // A constant ending a range: `0..=u8::MAX`.
            Tok::Ident(_) => {
                let pos = self.pos();
                let mut path = vec![self.ident()?];
                while self.eat_punct("::") {
                    path.push(self.ident()?);
                }
                Ok(Expr { kind: ExprKind::Path(path), pos })
            }
            _ => Err(self.unexpected("a pattern: a number, `true`, `false`, a constant, a range, `_` or a name")),
        }
    }

    /// The error for a token that can't start an expression, saying what
    /// isn't supported yet where it is Rust that Rattle doesn't have. Kept
    /// out of `primary`, whose frame every level of nesting pays for.
    #[cold]
    #[inline(never)]
    fn no_expression(&self, pos: Pos) -> Error {
        match self.peek() {
            Tok::Punct("|" | "||") => Error::at(pos, "closures aren't supported yet").help("write a function"),
            Tok::Other('\'') | Tok::Punct("'") => Error::at(pos, "loop labels aren't supported yet").help("`break` and `continue` apply to the innermost loop"),
            Tok::Ident(w) if w == "unsafe" => Error::at(pos, "`unsafe` isn't needed in Rattle").help("`S::at`, `load_*` and `store_*` reach memory directly"),
            Tok::Ident(w) if w == "if" || w == "while" => Error::at(pos, format!("`{w} let` isn't supported yet")).help("use `match`, or compare the value"),
            _ => self.unexpected("an expression"),
        }
    }

    /// The condition of `if` or `while`, which can't be a bare block.
    fn cond(&mut self) -> Result<Expr, Error> {
        self.expr()
    }

    #[inline(never)]
    fn if_expr(&mut self) -> Result<Expr, Error> {
        if matches!(self.peek_at(1), Tok::Ident(l) if l == "let") {
            return self.if_let(false);
        }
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

/// `Option<t>`, for a `t` an `Option` can hold.
fn option_of(t: Type, pos: Pos) -> Result<Type, Error> {
    if matches!(t, Type::Unit | Type::Tuple(_) | Type::Option(_)) || t.words() > 3 {
        return Err(Error::at(pos, format!("`Option<{}>` is not supported", t.name()))
            .help("an `Option` holds an integer, a `bool`, a `Pubkey`, a string, a slice or a struct reference"));
    }
    Ok(Type::option(t))
}


/// An attribute's arguments, split at the commas outside quotes.
fn split_args(args: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted) = (Vec::new(), String::new(), false);
    for c in args.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            ',' if !quoted => out.push(std::mem::take(&mut cur).trim().to_string()),
            c => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// Every `enum Name { A, B = 1, .. }` in a file's tokens: names and variants.
fn scan_enums(tokens: &[Token]) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 < tokens.len() {
        if let (Tok::Ident(kw), Tok::Ident(name), Tok::Punct("{")) = (&tokens[i].tok, &tokens[i + 1].tok, &tokens[i + 2].tok) {
            if kw == "enum" {
                let mut variants = Vec::new();
                let mut j = i + 3;
                let mut expect_name = true;
                let mut depth = 0;
                while j < tokens.len() {
                    match &tokens[j].tok {
                        Tok::Punct("}") if depth == 0 => break,
                        Tok::Punct("[" | "(" | "{") => depth += 1,
                        Tok::Punct("]" | ")" | "}") => depth -= 1,
                        Tok::Punct(",") if depth == 0 => expect_name = true,
                        Tok::Ident(v) if depth == 0 && expect_name => {
                            variants.push(v.clone());
                            expect_name = false;
                        }
                        _ => {}
                    }
                    j += 1;
                }
                out.push((name.clone(), variants));
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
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

/// What `sol::walk_table()` and `sol::generated_loading()` stand for: the
/// address of the generated loading's table, and whether it has run (the
/// table's second word, the address of the instruction data's length, is
/// set by the walk and is never 0 after it). Libraries read these instead
/// of hard-coding the address; see LANGUAGE.md, "For libraries".
pub fn walk_expr(name: &str, pos: Pos) -> Result<Expr, Error> {
    let w = crate::accounts::WALK_TABLE;
    let src = match name {
        "walk_table" => format!("fn f() -> u64 {{ {w:#x} }}"),
        _ => format!("fn f() -> bool {{ sol::load_u64({w:#x} + 8) != 0 }}"),
    };
    let mut tokens = crate::lexer::lex(&src)?;
    for t in &mut tokens {
        t.pos = pos;
    }
    let items = Parser::new(tokens).items(false)?;
    let Some(Item::Fn(f)) = items.into_iter().next() else { unreachable!("the walk's source is a function") };
    Ok(Expr { kind: ExprKind::Block(f.body), pos })
}

/// The methods of a `List<T, N>`, and what they give.
pub const LIST_METHODS: [&str; 13] =
    ["len", "capacity", "is_empty", "is_full", "get", "push", "push_zeroed", "pop", "set", "clear", "swap_remove", "as_slice", "contains"];

/// What a list method (or `__index`, `l[i]`, or `__set`, `l[i] = v`) gives,
/// before a struct element is made `&mut` as the list is.
pub fn list_result(l: &crate::ast::ListTy, method: &str) -> Option<Type> {
    let e = l.elem.with_mut(false);
    Some(match method {
        "len" | "capacity" => Type::U64,
        "is_empty" | "is_full" | "contains" => Type::Bool,
        "get" | "pop" => Type::option(e),
        "__index" => e,
        "push_zeroed" => e,
        "swap_remove" if e.is_int() || e == Type::Bool => e,
        "push" | "set" | "clear" | "swap_remove" | "__set" => Type::Unit,
        "as_slice" => Type::slice(e),
        _ => return None,
    }
    .with_mut(l.mutable))
}

/// What a list method stands for, in Rattle: loads and stores at the
/// list's address, every index and the length checked (a length past the
/// capacity, which only bad account data can hold, stops the program too).
/// `recv` is the list; `args` the method's arguments (for `__set`, the
/// index and the value).
/// A list method's own name for `name`: one no program can write.
fn hidden(name: &str) -> String {
    format!("{name}#list")
}

pub fn list_expr(l: &crate::ast::ListTy, method: &str, recv: Expr, args: &[Expr], pos: Pos) -> Result<Expr, Error> {
    let takes = match method {
        "get" | "push" | "swap_remove" | "__index" | "contains" => 1,
        "set" | "__set" => 2,
        _ => 0,
    };
    if args.len() != takes {
        return Err(Error::at(pos, format!("`{method}` takes {takes} argument{}", if takes == 1 { "" } else { "s" })));
    }
    let changes = matches!(method, "push" | "push_zeroed" | "pop" | "set" | "clear" | "swap_remove" | "__set");
    if changes && !l.mutable {
        let what = if method == "__set" { "writing an element".to_string() } else { format!("`{method}`") };
        return Err(Error::at(pos, format!("{what} changes the list, which needs it reached through a `&mut`")));
    }
    let elem = l.elem.with_mut(false);
    let structural = matches!(elem, Type::Struct(..));
    if method == "push_zeroed" && !structural {
        return Err(Error::at(pos, "`push_zeroed` is for a list of structs; `push` a value"));
    }
    if method == "contains" && structural {
        return Err(Error::at(pos, "`contains` is for a list of integers, `bool`s or `Pubkey`s"));
    }
    let (n, k, z) = (l.cap, crate::ast::list_items(l.align), l.size);
    // The element's type, a load from `p` and a store of `v` to `p`.
    let ety = match elem {
        Type::Bytes => "&[u8]".to_string(),
        Type::Struct(..) => "&__S".to_string(),
        t => t.name().to_string(),
    };
    let load = |p: &str| match elem {
        Type::Bool => format!("(sol::load_u8({p}) != 0)"),
        Type::Bytes => format!("u8::slice_at({p}, 32)"),
        Type::Struct(..) => format!("__S::at({p})"),
        t => format!("(sol::load_u{}({p}) as {})", t.bits(), t.name()),
    };
    let store = |p: &str, v: &str| match elem {
        Type::Bool => format!("sol::store_u8({p}, {v} as u8);"),
        Type::Bytes => format!("let __k: &[u8] = {v}; sol::__assert(__k.len() == 32, \"a `Pubkey` is 32 bytes\"); if __k.as_ptr() != {p} {{ sol::memcpy({p}, __k.as_ptr(), 32); }}"),
        Type::Struct(..) => format!("let __k: u64 = {v} as u64; if __k != {p} {{ sol::memcpy({p}, __k, {z}); }}"),
        t => format!("sol::store_u{}({p}, {v} as u{});", t.bits(), t.bits()),
    };
    let head = format!(
        "let __a: u64 = sol::__addr(__l); let __n: u64 = sol::load_u32(__a) as u64; sol::__assert(__n <= {n}, \"a `List`'s length is past its capacity\");"
    );
    let at = |i: &str| format!("__a + {k} + {i} * {z}");
    let body = match method {
        "len" => format!("{head} __n"),
        "capacity" => format!("{n}u64"),
        "is_empty" => format!("{head} __n == 0"),
        "is_full" => format!("{head} __n == {n}"),
        "__index" => format!(
            "let __i: u64 = __a0; {head} sol::__assert(__i < __n, \"index out of bounds\"); let __r: {ety} = {}; __r",
            load(&at("__i"))
        ),
        "get" => format!(
            "let __i: u64 = __a0; {head} let __r: Option<{ety}> = if __i < __n {{ Some({}) }} else {{ None }}; __r",
            load(&at("__i"))
        ),
        "contains" => format!(
            "let __v: {ety} = __a0; {head} let mut __j: u64 = 0; let mut __f: bool = false; while __j < __n {{ if {} {{ __f = true; break; }} __j += 1; }} __f",
            match elem {
                Type::Bytes => format!(
                    "__v.len() == 32 && {}",
                    (0..4).map(|w| format!("sol::load_u64({} + {}) == sol::load_u64(__v.as_ptr() + {})", at("__j"), w * 8, w * 8)).collect::<Vec<_>>().join(" && ")
                ),
                _ => format!("{} == __v", load(&at("__j"))),
            }
        ),
        "set" => format!(
            "let __i: u64 = __a0; let __v: {ety} = __a1; {head} sol::__assert(__i < __n, \"index out of bounds\"); let __p: u64 = {}; {}",
            at("__i"),
            store("__p", "__v")
        ),
        // `l[i] = v`: its value is bound first, below.
        "__set" => format!(
            "let __v: {ety} = __a1; let __i: u64 = __a0; {head} sol::__assert(__i < __n, \"index out of bounds\"); let __p: u64 = {}; {}",
            at("__i"),
            store("__p", "__v")
        ),
        "push" => format!(
            "let __v: {ety} = __a0; {head} sol::__assert(__n < {n}, \"the `List` is full\"); let __p: u64 = {}; {} sol::store_u32(__a, (__n + 1) as u32);",
            at("__n"),
            store("__p", "__v")
        ),
        "push_zeroed" => format!(
            "{head} sol::__assert(__n < {n}, \"the `List` is full\"); let __p: u64 = {}; let mut __z: u64 = 0; while __z < {z} {{ sol::store_u8(__p + __z, 0); __z += 1; }} sol::store_u32(__a, (__n + 1) as u32); let __r: {ety} = {}; __r",
            at("__n"),
            load("__p")
        ),
        "pop" => format!(
            "{head} let __r: Option<{ety}> = if __n == 0 {{ None }} else {{ sol::store_u32(__a, (__n - 1) as u32); Some({}) }}; __r",
            load(&at("(__n - 1)"))
        ),
        "clear" => format!("{head} sol::store_u32(__a, 0);"),
        "swap_remove" => {
            let copy = match elem {
                Type::Bytes => "sol::memcpy(__p, __q, 32);".to_string(),
                Type::Struct(..) => format!("sol::memcpy(__p, __q, {z});"),
                _ => String::new(),
            };
            let tail = if copy.is_empty() {
                format!("let __r: {ety} = {}; {} sol::store_u32(__a, (__n - 1) as u32); __r", load("__p"), store("__p", &load("__q")))
            } else {
                format!("if __p != __q {{ {copy} }} sol::store_u32(__a, (__n - 1) as u32);")
            };
            format!(
                "let __i: u64 = __a0; {head} sol::__assert(__i < __n, \"index out of bounds\"); let __p: u64 = {}; let __q: u64 = {}; {tail}",
                at("__i"),
                at("(__n - 1)")
            )
        }
        "as_slice" => {
            let of = match elem {
                Type::Bytes => "Pubkey".to_string(),
                Type::Struct(..) => "__S".to_string(),
                t => t.name().to_string(),
            };
            format!("{head} {of}::slice_at(__a + {k}, __n)")
        }
        _ => {
            return Err(Error::at(pos, format!("a `List` has no method `{method}`"))
                .maybe_help(crate::error::did_you_mean(method, LIST_METHODS)))
        }
    };
    let src = format!("fn f() {{ {body} }}");
    let mut tokens = crate::lexer::lex(&src)?;
    let full = if let Type::Struct(s, _) = elem { s } else { "" };
    let mut after_path = false;
    for t in &mut tokens {
        t.pos = pos;
        if let Tok::Ident(name) = &mut t.tok {
            if name == "__S" {
                *name = full.to_string();
            } else if name.starts_with("__") && !after_path {
                // A name no program can write (the lexer never puts `#`
                // in one), so it can't capture the program's.
                *name = hidden(name);
            }
        }
        after_path = matches!(t.tok, Tok::Punct("::"));
    }
    let items = Parser::new(tokens).items(false)?;
    let Some(Item::Fn(f)) = items.into_iter().next() else { unreachable!("a list method's source is a function") };
    let mut block = f.body;
    let mut lets = vec![Stmt::Let { name: hidden("__l"), mutable: false, ty: None, init: recv, pos }];
    let types: &[Type] = match method {
        "get" | "__index" | "swap_remove" => &[Type::U64],
        "push" | "contains" => &[elem],
        _ => &[Type::U64, elem],
    };
    for (i, (a, ty)) in args.iter().zip(types).enumerate() {
        lets.push(Stmt::Let { name: hidden(&format!("__a{i}")), mutable: false, ty: Some(*ty), init: a.clone(), pos });
    }
    // `l[i] = v`: the value first, then the place, as Rust evaluates an
    // assignment.
    if method == "__set" {
        let value = lets.pop().expect("the value");
        lets.insert(0, value);
    }
    lets.append(&mut block.stmts);
    block.stmts = lets;
    Ok(Expr { kind: ExprKind::Block(block), pos })
}

/// What `sol::rent_minimum(len)` stands for: the runtime's
/// `Rent::minimum_balance(len)`, `((128 + len) * lamports_per_byte_year)`
/// times the exemption threshold, from the rent sysvar. The threshold is an
/// f64; this multiplies by its significand and shifts by its exponent, in
/// `u128`, which is exact when the threshold is a power of two (2.0, and 1.0
/// once the threshold is retired) and otherwise rounds down where the
/// runtime's f64 product may round to nearest.
pub fn rent_minimum_expr(len: Expr) -> Result<Expr, Error> {
    const SRC: &str = "fn f() -> u64 {
    let __rent_len: u64 = 0;
    let __rent_bits: u64 = sol::rent_exemption_threshold_bits();
    let __rent_exp: u64 = (__rent_bits >> 52) & 0x7ff;
    let __rent_base: u128 = ((128 + __rent_len) as u128) * (sol::rent_lamports_per_byte_year() as u128)
        * (((__rent_bits & 0xfffffffffffff) | 0x10000000000000) as u128);
    if __rent_bits == 0 || __rent_exp + 128 <= 1075 {
        0
    } else if __rent_exp >= 1075 {
        (__rent_base << (__rent_exp - 1075)) as u64
    } else {
        (__rent_base >> (1075 - __rent_exp)) as u64
    }
}";
    let pos = len.pos;
    let mut tokens = crate::lexer::lex(SRC)?;
    for t in &mut tokens {
        t.pos = pos;
    }
    let mut p = Parser::new(tokens);
    let items = p.items(false)?;
    let Some(Item::Fn(f)) = items.into_iter().next() else { unreachable!("rent_minimum's source is a function") };
    let mut body = f.body;
    if let Some(Stmt::Let { init, .. }) = body.stmts.first_mut() {
        *init = len;
    }
    Ok(Expr { kind: ExprKind::Block(body), pos })
}
