//! rattle-svm: a compiler from Rattle to Solana sBPF v3 programs.
//!
//! `compile` runs the whole pipeline: lex, parse, generate code, write ELF.

pub mod asm;
pub mod ast;
pub mod codegen;
pub mod elf;
pub mod interp;
pub mod error;
pub mod lexer;
pub mod optimize;
pub mod parser;
pub mod sbpf;
#[cfg(target_arch = "wasm32")]
pub mod wasm;

pub use error::Error;

/// Compiles Rattle source to the bytes of a Solana program (`.so`).
pub fn compile(src: &str) -> Result<Vec<u8>, Error> {
    let out = compile_to_output(src)?;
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
pub fn compile_with(src: &str, options: Options) -> Result<codegen::Output, Error> {
    let tokens = lexer::lex(src)?;
    let program = parser::parse(tokens)?;
    let mut out = codegen::compile(&program)?;
    if options.optimize {
        optimize::optimize(&mut out);
    }
    Ok(out)
}
