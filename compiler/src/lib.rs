//! rattlec: a compiler from Rattle to Solana sBPF v3 programs.
//!
//! `compile` runs the whole pipeline: lex, parse, generate code, write ELF.

pub mod asm;
pub mod ast;
pub mod codegen;
pub mod accounts;
pub mod annotate;
pub mod anchor_idl;
pub mod sha256;
pub mod elf;
pub mod fmt;
pub mod interp;
pub mod error;
pub mod json;
pub mod lexer;
#[cfg(not(target_arch = "wasm32"))]
pub mod lsp;
pub mod modules;
pub mod mono;
pub mod optimize;
pub mod parser;
pub mod profile;
#[cfg(not(target_arch = "wasm32"))]
pub mod prove;
pub mod sbpf;
#[cfg(target_arch = "wasm32")]
pub mod wasm;

pub use error::Error;

/// Compiles Rattle source to the bytes of a Solana program (`.so`).
///
/// The compiler recurses over the syntax tree, which may nest 256 levels
/// deep: call it on a thread with a few MiB of stack in release builds, and
/// more in debug builds (the command-line tool uses 64 MiB).
pub fn compile(src: &str) -> Result<Vec<u8>, Error> {
    let out = compile_to_output(src)?;
    Ok(elf::write(&out))
}

/// Compiles the program in the file at `path`, reading the files it loads
/// with `mod` from disk, to the bytes of a Solana program.
#[cfg(not(target_arch = "wasm32"))]
pub fn compile_file(path: &str) -> Result<Vec<u8>, Error> {
    let src = std::fs::read_to_string(path)
        .map_err(|e| Error { file: Some(path.to_string()), ..Error::at(error::Pos::default(), format!("can't read it: {e}")) })?;
    let mut read = |name: &str| std::fs::read_to_string(name).ok();
    let out = compile_files(path, &src, &mut read, Options::default())?;
    Ok(elf::write(&out))
}

/// Compiles Rattle source to instructions and read-only data.
pub fn compile_to_output(src: &str) -> Result<codegen::Output, Error> {
    compile_with(src, Options::default())
}

/// How to compile.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Run the optimizer (on by default).
    pub optimize: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options { optimize: true }
    }
}

/// Compiles Rattle source to instructions and read-only data, with options.
/// The source is the whole program: a `mod name;` in it finds no file.
pub fn compile_with(src: &str, options: Options) -> Result<codegen::Output, Error> {
    compile_files("main.rt", src, &mut |_| None, options)
}

/// Compiles the program whose root file `root_name` holds `root`; `read`
/// gives the source of any other file it loads with `mod`, by its name
/// relative to the same directory as `root_name` (`lib/cpi.rt`), or `None`.
/// For warnings and strict builds use [`build_files`].
pub fn compile_files(
    root_name: &str,
    root: &str,
    read: &mut dyn FnMut(&str) -> Option<String>,
    options: Options,
) -> Result<codegen::Output, Error> {
    build_files(root_name, root, read, options, WarningPolicy::Warn).map(|build| build.output)
}

/// How a build handles diagnostics such as unchecked proof annotations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WarningPolicy {
    /// Accept the program and return the diagnostics to the caller.
    #[default]
    Warn,
    /// Reject the program if it has any warnings.
    Deny,
    /// Require a nonempty, complete source proof and reject all other warnings.
    #[cfg(not(target_arch = "wasm32"))]
    RequireProofs,
}

/// A program and the warnings from the same source snapshot.
#[must_use]
pub struct Build {
    pub output: codegen::Output,
    pub warnings: Vec<Error>,
    /// Present only after a successful build with required proofs.
    #[cfg(not(target_arch = "wasm32"))]
    pub proof: Option<prove::Report>,
    program: ast::Program,
}

impl Build {
    /// The interface of this exact build, even if a module on disk changes.
    pub fn idl(&self, name: &str) -> String {
        accounts::idl(&self.program, name)
    }
}

/// Compile once and return source diagnostics alongside the generated code.
/// Use this entry point for user-facing builds. The byte-only helpers discard
/// warnings. Only the native `RequireProofs` policy invokes the solver.
/// Contracts never add runtime checks.
pub fn build_files(
    root_name: &str,
    root: &str,
    read: &mut dyn FnMut(&str) -> Option<String>,
    options: Options,
    policy: WarningPolicy,
) -> Result<Build, Error> {
    let (program, mut files) = modules::load(root_name, root, read);
    let build = build_loaded(program?, &mut files, options, policy)?;
    #[cfg(not(target_arch = "wasm32"))]
    if policy == WarningPolicy::RequireProofs {
        // All warnings must correspond to checked annotations. The proof
        // uses this exact program, including the already loaded modules.
        let report = prove::check_loaded(root_name, &files, &build, options, None).map_err(|e| *e)?;
        return Ok(Build { proof: Some(report), warnings: Vec::new(), ..build });
    }
    Ok(build)
}

fn build_loaded(
    program: ast::Program,
    files: &mut modules::Files,
    options: Options,
    policy: WarningPolicy,
) -> Result<Build, Error> {
    let mut warnings = std::mem::take(&mut files.warnings);
    let name_file = |e: Error| modules::annotate(e, files);
    if policy == WarningPolicy::Deny {
        warnings.truncate(error::MAX_ERRORS);
        for w in &mut warnings {
            w.message = format!("strict build rejected a warning: {}", w.message);
        }
        if let Some(err) = Error::several(std::mem::take(&mut warnings)) {
            return Err(name_file(err));
        }
    }
    let mut out = codegen::compile(&program).map_err(name_file)?;
    if options.optimize {
        // With small functions inlined, when that compiles too.
        if let Ok(inlined) = codegen::compile_inlined(&program) {
            out = inlined;
        }
        optimize::optimize(&mut out);
    }
    Ok(Build {
        output: out,
        warnings: warnings.into_iter().map(name_file).collect(),
        #[cfg(not(target_arch = "wasm32"))]
        proof: None,
        program,
    })
}

/// What compiles in the program but is likely a mistake, each with its
/// place (and file) for `Error::render`; empty when it doesn't compile.
pub fn warnings_files(root_name: &str, root: &str, read: &mut dyn FnMut(&str) -> Option<String>) -> Vec<Error> {
    let (program, files) = modules::load(root_name, root, read);
    if program.is_err() {
        return Vec::new();
    }
    files.warnings.iter().map(|w| modules::annotate(w.clone(), &files)).collect()
}

/// A profile of a run of the program whose root file `root_name` holds
/// `root`, from its register trace (see `profile`), as text: the `top`
/// costliest lines, the functions, and an annotated listing. `reported` is
/// the units the VM reported for the run, if known. Source warnings follow
/// the report and do not change the compute unit totals.
#[cfg(not(target_arch = "wasm32"))]
pub fn profile_files(
    root_name: &str,
    root: &str,
    read: &mut dyn FnMut(&str) -> Option<String>,
    options: Options,
    trace: &[profile::Step],
    reported: Option<u64>,
    top: usize,
    asm: bool,
) -> Result<(String, u64), String> {
    let (program, mut files) = modules::load(root_name, root, read);
    let build = program.and_then(|p| build_loaded(p, &mut files, options, WarningPolicy::Warn))
        .map_err(|e| e.render())?;
    let out = build.output;
    let p = profile::profile(&out, trace, reported)?;
    let mut text = profile::report(&out, &p, &files.names, &files.sources, top);
    if asm {
        text.push_str("\nInstructions\n\n");
        text.push_str(&profile::report_asm(&out, &p));
    }
    for mut warning in build.warnings {
        warning.file.get_or_insert_with(|| root_name.to_string());
        text.push_str(&format!("\nwarning: {}\n", warning.render()));
    }
    Ok((text, p.total))
}

/// `log`, a program's log, with what its panics, error codes and faults
/// mean in terms of the program whose root file `root_name` holds `root`.
pub fn annotate_files(root_name: &str, root: &str, read: &mut dyn FnMut(&str) -> Option<String>, log: &str) -> Result<String, Error> {
    let (program, files) = modules::load(root_name, root, read);
    let program = program.map_err(|e| modules::annotate(e, &files))?;
    Ok(annotate::annotate(log, &program, &files.sources))
}

/// The program's interface as JSON (docs/IDL.md), named `name`, for the
/// program whose root file `root_name` holds `root`.
pub fn idl_files(root_name: &str, root: &str, read: &mut dyn FnMut(&str) -> Option<String>, name: &str) -> Result<String, Error> {
    let (program, files) = modules::load(root_name, root, read);
    let program = program.map_err(|e| modules::annotate(e, &files))?;
    Ok(accounts::idl(&program, name))
}

/// The program's interface in Anchor's IDL format (spec 0.1.0), for
/// Codama and Anchor's client generators: see `anchor_idl`. `address` is
/// the program's address, base58.
pub fn anchor_idl_files(root_name: &str, root: &str, read: &mut dyn FnMut(&str) -> Option<String>, name: &str, address: &str) -> Result<String, Error> {
    let own = idl_files(root_name, root, read, name)?;
    anchor_idl::from_idl(&own, address, "0.1.0").map_err(|e| Error::at(error::Pos::default(), e))
}

/// Parses a single-file program and resolves its inline modules, as the
/// code generator and the interpreter take it.
pub fn parse_program(src: &str) -> Result<ast::Program, Error> {
    modules::load("main.rt", src, &mut |_| None).0
}
