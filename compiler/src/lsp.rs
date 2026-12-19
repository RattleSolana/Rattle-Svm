//! `rattle-svm lsp`: a language server over standard input and output.
//!
//! It speaks a subset of the Language Server Protocol 3.17, as JSON-RPC
//! messages each after a `Content-Length` header:
//!
//! - diagnostics: on opening and on every change of a file, its compile
//!   errors (up to 10), with where each one is;
//! - hover: a function's signature, a constant's type and value, a
//!   variable's declaration, a struct's layout (each field's offset and
//!   size), a field's type and offset;
//! - go to definition, for functions, structs, constants, enums, modules,
//!   fields and variables, in the file or the module files it loads;
//! - document symbols, nested (a struct's fields, a module's items);
//! - completion: keywords, attributes after `#[`, a struct's fields after
//!   `.`, a module's items after `::`, and the program's names.
//!
//! Documents are synchronized whole (`textDocumentSync: 1`). Columns are
//! counted in UTF-16 code units, as the protocol has them.

use crate::ast::{FieldTy, Item, Program, StructDef, Type};
use crate::error::{Error, Pos};
use crate::lexer::{self, Tok, Token};
use std::collections::BTreeMap;
use std::io::{BufRead, Write};

// ---------------------------------------------------------------- JSON

/// A JSON value.
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn get(&self, key: &str) -> &Json {
        match self {
            Json::Obj(fields) => fields.iter().find(|f| f.0 == key).map(|f| &f.1).unwrap_or(&Json::Null),
            _ => &Json::Null,
        }
    }

    pub fn str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn num(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn arr(&self) -> &[Json] {
        match self {
            Json::Arr(a) => a,
            _ => &[],
        }
    }

    /// The JSON text.
    pub fn write(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Num(n) if n.fract() == 0.0 && n.abs() < 1e15 => out.push_str(&format!("{}", *n as i64)),
            Json::Num(n) => out.push_str(&format!("{n}")),
            Json::Str(s) => {
                out.push('"');
                for c in s.chars() {
                    match c {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        '\r' => out.push_str("\\r"),
                        '\t' => out.push_str("\\t"),
                        c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                        c => out.push(c),
                    }
                }
                out.push('"');
            }
            Json::Arr(a) => {
                out.push('[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    v.write(out);
                }
                out.push(']');
            }
            Json::Obj(fields) => {
                out.push('{');
                for (i, (k, v)) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    Json::Str(k.clone()).write(out);
                    out.push(':');
                    v.write(out);
                }
                out.push('}');
            }
        }
    }

    pub fn text(&self) -> String {
        let mut s = String::new();
        self.write(&mut s);
        s
    }

    /// Parses JSON text; `None` if it isn't JSON.
    pub fn parse(text: &str) -> Option<Json> {
        let mut p = JsonParser { c: text.as_bytes(), i: 0, depth: 0 };
        let v = p.value()?;
        p.ws();
        (p.i == p.c.len()).then_some(v)
    }
}

struct JsonParser<'a> {
    c: &'a [u8],
    i: usize,
    depth: usize,
}

impl JsonParser<'_> {
    fn ws(&mut self) {
        while self.i < self.c.len() && matches!(self.c[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn eat(&mut self, s: &str) -> bool {
        if self.c[self.i..].starts_with(s.as_bytes()) {
            self.i += s.len();
            true
        } else {
            false
        }
    }

    fn value(&mut self) -> Option<Json> {
        self.ws();
        self.depth += 1;
        if self.depth > 128 {
            return None;
        }
        let v = match *self.c.get(self.i)? {
            b'n' if self.eat("null") => Json::Null,
            b't' if self.eat("true") => Json::Bool(true),
            b'f' if self.eat("false") => Json::Bool(false),
            b'"' => Json::Str(self.string()?),
            b'[' => {
                self.i += 1;
                let mut a = Vec::new();
                self.ws();
                if !self.eat("]") {
                    loop {
                        a.push(self.value()?);
                        self.ws();
                        if self.eat("]") {
                            break;
                        }
                        if !self.eat(",") {
                            return None;
                        }
                    }
                }
                Json::Arr(a)
            }
            b'{' => {
                self.i += 1;
                let mut o = Vec::new();
                self.ws();
                if !self.eat("}") {
                    loop {
                        self.ws();
                        let k = self.string()?;
                        self.ws();
                        if !self.eat(":") {
                            return None;
                        }
                        o.push((k, self.value()?));
                        self.ws();
                        if self.eat("}") {
                            break;
                        }
                        if !self.eat(",") {
                            return None;
                        }
                    }
                }
                Json::Obj(o)
            }
            _ => {
                let start = self.i;
                while self.i < self.c.len() && matches!(self.c[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                    self.i += 1;
                }
                Json::Num(std::str::from_utf8(&self.c[start..self.i]).ok()?.parse().ok()?)
            }
        };
        self.depth -= 1;
        Some(v)
    }

    fn string(&mut self) -> Option<String> {
        if self.c.get(self.i) != Some(&b'"') {
            return None;
        }
        self.i += 1;
        let mut out: Vec<u16> = Vec::new();
        let mut bytes = Vec::new();
        loop {
            let b = *self.c.get(self.i)?;
            self.i += 1;
            match b {
                b'"' => break,
                b'\\' => {
                    let e = *self.c.get(self.i)?;
                    self.i += 1;
                    let ch = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let hex = std::str::from_utf8(self.c.get(self.i..self.i + 4)?).ok()?;
                            self.i += 4;
                            out.clear();
                            out.push(u16::from_str_radix(hex, 16).ok()?);
                            // A surrogate pair is two escapes.
                            if (0xd800..0xdc00).contains(&out[0]) && self.c[self.i..].starts_with(b"\\u") {
                                let hex = std::str::from_utf8(self.c.get(self.i + 2..self.i + 6)?).ok()?;
                                out.push(u16::from_str_radix(hex, 16).ok()?);
                                self.i += 6;
                            }
                            let s = String::from_utf16_lossy(&out);
                            bytes.extend_from_slice(s.as_bytes());
                            continue;
                        }
                        _ => return None,
                    };
                    let mut buf = [0u8; 4];
                    bytes.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                b => bytes.push(b),
            }
        }
        String::from_utf8(bytes).ok()
    }
}

fn obj(fields: Vec<(&str, Json)>) -> Json {
    Json::Obj(fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn s(text: impl Into<String>) -> Json {
    Json::Str(text.into())
}

fn n(v: impl Into<f64>) -> Json {
    Json::Num(v.into())
}

// ------------------------------------------------------------ Positions

/// A place in a file, 0-based, with the column in UTF-16 code units.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct At {
    line: u32,
    col: u32,
}

/// The protocol's position of a compiler `Pos` (1-based, in characters).
fn at_of(src: &str, pos: Pos) -> At {
    let line = pos.line.saturating_sub(1);
    let text = src.lines().nth(line as usize).unwrap_or("");
    let col = text.chars().take(pos.col.saturating_sub(1) as usize).map(char::len_utf16).sum::<usize>();
    At { line, col: col as u32 }
}

/// The compiler `Pos` (1-based, in characters) of a protocol position.
fn pos_of(src: &str, at: At) -> Pos {
    let text = src.lines().nth(at.line as usize).unwrap_or("");
    let mut units = 0u32;
    let mut chars = 0u32;
    for c in text.chars() {
        if units >= at.col {
            break;
        }
        units += c.len_utf16() as u32;
        chars += 1;
    }
    Pos { line: at.line + 1, col: chars + 1, file: 0 }
}

fn position(at: At) -> Json {
    obj(vec![("line", n(at.line)), ("character", n(at.col))])
}

fn range(a: At, b: At) -> Json {
    obj(vec![("start", position(a)), ("end", position(b))])
}

/// The length in characters of the token at `pos`, at least 1.
fn token_len(src: &str, pos: Pos) -> u32 {
    let text = src.lines().nth(pos.line.saturating_sub(1) as usize).unwrap_or("");
    let rest: Vec<char> = text.chars().skip(pos.col.saturating_sub(1) as usize).collect();
    let word = rest.iter().take_while(|c| c.is_alphanumeric() || **c == '_').count();
    word.max(1).min(rest.len().max(1)) as u32
}

/// The protocol range of the token at `pos` (for a `.` before a name, as
/// an error about a field has it, the name).
fn token_range(src: &str, pos: Pos) -> Json {
    let text = src.lines().nth(pos.line.saturating_sub(1) as usize).unwrap_or("");
    let mut rest = text.chars().skip(pos.col.saturating_sub(1) as usize);
    let pos = match (rest.next(), rest.next()) {
        (Some('.'), Some(c)) if c.is_alphanumeric() || c == '_' => Pos { col: pos.col + 1, ..pos },
        _ => pos,
    };
    let a = at_of(src, pos);
    let b = at_of(src, Pos { col: pos.col + token_len(src, pos), ..pos });
    range(a, b)
}

// --------------------------------------------------------------- Index

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Fn,
    Struct,
    Const,
    Enum,
    Variant,
    Mod,
    Field,
}

impl Kind {
    /// The protocol's `SymbolKind`.
    fn symbol(self) -> u32 {
        match self {
            Kind::Mod => 2,
            Kind::Field => 8,
            Kind::Enum => 10,
            Kind::Fn => 12,
            Kind::Const => 14,
            Kind::Variant => 22,
            Kind::Struct => 23,
        }
    }

    /// The protocol's `CompletionItemKind`.
    fn completion(self) -> u32 {
        match self {
            Kind::Fn => 3,
            Kind::Field => 5,
            Kind::Mod => 9,
            Kind::Enum => 13,
            Kind::Variant => 20,
            Kind::Const => 21,
            Kind::Struct => 22,
        }
    }
}

/// Something a file declares.
#[derive(Clone, Debug)]
struct Decl {
    name: String,
    kind: Kind,
    /// Where its name is.
    pos: Pos,
    /// Where its declaration starts and ends (the last token's place).
    start: Pos,
    end: Pos,
    /// The modules it is in, in its file (`mod a { .. }`).
    path: Vec<String>,
    doc: Option<String>,
    children: Vec<Decl>,
}

/// The declarations in a file's tokens, nested.
fn declarations(toks: &[Token]) -> Vec<Decl> {
    let mut i = 0;
    decls_in(toks, &mut i, &mut Vec::new(), false)
}

fn ident(t: Option<&Token>) -> Option<&str> {
    match t.map(|t| &t.tok) {
        Some(Tok::Ident(s)) => Some(s),
        _ => None,
    }
}

fn punct(t: Option<&Token>, p: &str) -> bool {
    matches!(t.map(|t| &t.tok), Some(Tok::Punct(q)) if *q == p)
}

/// The index of the token that closes the bracket at `i`.
fn matching(toks: &[Token], i: usize) -> usize {
    let mut depth = 0i32;
    for (k, t) in toks.iter().enumerate().skip(i) {
        match &t.tok {
            Tok::Punct("(" | "[" | "{") => depth += 1,
            Tok::Punct(")" | "]" | "}") => {
                depth -= 1;
                if depth == 0 {
                    return k;
                }
            }
            Tok::Eof => return k.saturating_sub(1),
            _ => {}
        }
    }
    toks.len().saturating_sub(1)
}

fn decls_in(toks: &[Token], i: &mut usize, path: &mut Vec<String>, inner: bool) -> Vec<Decl> {
    let mut out = Vec::new();
    // Where the item's attributes and `pub` start.
    let mut start: Option<usize> = None;
    while *i < toks.len() {
        let t = &toks[*i];
        match &t.tok {
            Tok::Eof => break,
            Tok::Punct("}") if inner => {
                *i += 1;
                break;
            }
            Tok::Punct("#") => {
                start.get_or_insert(*i);
                // `#[..]`.
                if punct(toks.get(*i + 1), "[") {
                    *i = matching(toks, *i + 1) + 1;
                } else {
                    *i += 1;
                }
                continue;
            }
            Tok::Ident(w) if w == "pub" => {
                start.get_or_insert(*i);
                *i += 1;
                continue;
            }
            Tok::Ident(w) if matches!(w.as_str(), "fn" | "struct" | "const" | "enum" | "mod" | "static") => {
                let kind = match w.as_str() {
                    "fn" => Kind::Fn,
                    "struct" => Kind::Struct,
                    "enum" => Kind::Enum,
                    "mod" => Kind::Mod,
                    _ => Kind::Const,
                };
                let first = start.take().unwrap_or(*i);
                let Some(name) = ident(toks.get(*i + 1)).map(str::to_string) else {
                    *i += 1;
                    continue;
                };
                let name_tok = &toks[*i + 1];
                let doc = toks[first].doc.clone().or_else(|| t.doc.clone());
                let mut d = Decl { name, kind, pos: name_tok.pos, start: toks[first].pos, end: name_tok.pos, path: path.clone(), doc, children: Vec::new() };
                *i += 2;
                match kind {
                    Kind::Mod if punct(toks.get(*i), "{") => {
                        *i += 1;
                        path.push(d.name.clone());
                        d.children = decls_in(toks, i, path, true);
                        path.pop();
                        d.end = toks[i.saturating_sub(1)].pos;
                    }
                    Kind::Struct | Kind::Enum => {
                        // To its `{`, then its fields or variants.
                        while *i < toks.len() && !punct(toks.get(*i), "{") && !punct(toks.get(*i), ";") && toks[*i].tok != Tok::Eof {
                            *i += 1;
                        }
                        if punct(toks.get(*i), "{") {
                            let close = matching(toks, *i);
                            d.children = members(toks, *i + 1, close, kind, path, &d.name);
                            *i = close;
                        }
                        d.end = toks[(*i).min(toks.len() - 1)].pos;
                        *i += 1;
                    }
                    _ => {
                        // To its body's end, or its `;`.
                        let mut depth = 0i32;
                        while *i < toks.len() {
                            match &toks[*i].tok {
                                Tok::Punct("(" | "[" | "{") => depth += 1,
                                Tok::Punct(")" | "]") => depth -= 1,
                                Tok::Punct("}") => {
                                    depth -= 1;
                                    if depth <= 0 && kind == Kind::Fn {
                                        break;
                                    }
                                }
                                Tok::Punct(";") if depth == 0 => break,
                                Tok::Eof => {
                                    *i -= 1;
                                    break;
                                }
                                _ => {}
                            }
                            *i += 1;
                        }
                        d.end = toks[(*i).min(toks.len() - 1)].pos;
                        *i += 1;
                    }
                }
                out.push(d);
            }
            Tok::Punct("{") => {
                // A block that isn't an item's: skip it.
                *i = matching(toks, *i) + 1;
                start = None;
            }
            _ => {
                start = None;
                *i += 1;
            }
        }
    }
    out
}

/// A struct's fields or an enum's variants, between its braces.
fn members(toks: &[Token], from: usize, to: usize, kind: Kind, path: &[String], owner: &str) -> Vec<Decl> {
    let mut out = Vec::new();
    let mut k = from;
    let mut depth = 0;
    let mut expect_name = true;
    let mut doc = None;
    while k < to {
        let t = &toks[k];
        match &t.tok {
            Tok::Punct("(" | "[" | "{") => depth += 1,
            Tok::Punct(")" | "]" | "}") => depth -= 1,
            Tok::Punct(",") if depth == 0 => expect_name = true,
            Tok::Punct("#") if depth == 0 => {
                doc = doc.or(t.doc.clone());
                if punct(toks.get(k + 1), "[") {
                    k = matching(toks, k + 1) + 1;
                    continue;
                }
            }
            Tok::Ident(w) if depth == 0 && expect_name && w != "pub" => {
                let next_ok = if kind == Kind::Struct { punct(toks.get(k + 1), ":") } else { true };
                if next_ok {
                    let mut p = path.to_vec();
                    p.push(owner.to_string());
                    out.push(Decl {
                        name: w.clone(),
                        kind: if kind == Kind::Struct { Kind::Field } else { Kind::Variant },
                        pos: t.pos,
                        start: t.pos,
                        end: t.pos,
                        path: p,
                        doc: doc.take().or(t.doc.clone()),
                        children: Vec::new(),
                    });
                    expect_name = false;
                }
            }
            _ => {}
        }
        if let Some(last) = out.last_mut() {
            if depth >= 0 && !matches!(t.tok, Tok::Punct(",")) {
                last.end = t.pos;
            }
        }
        k += 1;
    }
    out
}

fn flatten<'a>(ds: &'a [Decl], out: &mut Vec<&'a Decl>) {
    for d in ds {
        out.push(d);
        flatten(&d.children, out);
    }
}

// ------------------------------------------------------------- Analysis

/// What one compile of a document found: its files (the document first),
/// their tokens and declarations, and the program if it parsed.
struct Analysis {
    names: Vec<String>,
    sources: Vec<String>,
    tokens: Vec<Vec<Token>>,
    decls: Vec<Vec<Decl>>,
    program: Option<Program>,
    errors: Vec<Error>,
}

fn analyze(path: &str, src: &str, read: &mut dyn FnMut(&str) -> Option<String>) -> Analysis {
    let (program, files) = crate::modules::load(path, src, read);
    let mut errors = Vec::new();
    let program = match program {
        Ok(p) => {
            if let Err(e) = crate::codegen::compile(&p) {
                errors.push(e);
            }
            Some(p)
        }
        Err(e) => {
            errors.push(e);
            None
        }
    };
    let mut all = Vec::new();
    for mut e in errors {
        let more = std::mem::take(&mut e.more);
        all.push(e);
        all.extend(more);
    }
    all.truncate(crate::error::MAX_ERRORS);
    let (mut names, mut sources) = (files.names, files.sources);
    // A file that doesn't parse loads no modules: read the ones it names.
    let root_decls = declarations(&lexer::lex(src).unwrap_or_default());
    let dir = path.rfind('/').map(|i| &path[..=i]).unwrap_or("");
    for d in root_decls.iter().filter(|d| d.kind == Kind::Mod && d.children.is_empty()) {
        for name in [format!("{dir}{}.rt", d.name), format!("{dir}{}/mod.rt", d.name)] {
            if names.contains(&name) {
                break;
            }
            if let Some(text) = read(&name) {
                names.push(name);
                sources.push(text);
                break;
            }
        }
    }
    let tokens: Vec<Vec<Token>> =
        sources.iter().enumerate().map(|(k, s)| lexer::lex_file(s, k as u32).unwrap_or_default()).collect();
    let decls = tokens.iter().map(|t| declarations(t)).collect();
    Analysis { names, sources, tokens, decls, program, errors: all }
}

impl Analysis {
    /// The token at `pos` in file 0, and its index.
    fn token_at(&self, pos: Pos) -> Option<(usize, &Token)> {
        let toks = &self.tokens[0];
        toks.iter().enumerate().rev().find(|(_, t)| {
            t.pos.line == pos.line && t.pos.col <= pos.col && {
                let len = match &t.tok {
                    Tok::Ident(w) => w.chars().count() as u32,
                    Tok::Punct(p) => p.chars().count() as u32,
                    _ => 1,
                };
                pos.col < t.pos.col + len.max(1) || (pos.col == t.pos.col + len && matches!(t.tok, Tok::Ident(_)))
            }
        })
    }

    /// The path written before token `i` of file 0 (`a::b::` before `c`).
    fn qualifier(&self, i: usize) -> Vec<String> {
        let toks = &self.tokens[0];
        let mut path = Vec::new();
        let mut k = i;
        while k >= 2 && punct(toks.get(k - 1), "::") {
            match ident(toks.get(k - 2)) {
                Some(w) => path.insert(0, w.to_string()),
                None => break,
            }
            k -= 2;
        }
        path
    }

    /// The file a module path leads to from file 0 (`["cpi"]` for `cpi::`).
    fn module_file(&self, path: &[String]) -> Option<usize> {
        let last = path.last()?;
        self.names.iter().position(|n| {
            let stem = n.rsplit('/').next().unwrap_or(n);
            stem == format!("{last}.rt") || n.ends_with(&format!("{last}/mod.rt"))
        })
    }

    /// The declarations named `name`, the ones in `file` first, except
    /// fields and variants unless `members`.
    fn find(&self, name: &str, qualifier: &[String], members: bool) -> Vec<(usize, &Decl)> {
        let mut out: Vec<(usize, &Decl)> = Vec::new();
        let files: Vec<usize> = match self.module_file(qualifier) {
            Some(f) if !qualifier.is_empty() => vec![f],
            _ => (0..self.decls.len()).collect(),
        };
        for f in files {
            let mut all = Vec::new();
            flatten(&self.decls[f], &mut all);
            for d in all {
                if d.name != name || (!members && matches!(d.kind, Kind::Field | Kind::Variant)) {
                    continue;
                }
                // `E::A` and `m::f`: the qualifier's last part is its owner.
                if let Some(q) = qualifier.last() {
                    if self.module_file(qualifier).is_none() && d.path.last() != Some(q) {
                        continue;
                    }
                }
                out.push((f, d));
            }
        }
        out
    }

    /// The struct named `name` (perhaps in a module), as the compiler has it.
    fn struct_def(&self, name: &str) -> Option<&StructDef> {
        let program = self.program.as_ref()?;
        let mut found = None;
        walk_items(&program.items, &mut |item| {
            if let Item::Struct(s) = item {
                if s.name == name || s.name.ends_with(&format!("::{name}")) {
                    found.get_or_insert(s);
                }
            }
        });
        found
    }

    /// The variable or parameter `name` that token `i` of file 0 refers to:
    /// the closest declaration before it in the same function.
    fn local(&self, i: usize, name: &str) -> Option<(Pos, String)> {
        let toks = &self.tokens[0];
        let mut k = i;
        while k > 0 {
            k -= 1;
            match &toks[k].tok {
                Tok::Ident(w) if w == "fn" => {
                    // Its parameters.
                    let open = (k..toks.len().min(k + 4)).find(|&j| punct(toks.get(j), "("))?;
                    let close = matching(toks, open);
                    for j in open + 1..close {
                        if ident(toks.get(j)) == Some(name) && punct(toks.get(j + 1), ":") {
                            return Some((toks[j].pos, text_between(toks, j, close, &[","])));
                        }
                    }
                    return None;
                }
                Tok::Ident(w) if w == name && k != i => {
                    let before = |d: usize| ident(toks.get(k.wrapping_sub(d)));
                    let is_let = before(1) == Some("let") || (before(1) == Some("mut") && before(2) == Some("let"));
                    let in_tuple = punct(toks.get(k.wrapping_sub(1)), "(") || punct(toks.get(k.wrapping_sub(1)), ",");
                    let is_for = before(1) == Some("for");
                    if is_let || is_for {
                        return Some((toks[k].pos, text_between(toks, k - 1 - (before(1) == Some("mut")) as usize, toks.len() - 1, &[";", "{"])));
                    }
                    if in_tuple {
                        // `let (a, b) = ..`.
                        let mut j = k;
                        while j > 0 && !punct(toks.get(j), "(") {
                            j -= 1;
                        }
                        if ident(toks.get(j.wrapping_sub(1))) == Some("let") {
                            return Some((toks[k].pos, text_between(toks, j - 1, toks.len() - 1, &[";"])));
                        }
                    }
                }
                _ => {}
            }
        }
        None
    }
}

fn walk_items<'a>(items: &'a [Item], f: &mut dyn FnMut(&'a Item)) {
    for item in items {
        f(item);
        if let Item::Mod(m) = item {
            if let Some(inner) = &m.items {
                walk_items(inner, f);
            }
        }
    }
}

/// Tokens `from` to `to` (or the first of `stops` at depth 0) as text.
fn text_between(toks: &[Token], from: usize, to: usize, stops: &[&str]) -> String {
    let mut out = String::new();
    let mut depth = 0i32;
    for t in &toks[from..=to.min(toks.len() - 1)] {
        let piece = match &t.tok {
            Tok::Ident(w) => w.clone(),
            Tok::Int(v, suffix) => format!("{v}{}", suffix.as_deref().unwrap_or("")),
            Tok::Str(b) => format!("{:?}", String::from_utf8_lossy(b)),
            Tok::Punct(p) => p.to_string(),
            Tok::Other(c) => c.to_string(),
            Tok::Eof => break,
        };
        if let Tok::Punct(p) = &t.tok {
            if depth == 0 && stops.contains(p) && !out.is_empty() {
                break;
            }
            match *p {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => {
                    depth -= 1;
                    if depth < 0 {
                        break;
                    }
                }
                _ => {}
            }
        }
        out.push_str(&piece);
        out.push(' ');
    }
    crate::fmt::format(&out).map(|f| f.trim_end().to_string()).unwrap_or(out)
}

fn type_name(t: Type) -> String {
    match t {
        Type::U8 => "u8".into(),
        Type::U16 => "u16".into(),
        Type::U32 => "u32".into(),
        Type::U64 => "u64".into(),
        Type::U128 => "u128".into(),
        Type::I8 => "i8".into(),
        Type::I16 => "i16".into(),
        Type::I32 => "i32".into(),
        Type::I64 => "i64".into(),
        Type::I128 => "i128".into(),
        Type::Bool => "bool".into(),
        Type::Unit => "()".into(),
        Type::Str => "&str".into(),
        Type::Bytes => "&[u8]".into(),
        Type::Struct(name, m) => format!("&{}{name}", if m { "mut " } else { "" }),
        Type::Tuple(ts) => format!("({})", ts.iter().map(|t| type_name(*t)).collect::<Vec<_>>().join(", ")),
    }
}

fn field_type(f: FieldTy, pubkey: bool) -> String {
    match f {
        FieldTy::Bytes(32) if pubkey => "Pubkey".into(),
        FieldTy::Scalar(t) => type_name(t),
        FieldTy::Bytes(n) => format!("[u8; {n}]"),
        FieldTy::Array(t, n) => format!("[{}; {n}]", type_name(t)),
    }
}

/// A struct's layout, as Markdown.
fn layout_text(s: &StructDef) -> String {
    let l = s.layout();
    let mut out = format!("```rust\nstruct {}  // {} bytes{}\n```\n\n| offset | size | field |\n|---:|---:|---|\n", s.name, l.size, if s.packed { ", packed" } else { "" });
    for (name, off, ty) in &l.fields {
        let pubkey = s.fields.iter().any(|f| f.name == *name && f.pubkey);
        out.push_str(&format!("| {off} | {} | `{name}: {}` |\n", ty.size(), field_type(*ty, pubkey)));
    }
    out
}

// -------------------------------------------------------------- Server

const KEYWORDS: [&str; 26] = [
    "as", "break", "const", "continue", "else", "enum", "false", "fn", "for", "if", "in", "let", "loop", "match", "mod",
    "mut", "pub", "return", "self", "struct", "super", "true", "use", "while", "crate", "emit!",
];

const TYPES: [&str; 15] =
    ["u8", "u16", "u32", "u64", "u128", "i8", "i16", "i32", "i64", "i128", "bool", "Pubkey", "Account", "Signer", "str"];

/// Attributes, each with what it does.
const ATTRIBUTES: [(&str, &str); 26] = [
    ("accounts", "a struct of the accounts an instruction takes"),
    ("instruction(0)", "an instruction handler, by its discriminator"),
    ("error", "an enum of error codes (from 6000)"),
    ("event", "a struct that `emit!` logs as an event"),
    ("account", "account data with a discriminator"),
    ("repr(C)", "C layout"),
    ("repr(C, packed)", "C layout without padding"),
    ("signer", "the account signed the transaction"),
    ("writable", "the account is writable"),
    ("mut", "the account is writable"),
    ("owner(program)", "the account belongs to this program"),
    ("address(\"..\")", "the account has this key"),
    ("seeds(\"..\", ..)", "the account is the program address of these seeds"),
    ("init", "create the account"),
    ("init(payer = p, space = N)", "create the account, paid for by `p`"),
    ("close(to = d)", "close the account into `d` after the instruction"),
    ("has_one(f)", "the data's key field `f` is account `f`'s key"),
    ("constraint(cond)", "a condition the accounts must meet"),
    ("realloc(space = N, payer = p)", "resize the account"),
    ("token(mint = m, authority = a)", "a token account of this mint and authority"),
    ("mint", "a token mint"),
    ("executable", "the account is a program"),
    ("program", "the account is a program"),
    ("total", "the function always returns"),
    ("path = \"file.rt\"", "the file a module is in"),
    ("inline", "inline the function"),
];

/// The protocol's URI of a path, and back.
fn path_of(uri: &str) -> String {
    let p = uri.strip_prefix("file://").unwrap_or(uri);
    let mut out = Vec::new();
    let b = p.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn uri_of(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The language server's state: the open documents, by URI.
#[derive(Default)]
pub struct Server {
    docs: BTreeMap<String, String>,
    shutdown: bool,
    /// The last analysis, by URI, until a document changes.
    cache: std::cell::RefCell<Option<(String, std::rc::Rc<Analysis>)>>,
}

impl Server {
    fn analyze(&self, uri: &str) -> Option<std::rc::Rc<Analysis>> {
        if let Some((u, a)) = &*self.cache.borrow() {
            if u == uri {
                return Some(a.clone());
            }
        }
        let src = self.docs.get(uri)?;
        let path = path_of(uri);
        let open: BTreeMap<String, String> = self.docs.iter().map(|(u, t)| (path_of(u), t.clone())).collect();
        let mut read = |name: &str| open.get(name).cloned().or_else(|| std::fs::read_to_string(name).ok());
        let a = std::rc::Rc::new(analyze(&path, src, &mut read));
        *self.cache.borrow_mut() = Some((uri.to_string(), a.clone()));
        Some(a)
    }

    /// The `textDocument/publishDiagnostics` notification for a document.
    fn diagnostics(&self, uri: &str) -> Json {
        let mut list = Vec::new();
        if let Some(a) = self.analyze(uri) {
            for e in &a.errors {
                if e.pos.file != 0 {
                    // In a module's file: shown at its `mod` line.
                    continue;
                }
                let mut message = e.message.clone();
                if let Some(h) = &e.help {
                    message.push_str(&format!("\n{h}"));
                }
                list.push(obj(vec![
                    ("range", token_range(&a.sources[0], e.pos)),
                    ("severity", n(1)),
                    ("source", s("rattle-svm")),
                    ("message", s(message)),
                ]));
            }
            // Errors in files it loads, at the `mod` that loads them.
            for e in a.errors.iter().filter(|e| e.pos.file != 0) {
                let Some(name) = a.names.get(e.pos.file as usize) else { continue };
                let stem = name.rsplit('/').next().unwrap_or(name).trim_end_matches(".rt");
                let at = a.decls[0].iter().find(|d| d.kind == Kind::Mod && d.name == stem).map(|d| d.pos).unwrap_or(Pos { line: 1, col: 1, file: 0 });
                list.push(obj(vec![
                    ("range", token_range(&a.sources[0], at)),
                    ("severity", n(1)),
                    ("source", s("rattle-svm")),
                    ("message", s(format!("{name}:{}:{}: {}", e.pos.line, e.pos.col, e.message))),
                ]));
            }
        }
        obj(vec![("uri", s(uri)), ("diagnostics", Json::Arr(list))])
    }

    fn hover(&self, uri: &str, at: At) -> Json {
        let Some(a) = self.analyze(uri) else { return Json::Null };
        let pos = pos_of(&a.sources[0], at);
        let Some((i, t)) = a.token_at(pos) else { return Json::Null };
        let Tok::Ident(name) = &t.tok else { return Json::Null };
        let toks = &a.tokens[0];
        let mut text = String::new();
        let after_dot = punct(toks.get(i.wrapping_sub(1)), ".");
        let qualifier = a.qualifier(i);
        if after_dot || (punct(toks.get(i + 1), ":") && !punct(toks.get(i.wrapping_sub(1)), "let")) && a.find(name, &[], false).is_empty() {
            // A field: in each struct that has one by that name.
            let program = a.program.as_ref();
            let mut seen = Vec::new();
            if let Some(p) = program {
                walk_items(&p.items, &mut |item| {
                    if let Item::Struct(st) = item {
                        if let Some((_, off, ty)) = st.layout().fields.iter().find(|f| f.0 == *name) {
                            let pubkey = st.fields.iter().any(|f| f.name == *name && f.pubkey);
                            seen.push(format!("```rust\n{name}: {}\n```\nin `{}`, at offset {off}, {} bytes", field_type(*ty, pubkey), st.name, ty.size()));
                        }
                    }
                });
            }
            if seen.is_empty() {
                for (f, d) in a.find(name, &[], true).into_iter().filter(|d| d.1.kind == Kind::Field) {
                    seen.push(self.describe(&a, f, d));
                }
            }
            text = seen.join("\n\n---\n\n");
        }
        if text.is_empty() && !after_dot {
            if let Some((_, decl)) = a.local(i, name) {
                text = format!("```rust\n{decl}\n```");
            }
        }
        if text.is_empty() && !after_dot {
            let found = a.find(name, &qualifier, true);
            if let Some((f, d)) = found.first() {
                text = self.describe(&a, *f, d);
            }
        }
        if text.is_empty() {
            if let Some((_, what)) = ATTRIBUTES.iter().find(|x| x.0.split('(').next() == Some(name.as_str())) {
                if punct(toks.get(i.wrapping_sub(1)), "[") {
                    text = format!("`#[{name}]`: {what}");
                }
            }
        }
        if text.is_empty() {
            return Json::Null;
        }
        obj(vec![("contents", obj(vec![("kind", s("markdown")), ("value", s(text))])), ("range", token_range(&a.sources[0], t.pos))])
    }

    /// A declaration, as hover shows it.
    fn describe(&self, a: &Analysis, f: usize, d: &Decl) -> String {
        let toks = &a.tokens[f];
        let k = toks.iter().position(|t| t.pos == d.pos).unwrap_or(0);
        // The declaration's keyword, and `pub` before it.
        let kw = k.saturating_sub(1);
        let kw = if kw > 0 && ident(toks.get(kw - 1)) == Some("pub") { kw - 1 } else { kw };
        let mut out = match d.kind {
            Kind::Struct => match a.struct_def(&d.name) {
                Some(st) => layout_text(st),
                None => format!("```rust\nstruct {}\n```", d.name),
            },
            Kind::Fn => {
                // The signature: to the body's `{`, without contracts.
                let sig = text_between(toks, kw, toks.len() - 1, &["{"]);
                let sig = sig.split(" requires").next().unwrap_or(&sig).split(" ensures").next().unwrap_or(&sig).trim().to_string();
                format!("```rust\n{sig}\n```")
            }
            Kind::Const => format!("```rust\n{}\n```", text_between(toks, kw, toks.len() - 1, &[";"])),
            Kind::Mod => format!("```rust\nmod {}\n```", d.name),
            Kind::Enum => format!("```rust\nenum {}\n```", d.name),
            Kind::Variant => format!("```rust\n{}\n```", text_between(toks, k, toks.len() - 1, &[",", "}"])),
            Kind::Field => format!("```rust\n{}\n```", text_between(toks, k, toks.len() - 1, &[",", "}"])),
        };
        if f != 0 {
            out.push_str(&format!("\n\nin `{}`", a.names[f].rsplit('/').next().unwrap_or(&a.names[f])));
        }
        if let Some(doc) = &d.doc {
            out.push_str(&format!("\n\n{doc}"));
        }
        out
    }

    fn definition(&self, uri: &str, at: At) -> Json {
        let Some(a) = self.analyze(uri) else { return Json::Null };
        let pos = pos_of(&a.sources[0], at);
        let Some((i, t)) = a.token_at(pos) else { return Json::Null };
        let Tok::Ident(name) = &t.tok else { return Json::Null };
        let toks = &a.tokens[0];
        let after_dot = punct(toks.get(i.wrapping_sub(1)), ".");
        let location = |f: usize, p: Pos| {
            let target = if f == 0 { uri.to_string() } else { uri_of(&a.names[f]) };
            obj(vec![("uri", s(target)), ("range", token_range(&a.sources[f], p))])
        };
        if !after_dot {
            if let Some((p, _)) = a.local(i, name) {
                return location(0, p);
            }
        }
        let qualifier = a.qualifier(i);
        let found = a.find(name, &qualifier, after_dot);
        let found: Vec<_> = if after_dot { found.into_iter().filter(|d| d.1.kind == Kind::Field).collect() } else { found };
        // A module: its file.
        if let Some((_, d)) = found.first() {
            if d.kind == Kind::Mod && d.children.is_empty() {
                if let Some(f) = a.module_file(&[name.clone()]) {
                    return location(f, Pos { line: 1, col: 1, file: 0 });
                }
            }
        }
        match found.len() {
            0 => Json::Null,
            1 => location(found[0].0, found[0].1.pos),
            _ => Json::Arr(found.iter().map(|(f, d)| location(*f, d.pos)).collect()),
        }
    }

    fn symbols(&self, uri: &str) -> Json {
        let Some(src) = self.docs.get(uri) else { return Json::Null };
        let toks = lexer::lex(src).unwrap_or_default();
        let decls = declarations(&toks);
        fn sym(src: &str, d: &Decl) -> Json {
            let end = Pos { col: d.end.col + token_len(src, d.end), ..d.end };
            let detail = match d.kind {
                Kind::Fn => "fn",
                Kind::Struct => "struct",
                Kind::Const => "const",
                Kind::Enum => "enum",
                Kind::Mod => "mod",
                Kind::Field => "field",
                Kind::Variant => "variant",
            };
            obj(vec![
                ("name", s(&d.name)),
                ("detail", s(detail)),
                ("kind", n(d.kind.symbol())),
                ("range", range(at_of(src, d.start), at_of(src, end))),
                ("selectionRange", token_range(src, d.pos)),
                ("children", Json::Arr(d.children.iter().map(|c| sym(src, c)).collect())),
            ])
        }
        Json::Arr(decls.iter().map(|d| sym(src, d)).collect())
    }

    fn completion(&self, uri: &str, at: At) -> Json {
        let Some(a) = self.analyze(uri) else { return Json::Null };
        let src = &a.sources[0];
        let pos = pos_of(src, at);
        let line: Vec<char> = src.lines().nth(at.line as usize).unwrap_or("").chars().collect();
        let before: String = line[..(pos.col as usize - 1).min(line.len())].iter().collect();
        let typed: String = before.chars().rev().take_while(|c| c.is_alphanumeric() || *c == '_').collect::<Vec<_>>().into_iter().rev().collect();
        let head = &before[..before.len() - typed.len()];
        let item = |label: &str, kind: u32, detail: &str| obj(vec![("label", s(label)), ("kind", n(kind)), ("detail", s(detail))]);
        let mut items = Vec::new();
        if head.trim_end().ends_with("#[") || head.trim_end().ends_with("#![") {
            for (attr, what) in ATTRIBUTES {
                let label = attr.split('(').next().unwrap_or(attr).split(' ').next().unwrap_or(attr);
                items.push(obj(vec![("label", s(label)), ("kind", n(14)), ("detail", s(what)), ("insertText", s(attr))]));
            }
        } else if let Some(obj_text) = head.strip_suffix('.') {
            // Fields of what's before the dot.
            let var: String = obj_text.chars().rev().take_while(|c| c.is_alphanumeric() || *c == '_').collect::<Vec<_>>().into_iter().rev().collect();
            let mut structs: Vec<String> = Vec::new();
            if let Some(i) = a.tokens[0].iter().rposition(|t| t.pos.line < pos.line || t.pos.line == pos.line && t.pos.col < pos.col) {
                if let Some((_, decl)) = a.local(i + 1, &var) {
                    for w in decl.split(|c: char| !c.is_alphanumeric() && c != '_' && c != ':') {
                        let w = w.rsplit("::").next().unwrap_or(w);
                        if a.struct_def(w).is_some() {
                            structs.push(w.to_string());
                        }
                    }
                }
            }
            let mut seen: Vec<String> = Vec::new();
            if let Some(p) = &a.program {
                walk_items(&p.items, &mut |it| {
                    if let Item::Struct(st) = it {
                        let short = st.name.rsplit("::").next().unwrap_or(&st.name);
                        if !structs.is_empty() && !structs.iter().any(|x| x == short) {
                            return;
                        }
                        for (fname, off, ty) in st.layout().fields {
                            if seen.contains(&fname) {
                                continue;
                            }
                            let pubkey = st.fields.iter().any(|f| f.name == fname && f.pubkey);
                            items.push(item(&fname, 5, &format!("{}  ({short} +{off})", field_type(ty, pubkey))));
                            seen.push(fname);
                        }
                    }
                });
            }
            // Accounts structs and others the compiler couldn't read.
            if seen.is_empty() {
                for f in 0..a.decls.len() {
                    let mut all = Vec::new();
                    flatten(&a.decls[f], &mut all);
                    for d in all.into_iter().filter(|d| d.kind == Kind::Field) {
                        if (structs.is_empty() || d.path.last().is_some_and(|o| structs.contains(o))) && !seen.contains(&d.name) {
                            items.push(item(&d.name, 5, d.path.last().map(String::as_str).unwrap_or("")));
                            seen.push(d.name.clone());
                        }
                    }
                }
            }
            for (m, what) in [("key", "&[u8] (32 bytes)"), ("lamports", "u64"), ("data_len", "u64"), ("len()", "u64"), ("as_ptr()", "u64")] {
                if !seen.iter().any(|x| x == m) {
                    items.push(item(m, 2, what));
                }
            }
        } else if let Some(q) = head.strip_suffix("::") {
            // A module's or an enum's items.
            let owner: String = q.chars().rev().take_while(|c| c.is_alphanumeric() || *c == '_').collect::<Vec<_>>().into_iter().rev().collect();
            if let Some(f) = a.module_file(&[owner.clone()]) {
                for d in &a.decls[f] {
                    items.push(item(&d.name, d.kind.completion(), a.names[f].as_str()));
                }
            }
            for f in 0..a.decls.len() {
                let mut all = Vec::new();
                flatten(&a.decls[f], &mut all);
                for d in all {
                    if d.path.last() == Some(&owner) && !matches!(d.kind, Kind::Field) {
                        items.push(item(&d.name, d.kind.completion(), &owner));
                    }
                }
            }
        } else {
            for k in KEYWORDS {
                items.push(item(k, 14, "keyword"));
            }
            for t in TYPES {
                items.push(item(t, 25, "type"));
            }
            for f in 0..a.decls.len() {
                for d in &a.decls[f] {
                    items.push(item(&d.name, d.kind.completion(), if f == 0 { "" } else { a.names[f].as_str() }));
                }
            }
            for b in crate::codegen::BUILTIN_NAMES {
                items.push(item(b, 3, "sol"));
            }
        }
        if !typed.is_empty() {
            items.retain(|i| i.get("label").str().is_some_and(|l| l.starts_with(&typed)));
        }
        obj(vec![("isIncomplete", Json::Bool(false)), ("items", Json::Arr(items))])
    }

    /// Handles one message; returns the messages to send back.
    pub fn handle(&mut self, msg: &Json) -> Vec<Json> {
        let method = msg.get("method").str().unwrap_or("");
        let id = msg.get("id").clone();
        let params = msg.get("params");
        let uri = params.get("textDocument").get("uri").str().unwrap_or("").to_string();
        let at = At {
            line: params.get("position").get("line").num().unwrap_or(0.0) as u32,
            col: params.get("position").get("character").num().unwrap_or(0.0) as u32,
        };
        let reply = |result: Json| obj(vec![("jsonrpc", s("2.0")), ("id", id.clone()), ("result", result)]);
        let notify = |method: &str, params: Json| obj(vec![("jsonrpc", s("2.0")), ("method", s(method)), ("params", params)]);
        if method.starts_with("textDocument/did") || method.starts_with("workspace/") {
            *self.cache.borrow_mut() = None;
        }
        match method {
            "initialize" => vec![reply(obj(vec![
                (
                    "capabilities",
                    obj(vec![
                        ("textDocumentSync", n(1)),
                        ("hoverProvider", Json::Bool(true)),
                        ("definitionProvider", Json::Bool(true)),
                        ("documentSymbolProvider", Json::Bool(true)),
                        ("completionProvider", obj(vec![("triggerCharacters", Json::Arr(vec![s("."), s(":"), s("[")]))])),
                    ]),
                ),
                ("serverInfo", obj(vec![("name", s("rattle-svm")), ("version", s(env!("CARGO_PKG_VERSION")))])),
            ]))],
            "textDocument/didOpen" => {
                let text = params.get("textDocument").get("text").str().unwrap_or("").to_string();
                self.docs.insert(uri.clone(), text);
                vec![notify("textDocument/publishDiagnostics", self.diagnostics(&uri))]
            }
            "textDocument/didChange" => {
                // Whole documents: the last change is the text.
                if let Some(text) = params.get("contentChanges").arr().last().and_then(|c| c.get("text").str()) {
                    self.docs.insert(uri.clone(), text.to_string());
                }
                vec![notify("textDocument/publishDiagnostics", self.diagnostics(&uri))]
            }
            "textDocument/didClose" => {
                self.docs.remove(&uri);
                vec![notify("textDocument/publishDiagnostics", obj(vec![("uri", s(uri)), ("diagnostics", Json::Arr(vec![]))]))]
            }
            "textDocument/hover" => vec![reply(self.hover(&uri, at))],
            "textDocument/definition" => vec![reply(self.definition(&uri, at))],
            "textDocument/documentSymbol" => vec![reply(self.symbols(&uri))],
            "textDocument/completion" => vec![reply(self.completion(&uri, at))],
            "shutdown" => {
                self.shutdown = true;
                vec![reply(Json::Null)]
            }
            _ if id != Json::Null => vec![obj(vec![
                ("jsonrpc", s("2.0")),
                ("id", id),
                ("error", obj(vec![("code", n(-32601)), ("message", s(format!("no method {method}")))])),
            ])],
            // Other notifications: nothing to do.
            _ => Vec::new(),
        }
    }
}

/// Reads one message: its headers, then `Content-Length` bytes.
fn read_message(input: &mut dyn BufRead) -> Option<String> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            if length.is_some() {
                break;
            }
            continue;
        }
        if let Some(v) = line.strip_prefix("Content-Length:") {
            length = v.trim().parse::<usize>().ok();
        }
    }
    let mut body = vec![0u8; length?];
    input.read_exact(&mut body).ok()?;
    String::from_utf8(body).ok()
}

fn write_message(out: &mut dyn Write, msg: &Json) -> std::io::Result<()> {
    let body = msg.text();
    write!(out, "Content-Length: {}\r\n\r\n{body}", body.len())?;
    out.flush()
}

/// Serves the protocol on `input` and `output` until `exit`; the exit code.
pub fn serve(input: &mut dyn BufRead, output: &mut dyn Write) -> i32 {
    let mut server = Server::default();
    while let Some(body) = read_message(input) {
        let Some(msg) = Json::parse(&body) else {
            let err = obj(vec![
                ("jsonrpc", s("2.0")),
                ("id", Json::Null),
                ("error", obj(vec![("code", n(-32700)), ("message", s("not JSON"))])),
            ]);
            if write_message(output, &err).is_err() {
                return 1;
            }
            continue;
        };
        if msg.get("method").str() == Some("exit") {
            return if server.shutdown { 0 } else { 1 };
        }
        for reply in server.handle(&msg) {
            if write_message(output, &reply).is_err() {
                return 1;
            }
        }
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_round_trips() {
        let text = r#"{"a":[1,-2.5,true,null,"x\"\n\u00e9\ud83d\ude00"],"b":{}}"#;
        let v = Json::parse(text).unwrap();
        assert_eq!(v.get("a").arr()[4].str(), Some("x\"\né😀"));
        assert_eq!(Json::parse(&v.text()), Some(v));
        assert_eq!(Json::parse("[1,"), None);
    }

    #[test]
    fn declarations_nest() {
        let src = "/// A vault.\n#[repr(C)]\npub struct Vault {\n    owner: [u8; 32],\n    amount: u64,\n}\nmod m {\n    pub fn f(a: u64) -> u64 { a }\n    const C: u64 = 1;\n}\nenum E { A, B = 3 }\nfn g() {}\n";
        let toks = lexer::lex(src).unwrap();
        let d = declarations(&toks);
        let names: Vec<_> = d.iter().map(|d| (d.name.as_str(), d.kind)).collect();
        assert_eq!(names, [("Vault", Kind::Struct), ("m", Kind::Mod), ("E", Kind::Enum), ("g", Kind::Fn)]);
        assert_eq!(d[0].children.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["owner", "amount"]);
        assert_eq!(d[0].doc.as_deref(), Some("A vault."));
        assert_eq!(d[1].children.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["f", "C"]);
        assert_eq!(d[2].children.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["A", "B"]);
        assert_eq!((d[0].start.line, d[0].end.line), (2, 6));
    }

    #[test]
    fn utf16_columns() {
        let src = "// ≡ 😀 x\nfn f() {}\n";
        let p = Pos { line: 1, col: 8, file: 0 };
        let at = at_of(src, p);
        assert_eq!(at, At { line: 0, col: 8 });
        assert_eq!(pos_of(src, at), p);
    }
}
