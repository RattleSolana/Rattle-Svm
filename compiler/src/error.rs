//! Compile errors with the line and column they refer to.

use std::fmt;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
    /// Which file, as an index into the files a compile reads; 0 is the
    /// root file.
    pub file: u32,
}

#[derive(Clone, Debug)]
pub struct Error {
    pub pos: Pos,
    pub message: String,
    /// The file's name, when the error is in a module's file rather than
    /// the root file.
    pub file: Option<String>,
}

impl Error {
    pub fn at(pos: Pos, message: impl Into<String>) -> Error {
        Error { pos, message: message.into(), file: None }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(file) = &self.file {
            write!(f, "{file}:")?;
        }
        write!(f, "{}:{}: {}", self.pos.line, self.pos.col, self.message)
    }
}

impl std::error::Error for Error {}
