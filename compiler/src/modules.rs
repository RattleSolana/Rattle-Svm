//! Modules: `mod name;` loads `name.rt` (or `name/mod.rt`) from the
//! directory of the file that declares it, `#[path = "file.rt"] mod name;`
//! loads that file, and `mod name { .. }` declares a module inline.
//!
//! Each module's items get qualified names (`cpi::account`), and every path
//! in every body is rewritten to those names, following Rust's rules: a
//! module sees its own items and what it imports with `use`; paths may
//! start with `crate`, `self`, `super` or a name in scope; an item from
//! another module must be `pub`, unless it belongs to the module itself or
//! one of its ancestors. The code generator and the interpreter then see a
//! single program.

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::codegen::BUILTIN_NAMES;
use crate::error::{Error, Pos};

/// What a name refers to.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    /// An item: its qualified name, the module that defines it, and
    /// whether it is `pub`.
    Item { full: String, kind: Kind, owner: usize, public: bool },
    /// A module, by index.
    Module(usize, bool),
    /// A builtin from `sol`, by name.
    Sol(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Fn,
    Const,
    Struct,
}

struct Module {
    /// Its path from the root: empty for the root.
    path: Vec<String>,
    parent: Option<usize>,
    /// Functions, constants and structs, with their names unqualified.
    items: Vec<Item>,
    /// Its `use` declarations.
    uses: Vec<(Vec<String>, Pos)>,
    /// Its own items and child modules.
    defs: HashMap<String, Target>,
}

/// The files a compile reads: each file's name and source.
pub struct Files {
    pub names: Vec<String>,
    pub sources: Vec<String>,
    /// The declaration in the root that brought in each file, including
    /// transitive imports. Index zero is the root itself.
    pub imports: Vec<Pos>,
    /// What each file's interface declarations add up to.
    pub interface: crate::accounts::Interface,
    /// Warnings from every loaded source file.
    pub warnings: Vec<Error>,
}

/// Loads the program whose root file is `root` (named `root_name`), reading
/// other files with `read`, and resolves its modules into one program.
/// On an error in another file, the error carries that file's name.
pub fn load(
    root_name: &str,
    root: &str,
    read: &mut dyn FnMut(&str) -> Option<String>,
) -> (Result<Program, Error>, Files) {
    let mut files = Files {
        names: vec![root_name.to_string()],
        sources: vec![root.to_string()],
        imports: vec![Pos::default()],
        interface: Default::default(),
        warnings: Vec::new(),
    };
    let result = load_in(&mut files, read).map_err(|e| annotate(e, &files));
    (result, files)
}

/// Fills in an error's file name (outside the root file) and the text of
/// its line, for `Error::render`.
pub fn annotate(mut e: Error, files: &Files) -> Error {
    e.more = std::mem::take(&mut e.more).into_iter().map(|m| annotate(m, files)).collect();
    let f = e.pos.file as usize;
    if f != 0 && e.file.is_none() {
        e.file = files.names.get(f).cloned();
    }
    if e.line_text.is_none() && e.pos.line > 0 {
        e.line_text = files.sources.get(f).and_then(|s| s.lines().nth(e.pos.line as usize - 1)).map(str::to_string);
    }
    e
}

/// Keep the path used to read a file separate from its name in the
/// program. Normalizing a sibling import like ../lib/math.rt against the
/// host directory first would lose the prefix needed to remove it.
struct Loader<'a> {
    read: &'a mut dyn FnMut(&str) -> Option<String>,
    root_dir: String,
    names: Vec<String>,
}

fn load_in(files: &mut Files, read: &mut dyn FnMut(&str) -> Option<String>) -> Result<Program, Error> {
    let tokens = crate::lexer::lex_file(&files.sources[0], 0)?;
    let root = crate::parser::parse(tokens)?;
    files.interface = root.interface;
    files.warnings = root.warnings;
    let mut modules = Vec::new();
    let root_name = files.names[0].replace('\\', "/");
    let mut loader = Loader {
        read,
        root_dir: dir_of(&root_name),
        names: vec![root_name.rsplit('/').next().unwrap_or_default().to_string()],
    };
    collect(&mut modules, files, &mut loader, root.items, Vec::new(), None, "")?;
    let mut program = resolve(modules)?;
    program.interface = files.interface.clone();
    // A constant used as a generic argument can refer to an account
    // discriminator. Resolve it before evaluating any constants. Function
    // bodies need concrete types and are resolved after specialization.
    crate::accounts::fill_discriminator_constants(&mut program)?;
    crate::mono::expand(&mut program)?;
    crate::accounts::check(&program)?;
    crate::accounts::check_loading(&program, &mut files.warnings)?;
    files.warnings.sort_by_key(|w| (w.pos.file, w.pos.line, w.pos.col));
    program.warnings.clone_from(&files.warnings);
    crate::accounts::fill_discriminators(&mut program)?;
    // The dispatcher lists the instruction arguments for seeds only when
    // some struct's seeds use them.
    let arg_seeds = program.interface.structs.iter().any(|s| !crate::accounts::arg_seeds(&s.fields).is_empty());
    for item in &mut program.items {
        if let crate::ast::Item::Const(c) = item {
            if c.name == "__RATTLE_ARG_SEEDS" {
                c.value.kind = crate::ast::ExprKind::Int(arg_seeds as u128, Some(crate::ast::Type::U64));
            }
        }
    }
    program.files = loader.names;
    Ok(program)
}

/// The directory part of a file name, with a trailing `/`, or "".
fn dir_of(name: &str) -> String {
    match name.rfind('/') {
        Some(i) => name[..=i].to_string(),
        None => String::new(),
    }
}

/// `a/b/../c/./d.rt` as `a/c/d.rt`.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|p| *p != "..") => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    let joined = parts.join("/");
    if path.starts_with('/') { format!("/{joined}") } else { joined }
}

/// Adds a module and, recursively, its children; returns its index.
fn collect(
    modules: &mut Vec<Module>,
    files: &mut Files,
    loader: &mut Loader<'_>,
    items: Vec<Item>,
    path: Vec<String>,
    parent: Option<usize>,
    dir: &str,
) -> Result<usize, Error> {
    let me = modules.len();
    modules.push(Module { path: path.clone(), parent, items: Vec::new(), uses: Vec::new(), defs: HashMap::new() });
    let qualify = |name: &str| if path.is_empty() { name.to_string() } else { format!("{}::{name}", path.join("::")) };
    for item in items {
        let (name, pos, target) = match &item {
            Item::Fn(f) => (f.name.clone(), f.pos, Kind::Fn),
            Item::Const(c) => (c.name.clone(), c.pos, Kind::Const),
            Item::Struct(s) => (s.name.clone(), s.pos, Kind::Struct),
            Item::Use(paths, pos) => {
                modules[me].uses.extend(paths.iter().map(|p| (p.clone(), *pos)));
                continue;
            }
            Item::Mod(m) => {
                if modules[me].defs.contains_key(&m.name) {
                    return Err(Error::at(m.pos, format!("`{}` is defined twice", m.name)));
                }
                let mut child_path = path.clone();
                child_path.push(m.name.clone());
                let (child_items, child_dir) = match &m.items {
                    Some(items) => (items.clone(), format!("{dir}{}/", m.name)),
                    None => {
                        let file = load_file(files, loader, m, dir)?;
                        let dir = dir_of(&loader.names[file as usize]);
                        let tokens = crate::lexer::lex_file(&files.sources[file as usize], file)?;
                        let mut parsed = crate::parser::parse(tokens)?;
                        // Its structs by their paths from the root.
                        for s in &mut parsed.interface.structs {
                            s.name = format!("{}::{}", child_path.join("::"), s.name);
                        }
                        files.warnings.extend(parsed.warnings);
                        files.interface.extend(parsed.interface);
                        (parsed.items, dir)
                    }
                };
                let child = collect(modules, files, loader, child_items, child_path, Some(me), &child_dir)?;
                modules[me].defs.insert(m.name.clone(), Target::Module(child, m.public));
                continue;
            }
        };
        if let Item::Fn(f) = &item {
            if parent.is_some() && f.attrs.iter().any(|a| a == "entrypoint") {
                return Err(Error::at(f.pos, "the `#[entrypoint]` belongs in the root file"));
            }
        }
        let public = match &item {
            Item::Fn(f) => f.public,
            Item::Const(c) => c.public,
            Item::Struct(s) => s.public,
            _ => false,
        };
        let full = qualify(&name);
        if modules[me].defs.insert(name.clone(), Target::Item { full, kind: target, owner: me, public }).is_some() {
            return Err(Error::at(pos, format!("`{name}` is defined twice")));
        }
        modules[me].items.push(item);
    }
    Ok(me)
}

/// Reads the file for `mod name;`, declared in a file in `dir`.
fn load_file(
    files: &mut Files,
    loader: &mut Loader<'_>,
    m: &ModDef,
    dir: &str,
) -> Result<u32, Error> {
    let candidates = match &m.path {
        Some(p) => vec![normalize(&format!("{dir}{p}"))],
        None => vec![normalize(&format!("{dir}{}.rt", m.name)), normalize(&format!("{dir}{}/mod.rt", m.name))],
    };
    let mut tried = Vec::new();
    for relative in candidates {
        let name = normalize(&format!("{}{relative}", loader.root_dir));
        if files.names.contains(&name) {
            return Err(Error::at(m.pos, format!("`{name}` is loaded twice")));
        }
        if let Some(src) = (loader.read)(&name) {
            loader.names.push(relative);
            files.names.push(name);
            files.sources.push(src);
            let import = if m.pos.file == 0 { m.pos } else { files.imports[m.pos.file as usize] };
            files.imports.push(import);
            return Ok(files.names.len() as u32 - 1);
        }
        tried.push(format!("`{name}`"));
    }
    let tried = tried.join(" or ");
    Err(Error::at(m.pos, format!("can't find module `{}`: no file {tried}", m.name)))
}

/// Whether module `from` is `of` or inside it.
fn within(modules: &[Module], from: usize, of: usize) -> bool {
    let mut m = Some(from);
    while let Some(i) = m {
        if i == of {
            return true;
        }
        m = modules[i].parent;
    }
    false
}

/// Whether `target`, defined in module `owner`, is visible from `from`.
fn visible(modules: &[Module], target: &Target, owner: usize, from: usize) -> bool {
    match target {
        Target::Item { public, .. } | Target::Module(_, public) => *public || within(modules, from, owner),
        Target::Sol(_) => true,
    }
}

/// What a name means in each module: its own items, then what it imports.
type Scopes = Vec<HashMap<String, Target>>;

/// Follows `path` from module `from`, through `scopes`, to what it names.
fn follow(modules: &[Module], scopes: &Scopes, from: usize, path: &[String], pos: Pos) -> Result<Target, Error> {
    let mut at = match path[0].as_str() {
        "crate" => Target::Module(0, true),
        "self" => Target::Module(from, true),
        "super" => match modules[from].parent {
            Some(p) => Target::Module(p, true),
            None => return Err(Error::at(pos, "the root file has no `super`")),
        },
        name => scopes[from].get(name).cloned().ok_or_else(|| {
            let e = Error::at(pos, format!("unknown name `{name}`"));
            if BUILTIN_NAMES.contains(&name) {
                e.help(format!("`{name}` is a builtin: add `use sol::{name};` to this module, or write `sol::{name}`"))
            } else {
                e.maybe_help(crate::error::did_you_mean(name, scopes[from].keys().map(String::as_str)))
            }
        })?,
    };
    for (k, seg) in path.iter().enumerate().skip(1) {
        let Target::Module(m, _) = at else {
            return Err(Error::at(pos, format!("`{}` is not a module", path[..k].join("::"))));
        };
        at = match seg.as_str() {
            "super" => match modules[m].parent {
                Some(p) => Target::Module(p, true),
                None => return Err(Error::at(pos, "the root file has no `super`")),
            },
            "self" => Target::Module(m, true),
            _ => {
                let t = modules[m]
                    .defs
                    .get(seg)
                    .cloned()
                    .ok_or_else(|| {
                        Error::at(pos, format!("module `{}` has no `{seg}`", name_of(modules, m)))
                            .maybe_help(crate::error::did_you_mean(seg, modules[m].defs.keys().map(String::as_str)))
                    })?;
                if !visible(modules, &t, m, from) {
                    return Err(Error::at(pos, format!("`{seg}` is private to module `{}`; mark it `pub`", name_of(modules, m))));
                }
                t
            }
        };
    }
    Ok(at)
}

fn name_of(modules: &[Module], m: usize) -> String {
    if modules[m].path.is_empty() { "crate".to_string() } else { modules[m].path.join("::") }
}

/// Builds every module's scope: own items, then `use` imports. Imports can
/// depend on each other (a glob takes whatever the other module can see),
/// so they repeat until nothing changes; then each `use` must resolve.
fn scopes(modules: &[Module]) -> Result<Scopes, Error> {
    let mut scopes: Scopes = modules.iter().map(|m| m.defs.clone()).collect();
    let glob = |path: &[String]| path.last().map(String::as_str) == Some("*");
    for _ in 0..64 {
        let mut changed = false;
        for (i, m) in modules.iter().enumerate() {
            for (path, pos) in &m.uses {
                let mut add: Vec<(String, Target)> = Vec::new();
                if path[0] == "sol" {
                    if glob(path) {
                        add.extend(BUILTIN_NAMES.iter().map(|n| (n.to_string(), Target::Sol(n.to_string()))));
                    } else if let Some(n) = path.last() {
                        add.push((n.clone(), Target::Sol(n.clone())));
                    }
                } else if glob(path) {
                    if let Ok(Target::Module(src, _)) = follow(modules, &scopes, i, &path[..path.len() - 1], *pos) {
                        for (name, t) in &scopes[src] {
                            // What `i` could name as `src::name`.
                            let ok = match t {
                                Target::Item { owner, .. } => visible(modules, t, *owner, i),
                                Target::Module(_, public) => *public || within(modules, i, src),
                                Target::Sol(_) => true,
                            };
                            if ok {
                                add.push((name.clone(), t.clone()));
                            }
                        }
                    }
                } else if let Ok(t) = follow(modules, &scopes, i, path, *pos) {
                    let name = path.last().cloned().unwrap_or_default();
                    if let Some(old) = scopes[i].get(&name) {
                        if *old != t && modules[i].defs.contains_key(&name) {
                            return Err(Error::at(*pos, format!("`{name}` is defined twice")));
                        }
                    }
                    add.push((name, t));
                }
                for (name, t) in add {
                    // Own items win over imports, and the first import wins.
                    if !scopes[i].contains_key(&name) {
                        scopes[i].insert(name, t);
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    for (i, m) in modules.iter().enumerate() {
        for (path, pos) in &m.uses {
            if path[0] == "sol" {
                continue;
            }
            let target = if glob(path) { &path[..path.len() - 1] } else { &path[..] };
            match follow(modules, &scopes, i, target, *pos)? {
                Target::Module(..) => {}
                _ if glob(path) => return Err(Error::at(*pos, format!("`{}` is not a module", target.join("::")))),
                _ => {}
            }
        }
    }
    Ok(scopes)
}

fn resolve(modules: Vec<Module>) -> Result<Program, Error> {
    let scopes = scopes(&modules)?;
    let mut items = Vec::new();
    // The builtins every module imports, for the code generator.
    let mut sol_uses = Vec::new();
    for m in &modules {
        for (path, pos) in &m.uses {
            if path[0] == "sol" {
                sol_uses.push((path.clone(), *pos));
            }
        }
    }
    for (path, pos) in sol_uses {
        items.push(Item::Use(vec![path], pos));
    }
    for (i, m) in modules.iter().enumerate() {
        let r = Resolver { modules: &modules, scopes: &scopes, module: i, locals: Vec::new(), generics: Vec::new() };
        for item in &m.items {
            items.push(r.item(item)?);
        }
    }
    crate::ast::size_structs(&mut items, true)?;
    Ok(Program { items, interface: Default::default(), files: Vec::new(), warnings: Vec::new() })
}

struct Resolver<'a> {
    modules: &'a [Module],
    scopes: &'a Scopes,
    module: usize,
    /// Local variables in scope, innermost last.
    locals: Vec<HashSet<String>>,
    /// In a generic function: its type parameters, which `mono` replaces.
    generics: Vec<String>,
}

impl Resolver<'_> {
    fn qualified(&self, name: &str) -> String {
        let path = &self.modules[self.module].path;
        if path.is_empty() { name.to_string() } else { format!("{}::{name}", path.join("::")) }
    }

    fn item(&self, item: &Item) -> Result<Item, Error> {
        let mut r = Resolver { modules: self.modules, scopes: self.scopes, module: self.module, locals: vec![HashSet::new()], generics: Vec::new() };
        Ok(match item {
            Item::Fn(f) => {
                let mut f = f.clone();
                f.name = self.qualified(&f.name);
                // Type parameters stay as they are; const ones are values.
                for (g, c) in f.generics.iter().zip(&f.consts) {
                    if *c {
                        r.locals[0].insert(g.clone());
                    } else {
                        r.generics.push(g.clone());
                    }
                }
                for p in &mut f.params {
                    p.ty = r.ty(p.ty, p.pos)?;
                    r.locals[0].insert(p.name.clone());
                }
                f.ret = r.ty(f.ret, f.pos)?;
                r.block(&mut f.body)?;
                Item::Fn(f)
            }
            Item::Const(c) => {
                let mut c = c.clone();
                c.name = self.qualified(&c.name);
                c.ty = r.ty(c.ty, c.pos)?;
                r.expr(&mut c.value)?;
                Item::Const(c)
            }
            Item::Struct(s) => {
                let mut s = s.clone();
                s.name = self.qualified(&s.name);
                for f in &mut s.fields {
                    f.ty = match f.ty {
                        FieldTy::Scalar(t) => FieldTy::Scalar(r.ty(t, f.pos)?),
                        FieldTy::Structs(t, n, s, a) => FieldTy::Structs(r.ty(t, f.pos)?, n, s, a),
                        FieldTy::Embed(t, s, a) => FieldTy::Embed(r.ty(t, f.pos)?, s, a),
                        FieldTy::List(t, n, s, a) => FieldTy::List(r.ty(t, f.pos)?, n, s, a),
                        other => other,
                    };
                }
                Item::Struct(s)
            }
            other => other.clone(),
        })
    }

    fn is_local(&self, name: &str) -> bool {
        self.locals.iter().any(|s| s.contains(name))
    }

    /// What a path names, or `None` for one left to the code generator
    /// (a builtin, `u64::MAX`, or an unknown name in the root file, which
    /// it reports).
    fn lookup(&self, path: &[String], pos: Pos) -> Result<Option<Target>, Error> {
        if path[0] == "sol" || (path.len() == 2 && (Type::from_name(&path[0]).is_some() || path[0] == "Pubkey")) {
            return Ok(None);
        }
        match follow(self.modules, self.scopes, self.module, path, pos) {
            Ok(t) => Ok(Some(t)),
            Err(_) if path.len() == 1 && self.module == 0 => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// A path in an expression or a call, rewritten to a qualified name.
    fn path(&self, path: &mut Vec<String>, pos: Pos) -> Result<(), Error> {
        if path.len() == 1 && (self.is_local(&path[0]) || path[0] == "Some" || path[0] == "None") {
            return Ok(());
        }
        // `T::SIZE`, `T::at(..)`: `mono` gives `T`.
        if self.generics.contains(&path[0]) {
            return Ok(());
        }
        // `S::at` and `S::SIZE` for a struct `S`, wherever it is.
        if path.len() >= 2 && (matches!(path.last().map(String::as_str), Some("at" | "SIZE" | "DISCRIMINATOR" | "load" | "slice_at" | "zeroed")) || path.last().is_some_and(|l| l.starts_with("__emit__"))) {
            if let Ok(Some(Target::Item { full, kind: Kind::Struct, .. })) = self.lookup(&path[..path.len() - 1], pos) {
                let last = path.last().cloned().unwrap_or_default();
                // `S::load(input)` for an `#[accounts]` struct: its loader;
                // `emit!(E { .. })`: the event's function.
                *path = if last == "load" {
                    vec![format!("{full}__load")]
                } else if last.starts_with("__emit__") {
                    vec![format!("{full}{last}")]
                } else {
                    vec![full, last]
                };
                return Ok(());
            }
        }
        match self.lookup(path, pos)? {
            None => Ok(()),
            Some(Target::Item { full, kind: Kind::Struct, .. }) => {
                Err(Error::at(pos, format!("`{full}` is a struct; `{full}::at(address)` makes a reference to one")))
            }
            Some(Target::Item { full, .. }) => {
                *path = vec![full];
                Ok(())
            }
            Some(Target::Sol(name)) => {
                *path = vec![name];
                Ok(())
            }
            Some(Target::Module(..)) => Err(Error::at(pos, format!("`{}` is a module", path.join("::")))),
        }
    }

    fn ty(&self, t: Type, pos: Pos) -> Result<Type, Error> {
        match t {
            Type::Option(inner) => return Ok(Type::option(self.ty(*inner, pos)?)),
            Type::Slice(inner) => return Ok(Type::slice(self.ty(*inner, pos)?)),
            _ => {}
        }
        let (name, mutable, value) = match t {
            Type::Struct(name, mutable) => (name, mutable, false),
            Type::Val(name, mutable) => (name, mutable, true),
            Type::Tuple(ts) => return Ok(Type::tuple(ts.iter().map(|t| self.ty(*t, pos)).collect::<Result<_, _>>()?)),
            _ => return Ok(t),
        };
        if self.generics.iter().any(|g| g == name) {
            return Ok(t);
        }
        let path: Vec<String> = name.split("::").map(str::to_string).collect();
        match self.lookup(&path, pos)? {
            Some(Target::Item { full, kind: Kind::Struct, .. }) if value => Ok(Type::Val(Box::leak(full.into_boxed_str()), mutable)),
            Some(Target::Item { full, kind: Kind::Struct, .. }) => Ok(Type::struct_ref(&full, mutable)),
            None => Ok(t),
            Some(_) => Err(Error::at(pos, format!("`{name}` is not a struct"))),
        }
    }

    fn block(&mut self, b: &mut Block) -> Result<(), Error> {
        self.locals.push(HashSet::new());
        for s in &mut b.stmts {
            match s {
                Stmt::Let { name, ty, init, pos, .. } => {
                    self.expr(init)?;
                    if let Some(t) = ty {
                        *t = self.ty(*t, *pos)?;
                    }
                    self.locals.last_mut().unwrap().insert(name.clone());
                }
                Stmt::Expr(e) => self.expr(e)?,
            }
        }
        if let Some(t) = &mut b.tail {
            self.expr(t)?;
        }
        self.locals.pop();
        Ok(())
    }

    fn expr(&mut self, e: &mut Expr) -> Result<(), Error> {
        let pos = e.pos;
        match &mut e.kind {
            ExprKind::Int(..) | ExprKind::Bool(_) | ExprKind::Str(_) | ExprKind::Break | ExprKind::Continue => {}
            ExprKind::Path(p) => self.path(p, pos)?,
            ExprKind::Call(p, args) => {
                self.path(p, pos)?;
                for a in args {
                    self.expr(a)?;
                }
            }
            ExprKind::Generic(p, gargs, args) => {
                self.path(p, pos)?;
                for g in gargs.iter_mut() {
                    match g {
                        // A name that is a `const` (or a const parameter):
                        // a value, not a type.
                        GenericArg::Type(Type::Val(name, _)) if !self.generics.iter().any(|x| x == name) => {
                            let path: Vec<String> = name.split("::").map(str::to_string).collect();
                            let is_value = (path.len() == 1 && self.is_local(&path[0]))
                                || matches!(self.lookup(&path, pos), Ok(Some(Target::Item { kind: Kind::Const, .. })));
                            if is_value {
                                let mut e = Expr { kind: ExprKind::Path(path), pos };
                                self.expr(&mut e)?;
                                *g = GenericArg::Const(e);
                            } else {
                                *g = GenericArg::Type(self.ty(Type::Val(name, false), pos)?);
                            }
                        }
                        GenericArg::Type(t) => *t = self.ty(*t, pos)?,
                        GenericArg::Const(e) => self.expr(e)?,
                    }
                }
                for a in args {
                    self.expr(a)?;
                }
            }
            ExprKind::Unary(_, x) | ExprKind::Field(x, _) => self.expr(x)?,
            ExprKind::Array(v) | ExprKind::Tuple(v) => {
                for a in v {
                    self.expr(a)?;
                }
            }
            ExprKind::StructLit(name, fields) => {
                if let Type::Val(full, _) = self.ty(Type::Val(Box::leak(name.clone().into_boxed_str()), false), pos)? {
                    *name = full.to_string();
                }
                for (_, a) in fields {
                    self.expr(a)?;
                }
            }
            ExprKind::Repeat(a, b) => {
                self.expr(a)?;
                self.expr(b)?;
            }
            ExprKind::Binary(_, a, b) | ExprKind::Assign(a, _, b) | ExprKind::Index(a, b) => {
                self.expr(a)?;
                self.expr(b)?;
            }
            ExprKind::MethodCall(r, _, args) => {
                self.expr(r)?;
                for a in args {
                    self.expr(a)?;
                }
            }
            ExprKind::Cast(x, t) => {
                self.expr(x)?;
                *t = self.ty(*t, pos)?;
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
