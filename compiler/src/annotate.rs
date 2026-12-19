//! `rattle-svm annotate`: a program's log, explained in terms of its source.
//!
//! Each line of the log is kept; after a line this can say more about, it
//! adds lines that start with `   = `:
//!
//! - `panicked at 12:5: ..` (or `lib/x.rt:12:5`): the source line, a caret
//!   under the place, and the function it is in;
//! - `custom program error: 0x7d3`: the error's name, from the program's
//!   `#[error]` enums or the account checks' codes (docs/IDL.md);
//! - `Access violation .. at address 0x..`: which memory region the address
//!   is in, and what usually causes that;
//! - running out of compute, or calls nested too deep: what that means.

use crate::ast::{Item, Program};

/// The memory regions of an sBPF program, by the top bits of an address.
fn region(addr: u64) -> &'static str {
    match addr >> 32 {
        0 => "below the program: address 0 and near it, a missing reference",
        1 => "the program's own code and constants, which are read-only",
        2 => "the stack: a call frame's locals",
        3 if addr < 0x3_0000_8000 => "the heap",
        3 => "past the end of the 32 KiB heap",
        4 => "the input: the accounts and instruction data; past an account's data and its 10 KiB of room, or past the end",
        _ => "no region: an address the program computed wrongly",
    }
}

/// The function a source line is in: the last one starting at or before it.
fn function_at(program: &Program, file: u32, line: u32) -> Option<String> {
    program
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Fn(f) if f.pos.file == file && f.pos.line <= line => Some((f.pos.line, f.name.clone())),
            _ => None,
        })
        .max_by_key(|f| f.0)
        .map(|f| f.1)
}

/// A number in decimal or `0x` hex.
fn number(s: &str) -> Option<u64> {
    let s = s.trim().trim_end_matches(|c: char| !c.is_ascii_hexdigit() && c != 'x');
    match s.strip_prefix("0x") {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
}

/// `log` with explanations added, for `program`, whose files' sources are
/// given by `Pos::file`.
pub fn annotate(log: &str, program: &Program, sources: &[String]) -> String {
    let names = &program.files;
    let mut errors: Vec<(u64, String)> = program.interface.errors.iter().map(|(n, c)| (*c, n.clone())).collect();
    errors.extend(crate::accounts::ERRORS.iter().map(|(c, n, _)| (*c, n.to_string())));
    let mut out = String::new();
    for line in log.lines() {
        out.push_str(line);
        out.push('\n');
        let mut note = |text: String| {
            out.push_str("   = ");
            out.push_str(&text);
            out.push('\n');
        };
        if let Some(rest) = line.split("panicked at ").nth(1) {
            // `[name:]line:col: what`
            let parts: Vec<&str> = rest.splitn(4, ':').collect();
            let root = parts.first().is_some_and(|p| p.trim().parse::<u32>().is_ok());
            let (file, l, c) = match parts.as_slice() {
                [l, c, ..] if root => (Some(0), l.trim().parse().ok(), c.trim().parse().ok()),
                [name, l, c, _] => (names.iter().position(|n| n == name.trim()), l.trim().parse().ok(), c.trim().parse().ok()),
                _ => (None, None, None),
            };
            if let (Some(file), Some(l), Some(c)) = (file, l, c) {
                let l: u32 = l;
                let c: u32 = c;
                let name = &names[file];
                let text = sources.get(file).and_then(|s| s.lines().nth(l.saturating_sub(1) as usize));
                if let Some(text) = text {
                    let in_fn = function_at(program, file as u32, l).map(|f| format!(", in `{f}`")).unwrap_or_default();
                    note(format!("at {name}:{l}:{c}{in_fn}"));
                    note(format!("| {}", text.trim_end()));
                    let indent: String = text.chars().take(c.saturating_sub(1) as usize).map(|ch| if ch == '\t' { '\t' } else { ' ' }).collect();
                    note(format!("| {indent}^"));
                }
            }
        } else if let Some(code) = line.split("custom program error: ").nth(1).and_then(number) {
            match errors.iter().find(|e| e.0 == code) {
                Some((_, name)) => note(format!("error {code}: {name}")),
                None if code < 100 => note(format!("error {code}: a code the program returned")),
                None => note(format!("error {code}: not one of the program's declared errors")),
            }
        } else if line.contains("Access violation") {
            if let Some(addr) = line.split("address ").nth(1).and_then(|s| s.split_whitespace().next()).and_then(number) {
                note(format!("{addr:#x} is in {}", region(addr)));
            }
            note("a load or store reached memory the program may not; a checked panic would have named its line, so look at `load_*`, `store_*`, `S::at` and `memcpy` addresses".to_string());
        } else if line.contains("exceeded max BPF to BPF call depth") {
            note("calls nested more than 64 deep: recursion that goes on too long".to_string());
        } else if line.contains("exceeded CUs meter") || line.contains("Computational budget exceeded") {
            note("the program ran out of compute units: a loop that runs too long, or ask for more with a compute-budget instruction".to_string());
        } else if line.contains("stack frame") || line.contains("Stack overflow") {
            note("a call frame is limited to 4 KiB of locals".to_string());
        }
    }
    out
}
