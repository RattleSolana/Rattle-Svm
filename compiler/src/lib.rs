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
pub fn compile_files(
    root_name: &str,
    root: &str,
    read: &mut dyn FnMut(&str) -> Option<String>,
    options: Options,
) -> Result<codegen::Output, Error> {
    let (program, files) = modules::load(root_name, root, read);
    let name_file = |e: Error| modules::annotate(e, &files);
    let program = program?;
    let mut out = codegen::compile(&program).map_err(name_file)?;
    if options.optimize {
        // With small functions inlined, when that compiles too.
        if let Ok(inlined) = codegen::compile_inlined(&program) {
            out = inlined;
        }
        optimize::optimize(&mut out);
    }
    Ok(out)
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
/// the units the VM reported for the run, if known.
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
    let mut names = Vec::new();
    let mut sources = Vec::new();
    let mut reader = |name: &str| {
        let s = read(name);
        if let Some(text) = &s {
            names.push(name.to_string());
            sources.push(text.clone());
        }
        s
    };
    let out = compile_files(root_name, root, &mut reader, options).map_err(|e| e.render())?;
    let (_, files) = modules::load(root_name, root, &mut |n| sources.iter().zip(&names).find(|x| x.1 == n).map(|x| x.0.clone()));
    let p = profile::profile(&out, trace, reported)?;
    let mut text = profile::report(&out, &p, &files.names, &files.sources, top);
    if asm {
        text.push_str("\nInstructions\n\n");
        text.push_str(&profile::report_asm(&out, &p));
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
