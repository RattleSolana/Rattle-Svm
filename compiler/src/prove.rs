//! Optional source proofs for a deliberately small, pure subset of Rattle.
//! Used by the proof command and builds that explicitly require proofs.

mod expr;
mod solver;
mod spec;

use crate::ast::{ExprKind, FnDef, Item, Program, Type};
use crate::error::{Error, Pos};
use crate::lexer::{self, Tok, Token};
use crate::modules::{self, Files};
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

type Functions<'a> = HashMap<&'a str, (usize, &'a FnDef)>;
// Keep recursive parsing and translation stack frames small.
type Checked<T> = Result<T, Box<Error>>;
type Constants = HashMap<String, (u128, Type)>;

fn unsupported(pos: Pos, what: impl std::fmt::Display) -> Box<Error> {
    Error::at(pos, format!("unsupported in a source proof: {what}")).into()
}

struct Obligation {
    description: String,
    site: Pos,
    inputs: Vec<(String, Type)>,
    offset: usize,
    domain: bool,
}

/// Shared command-line options. Reject repeated flags and positional
/// arguments so a typo cannot accidentally narrow the proof scope.
#[derive(Default, Debug)]
pub struct Flags<'a> {
    pub function: Option<&'a str>,
    pub emit_smt2: Option<&'a Path>,
}

impl<'a> Flags<'a> {
    pub fn parse(args: &'a [String]) -> Option<Self> {
        let mut flags = Self::default();
        for pair in args.chunks(2) {
            let [key, value] = pair else {
                return None;
            };
            if value.is_empty() || value.starts_with('-') {
                return None;
            }
            match key.as_str() {
                "--function" if flags.function.is_none() => flags.function = Some(value),
                "--emit-smt2" if flags.emit_smt2.is_none() => {
                    flags.emit_smt2 = Some(Path::new(value))
                }
                _ => return None,
            }
        }
        Some(flags)
    }
}

/// Checked source properties and their replayable SMT-LIB queries.
/// The ELF digest identifies the selected build from the same
/// inputs. The solver checks the source model only.
#[derive(Debug)]
#[must_use]
#[non_exhaustive]
pub struct Report {
    pub smt2: String,
    pub solver_version: String,
    pub proved: Vec<String>,
    /// Pure helpers expanded at the selected call sites only.
    pub helpers: Vec<String>,
    /// Annotated functions outside the selected call graph.
    pub outside: Vec<String>,
    /// Calls from code outside the model, such as instruction handlers,
    /// to functions with `requires` clauses. Nothing checks that these
    /// callers establish the preconditions; each one is an assumption.
    pub assumptions: Vec<String>,
    pub elf_sha256: String,
    elf_label: &'static str,
}

impl Report {
    /// Write a fresh standalone SMT-LIB file if requested. Never overwrite a
    /// source file or a previous proof, even through a symbolic link.
    pub fn render(&self, emit: Option<&Path>) -> Result<String, String> {
        if let Some(path) = emit {
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(path)
                .map_err(|e| format!("cannot create proof file {} ({e})", path.display()))?;
            if let Err(e) = file
                .write_all(self.smt2.as_bytes())
                .and_then(|_| file.sync_all())
            {
                drop(file);
                let _ = std::fs::remove_file(path);
                return Err(format!("cannot write proof file {} ({e})", path.display()));
            }
        }
        let mut text = String::new();
        for item in &self.proved {
            text.push_str(&format!("proved {item}\n"));
        }
        for name in &self.helpers {
            text.push_str(&format!("checked at call sites only: {name}\n"));
        }
        for name in &self.outside {
            text.push_str(&format!("outside selected scope: {name}\n"));
        }
        for site in &self.assumptions {
            text.push_str(&format!("assumed precondition: {site}\n"));
        }
        if !self.assumptions.is_empty() {
            text.push_str(&format!(
                "{} unproved call site(s) must establish their callee's preconditions\n",
                self.assumptions.len()
            ));
        }
        text.push_str(&format!(
            "{} source obligations checked with Z3 {}\n",
            self.proved.len(),
            self.solver_version
        ));
        text.push_str(
            "Source model only. External callers, account checks and compiled sBPF remain unverified.\n",
        );
        text.push_str(&format!(
            "SMT-LIB SHA-256 {}\n{} ELF SHA-256 (reference only) {}\n",
            sha256(self.smt2.as_bytes()),
            self.elf_label,
            self.elf_sha256
        ));
        Ok(text)
    }
}

struct Module {
    source: String,
    goals: Vec<Obligation>,
    helpers: Vec<String>,
}

/// In SMT-LIB, a zero-argument function is referenced by its name.
fn apply(name: &str, args: &[String]) -> String {
    if args.is_empty() {
        name.to_owned()
    } else {
        format!("({name} {})", args.join(" "))
    }
}

fn conjunction(mut parts: Vec<String>) -> String {
    match parts.len() {
        0 => "true".to_string(),
        1 => parts.remove(0),
        _ => apply("and", &parts),
    }
}

impl Module {
    /// The domain must have a witness. Every other query asks the solver
    /// for a counterexample to a property, which must be unsatisfiable.
    fn query(&mut self, f: &FnDef, site: Pos, label: &str, claim: Option<&str>) {
        let id = self.goals.len();
        let description = format!(
            "{} — {label} (input {}, {}:{})",
            f.name, site.file, site.line, site.col
        );
        let expected = if claim.is_none() { "sat" } else { "unsat" };
        self.source
            .push_str(&format!("; {description}\n; Expected {expected}\n"));
        if let Some(property) = claim {
            self.source
                .push_str(&format!("(push 1)\n(assert (not {property}))\n"));
        }
        self.source
            .push_str(&format!("(echo \"query-{id}\")\n(check-sat)\n"));
        let offset = self.source.len();
        let inputs = f.params.iter().map(|p| (p.name.clone(), p.ty)).collect();
        let goal = Obligation {
            description,
            site,
            inputs,
            offset,
            domain: claim.is_none(),
        };
        if goal.domain && !f.params.is_empty() {
            self.source.push_str(&goal.values());
        }
        self.source.push_str("(echo \"end\")\n");
        if claim.is_some() {
            self.source.push_str("(pop 1)\n");
        }
        self.goals.push(goal);
    }

    fn function(
        &mut self,
        i: usize,
        f: &FnDef,
        body: expr::Model,
        clauses: &[spec::Clause],
    ) -> Checked<()> {
        let ret = expr::sort(f.ret, f.pos)?;
        let mut names = Vec::new();
        let mut params = Vec::new();
        let mut args = Vec::new();
        let mut actual = Vec::new();
        let mut values = Vec::new();
        let mut valid = Vec::new();
        let mut assumptions = Vec::new();
        for (k, p) in f.params.iter().enumerate() {
            let ty = expr::sort(p.ty, p.pos)?;
            names.push(format!("x{k} = {}", p.name));
            params.push(format!("(x{k} {ty})"));
            args.push(format!("x{k}"));
            actual.push(format!("(a{k} Eval{ty})"));
            values.push(format!("(val{ty} a{k})"));
            valid.push(format!("(ok{ty} a{k})"));
            if matches!(p.ty, Type::U64 | Type::U128) {
                assumptions.push(format!("(fits x{k} {})", p.ty.max()));
            }
        }
        let pre: Vec<_> = clauses.iter().filter(|c| c.requires).collect();
        assumptions.extend(pre.iter().map(|c| c.smt("")));
        let domain = conjunction(assumptions);
        let formals = params.join(" ");
        let model = format!("model{i}");
        let requires = format!("domain{i}");
        let header = format!(
            "; Function {} (input {}, line {}) {}",
            f.name,
            f.pos.file,
            f.pos.line,
            names.join(", ")
        );
        self.source.push_str(header.trim_end());
        self.source.push_str(&format!(
            "\n(define-fun {requires} ({formals}) Bool\n  {domain})\n"
        ));
        self.source.push_str(&format!(
            "(define-fun {model} ({formals}) Eval{ret}\n  {})\n",
            body.term
        ));
        // All arguments must succeed, even those the callee never reads.
        // Include its actual body and domain. Never assume a postcondition.
        valid.push(apply(&requires, &values));
        self.source.push_str(&format!(
            "(define-fun call{i} ({}) Eval{ret}\n  (after{ret} {} {}))\n\n",
            actual.join(" "),
            conjunction(valid),
            apply(&model, &values)
        ));
        if annotation_count(f) == 0 {
            self.helpers.push(f.name.clone());
            self.source
                .push_str("; Checked at call sites only. No separate claim.\n\n");
            return Ok(());
        }

        self.source.push_str("(push 1)\n");
        for (k, p) in f.params.iter().enumerate() {
            self.source.push_str(&format!(
                "(declare-const x{k} {})\n",
                expr::sort(p.ty, p.pos)?
            ));
        }
        self.source.push_str(&format!(
            "(assert {})\n(define-fun result () Eval{ret} {})\n",
            apply(&requires, &args),
            apply(&model, &args)
        ));
        let labels = pre
            .iter()
            .map(|c| c.label.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let title = if labels.is_empty() {
            "input domain"
        } else {
            &labels
        };
        self.query(f, pre.first().map_or(f.pos, |c| c.pos), title, None);

        let safe = format!("(ok{ret} result)");
        let mut checks = vec!["arithmetic safety"];
        if body.abort_guards {
            checks.push("abort guards");
        }
        if !body.calls.is_empty() {
            checks.push("callee preconditions");
        }
        checks.extend(
            f.attrs
                .iter()
                .filter(|s| matches!(s.as_str(), "total" | "never_panics"))
                .map(String::as_str),
        );
        self.query(
            f,
            f.pos,
            &format!("{} under the preconditions", checks.join(", ")),
            Some(&safe),
        );
        for c in clauses.iter().filter(|c| !c.requires) {
            let post = c.smt(&format!("(val{ret} result)"));
            self.query(f, c.pos, &c.label, Some(&format!("(and {safe} {post})")));
        }
        self.source.push_str("(pop 1)\n\n");
        Ok(())
    }
}

/// Cover every warning, including annotations which were erased from a
/// function's body. Classify by source tokens, never by diagnostic text.
fn sites(files: &Files, program: &Program) -> Checked<Vec<Vec<Token>>> {
    let mut tokens = vec![Vec::new(); files.sources.len()];
    for w in &program.warnings {
        let file = w.pos.file as usize;
        if tokens[file].is_empty() {
            tokens[file] = lexer::lex_file(&files.sources[file], w.pos.file)?;
        }
        let ts = from_pos(&tokens[file], w.pos);
        let clause = matches!(ts.first().map(|t| &t.tok),Some(Tok::Ident(k)) if k=="requires" || k=="ensures");
        let mark = matches!(ts, [
            Token {tok:Tok::Punct("#"),..}, Token {tok:Tok::Punct("["),..},
            Token {tok:Tok::Ident(k),..}, Token {tok:Tok::Punct("]"),..}, ..
        ] if k=="total" || k=="never_panics");
        if !clause && !mark {
            return Err(unsupported(w.pos, &w.message));
        }
    }
    Ok(tokens)
}

fn from_pos(tokens: &[Token], pos: Pos) -> &[Token] {
    let i = tokens.partition_point(|t| (t.pos.line, t.pos.col) < (pos.line, pos.col));
    tokens
        .get(i..)
        .filter(|s| s.first().is_some_and(|t| t.pos == pos))
        .unwrap_or_default()
}

fn annotation_count(f: &FnDef) -> usize {
    f.contracts.len()
        + f.attrs
            .iter()
            .filter(|s| matches!(s.as_str(), "total" | "never_panics"))
            .count()
}

/// Establish the transitive proof scope before writing definitions. A
/// function cannot be an unchecked assumption, even under --function.
/// Postorder also makes forward references work without recursion.
fn plan(
    definitions: &[&FnDef],
    selected: Option<&str>,
    constants: &Constants,
) -> Checked<Vec<(usize, expr::Model)>> {
    enum Visit {
        Begin(usize),
        Finish(usize, expr::Model),
    }
    #[derive(Clone, Copy)]
    enum State {
        Unseen,
        Active,
        Done,
    }
    let mut state = vec![State::Unseen; definitions.len()];
    let functions: Functions = definitions
        .iter()
        .enumerate()
        .map(|(i, &f)| (f.name.as_str(), (i, f)))
        .collect();
    let mut todo = Vec::new();
    for (i, f) in definitions.iter().enumerate().rev() {
        if annotation_count(f) != 0 && selected.is_none_or(|name| name == f.name) {
            todo.push(Visit::Begin(i));
        }
    }
    let mut order = Vec::new();
    while let Some(visit) = todo.pop() {
        match visit {
            Visit::Finish(i, body) => {
                state[i] = State::Done;
                order.push((i, body));
            }
            Visit::Begin(i) => {
                let f = definitions[i];
                match state[i] {
                    State::Done => continue,
                    State::Active => {
                        return Err(unsupported(
                            f.pos,
                            format!("recursive call to `{}`", f.name),
                        ))
                    }
                    State::Unseen => state[i] = State::Active,
                }
                let model = expr::model(f, constants, &functions).map_err(|e| in_function(f, e))?;
                let calls = model.calls.clone();
                todo.push(Visit::Finish(i, model));
                todo.extend(calls.into_iter().rev().map(Visit::Begin));
            }
        }
    }
    Ok(order)
}

fn in_function(f: &FnDef, mut e: Box<Error>) -> Box<Error> {
    e.message = format!("`{}`: {}", f.name, e.message);
    e
}

fn generate(
    program: &Program,
    files: &Files,
    selected: Option<&str>,
    elf_label: &str,
    elf_sha256: &str,
) -> Checked<(Module, Vec<String>, Vec<String>)> {
    let start = Pos {
        line: 1,
        col: 1,
        file: 0,
    };
    let tokens = sites(files, program)?;
    let mut definitions = Vec::new();
    let mut covered = 0;
    for item in &program.items {
        let Item::Fn(f) = item else { continue };
        definitions.push(f);
        covered += annotation_count(f);
    }
    if covered != program.warnings.len() {
        return Err(unsupported(start, "unmatched proof annotations"));
    }

    let constants = crate::codegen::eval_consts(program)?;
    let order = plan(&definitions, selected, &constants)?;
    if order.is_empty() {
        let msg = match selected {
            Some(name) => format!("no proof obligations for `{name}` (use its full module path)"),
            None => "no proof obligations in this program".into(),
        };
        return Err(Error::at(start, msg).into());
    }

    let mut module = Module {
        source: include_str!("prove/model.smt2").to_string(),
        goals: Vec::new(),
        helpers: Vec::new(),
    };
    module
        .source
        .push_str("(get-info :name)\n(get-info :version)\n");
    module
        .source
        .push_str("; Source model only. External callers and compiled sBPF remain unverified.\n");
    for (i, src) in files.sources.iter().enumerate() {
        module
            .source
            .push_str(&format!("; Input {i} SHA-256 {}\n", sha256(src.as_bytes())));
    }
    module.source.push_str(&format!(
        "; {elf_label} ELF SHA-256 (reference only) {elf_sha256}\n"
    ));
    let mut included = vec![false; definitions.len()];
    for (i, _) in &order {
        included[*i] = true;
    }
    let mut outside = Vec::new();
    for (i, f) in definitions.iter().enumerate() {
        if !included[i] && annotation_count(f) > 0 {
            module
                .source
                .push_str(&format!("; Outside selected scope: {}\n", f.name));
            outside.push(f.name.clone());
        }
    }
    let mut assumptions = Vec::new();
    for call in unmodelled_calls(&definitions, &included) {
        // The script names inputs by index, never by path, and leaves out
        // the clause: its digest must not depend on the checkout, and
        // source text spanning lines must not escape the comment.
        let Pos { line, col, file } = call.pos;
        module.source.push_str(&format!(
            "; Assumed precondition: {} (input {file}, {line}:{col}) calls {}\n",
            call.caller.name, call.callee.name
        ));
        assumptions.push(call.describe(files));
    }
    for (i, body) in order {
        let f = definitions[i];
        let mut clauses = Vec::new();
        let site = |p: Pos| (p.file, p.line, p.col);
        let first = program
            .warnings
            .partition_point(|w| site(w.pos) <= site(f.pos));
        for w in &program.warnings[first..] {
            if site(w.pos) >= site(f.body.pos) {
                break;
            }
            let ts = from_pos(&tokens[w.pos.file as usize], w.pos);
            clauses.push(spec::parse(f, &constants, ts).map_err(|e| in_function(f, e))?);
        }
        if clauses.len() != f.contracts.len() {
            return Err(unsupported(f.pos, "unmatched contract sites"));
        }
        module
            .function(i, f, body, &clauses)
            .map_err(|e| in_function(f, e))?;
    }
    module.source.push_str("(exit)\n");
    Ok((module, outside, assumptions))
}

/// A call the model does not check, to a function with preconditions.
struct UnmodelledCall<'a> {
    caller: &'a FnDef,
    callee: &'a FnDef,
    pos: Pos,
}

fn is_requires(clause: &str) -> bool {
    clause.trim_start().starts_with("requires")
}

impl UnmodelledCall<'_> {
    fn describe(&self, files: &Files) -> String {
        let file = files
            .names
            .get(self.pos.file as usize)
            .map_or("?", String::as_str);
        let clauses: Vec<String> = self
            .callee
            .contracts
            .iter()
            .filter(|c| is_requires(c))
            .map(|c| c.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        format!(
            "{} ({file}:{}:{}) calls {}, which {}",
            self.caller.name,
            self.pos.line,
            self.pos.col,
            self.callee.name,
            clauses.join(" and ")
        )
    }
}

/// Calls to functions with `requires` clauses from functions the proof
/// does not model. The model checks preconditions only at modelled call
/// sites, so every call listed here relies on its caller.
fn unmodelled_calls<'a>(definitions: &[&'a FnDef], included: &[bool]) -> Vec<UnmodelledCall<'a>> {
    let guarded: HashMap<&str, &'a FnDef> = definitions
        .iter()
        .filter(|f| f.contracts.iter().any(|c| is_requires(c)))
        .map(|&f| (f.name.as_str(), f))
        .collect();
    let mut calls = Vec::new();
    for (&caller, _) in definitions.iter().zip(included).filter(|(_, &done)| !done) {
        crate::codegen::visit_block(&caller.body, &mut |e| {
            let ExprKind::Call(path, _) = &e.kind else {
                return;
            };
            // The resolver gives user functions one fully qualified segment.
            let [name] = path.as_slice() else { return };
            if let Some(&callee) = guarded.get(name.as_str()) {
                calls.push(UnmodelledCall {
                    caller,
                    callee,
                    pos: e.pos,
                });
            }
        });
    }
    calls
}

fn sha256(bytes: &[u8]) -> String {
    crate::sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Prove the contracts of all annotated functions or one fully qualified
/// function. The selected scope and any omitted functions appear in the
/// report. Unhandled warnings are errors. No artifact is written on failure.
pub fn prove_files(
    root_name: &str,
    root: &str,
    read: &mut dyn FnMut(&str) -> Option<String>,
    selected: Option<&str>,
) -> Result<Report, Box<Error>> {
    let (program, mut files) = modules::load(root_name, root, read);
    let options = crate::Options::default();
    let build = crate::build_loaded(program?, &mut files, options, crate::WarningPolicy::Warn)?;
    check_loaded(root_name, &files, &build, options, selected)
}

pub(crate) fn check_loaded(
    root_name: &str,
    files: &Files,
    build: &crate::Build,
    options: crate::Options,
    selected: Option<&str>,
) -> Checked<Report> {
    let elf_label = if options.optimize {
        "Optimized"
    } else {
        "Unoptimized"
    };
    let elf_sha256 = sha256(&crate::elf::write(&build.output));
    let annotate = |e: Box<Error>| {
        let mut err = modules::annotate(*e, files);
        err.file.get_or_insert_with(|| root_name.to_string());
        for other in &mut err.more {
            other.file.get_or_insert_with(|| root_name.to_string());
        }
        Box::new(err)
    };
    let (module, outside, assumptions) =
        generate(&build.program, files, selected, elf_label, &elf_sha256).map_err(annotate)?;
    let (solver_version, proved) =
        solver::check(&module.source, &module.goals).map_err(annotate)?;
    Ok(Report {
        smt2: module.source,
        proved,
        solver_version,
        helpers: module.helpers,
        outside,
        assumptions,
        elf_sha256,
        elf_label,
    })
}
