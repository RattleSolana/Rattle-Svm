//! Compile errors with the line and column they refer to, and how to show
//! them: the source line with a caret under the column, and a suggestion
//! when there is one.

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
    /// A suggestion: "did you mean `amount`?".
    pub help: Option<String>,
    /// The text of the line the error is on, once the compile fills it in.
    pub line_text: Option<String>,
    /// Further errors found in the same run, in order, where going on past
    /// the first was safe; `render` shows them all.
    pub more: Vec<Error>,
}

/// The most errors one run reports.
pub const MAX_ERRORS: usize = 10;

impl Error {
    pub fn at(pos: Pos, message: impl Into<String>) -> Error {
        Error { pos, message: message.into(), file: None, help: None, line_text: None, more: Vec::new() }
    }

    /// The same error, with a suggestion.
    pub fn help(mut self, help: impl Into<String>) -> Error {
        self.help = Some(help.into());
        self
    }

    /// The same error, with a suggestion if there is one.
    pub fn maybe_help(self, help: Option<String>) -> Error {
        match help {
            Some(h) => self.help(h),
            None => self,
        }
    }

    /// The error as the command line and the playground show it:
    ///
    /// ```text
    /// 12:13: unknown name `ammount`
    ///    |
    /// 12 |     let a = ammount + 1;
    ///    |             ^^^^^^^ did you mean `amount`?
    /// ```
    /// The first of several errors, with the rest after it; `None` if there
    /// are none.
    pub fn several(mut errors: Vec<Error>) -> Option<Error> {
        if errors.is_empty() {
            return None;
        }
        let mut first = errors.remove(0);
        first.more = errors;
        Some(first)
    }

    /// The error, and any after it, each as `render_one` shows it, with a
    /// count at the end when there are several.
    pub fn render(&self) -> String {
        let mut out = self.render_one();
        for e in &self.more {
            out.push_str("\n\n");
            out.push_str(&e.render_one());
        }
        if !self.more.is_empty() {
            out.push_str(&format!("\n\n{} errors", self.more.len() + 1));
        }
        out
    }

    /// This error alone: its place and message, the line with a caret under
    /// the place, and the suggestion.
    pub fn render_one(&self) -> String {
        let mut out = self.to_string();
        let Some(text) = &self.line_text else {
            if let Some(h) = &self.help {
                out.push_str(&format!("\n  = help: {h}"));
            }
            return out;
        };
        let number = self.pos.line.to_string();
        let gutter = " ".repeat(number.len());
        // Tabs as four spaces, in the line and under it, so the caret lines up.
        let chars: Vec<char> = text.chars().collect();
        let col = (self.pos.col.max(1) as usize - 1).min(chars.len());
        let shown: String = chars.iter().map(|c| if *c == '\t' { "    ".to_string() } else { c.to_string() }).collect();
        let indent: usize = chars[..col].iter().map(|c| if *c == '\t' { 4 } else { 1 }).sum();
        let width = token_width(&chars[col..]);
        out.push_str(&format!("\n{gutter} |\n{number} | {}\n{gutter} | {}{}", shown.trim_end(), " ".repeat(indent), "^".repeat(width)));
        if let Some(h) = &self.help {
            out.push(' ');
            out.push_str(h);
        }
        out
    }
}

/// How many characters the token at the start of `rest` spans: a name or a
/// number, a string, or one character.
fn token_width(rest: &[char]) -> usize {
    match rest.first() {
        None => 1,
        Some(c) if c.is_alphanumeric() || *c == '_' => rest.iter().take_while(|c| c.is_alphanumeric() || **c == '_').count(),
        Some('"') => rest.iter().skip(1).position(|c| *c == '"').map_or(1, |n| n + 2),
        Some(_) => 1,
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(file) = &self.file {
            write!(f, "{file}:")?;
        }
        if self.pos.line == 0 {
            // Not at a place in the source, such as a missing entry point.
            return write!(f, "{}{}", if self.file.is_some() { " " } else { "" }, self.message);
        }
        write!(f, "{}:{}: {}", self.pos.line, self.pos.col, self.message)
    }
}

impl std::error::Error for Error {}

/// The candidate closest to `name` by edit distance, if one is close enough
/// to be a likely typo: at most a third of the name's length away (at
/// least 1), or differing only in case.
pub fn closest<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let limit = (name.chars().count() / 3).max(1);
    let mut best: Option<(usize, &str)> = None;
    for c in candidates {
        if c == name {
            continue;
        }
        let d = if c.eq_ignore_ascii_case(name) { 0 } else { distance(name, c) };
        if d <= limit && best.is_none_or(|(bd, bc)| d < bd || (d == bd && c < bc)) {
            best = Some((d, c));
        }
    }
    best.map(|b| b.1)
}

/// "did you mean `x`?", for the closest candidate.
pub fn did_you_mean<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<String> {
    closest(name, candidates).map(|c| format!("did you mean `{c}`?"))
}

/// Levenshtein distance, counting a swap of two neighbours as one edit.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=b.len() {
        d[0][j] = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestions() {
        assert_eq!(closest("ammount", ["amount", "account", "x"]), Some("amount"));
        assert_eq!(closest("lgo", ["log", "load_u8"]), Some("log"));
        assert_eq!(closest("HEAp", ["HEAP"]), Some("HEAP"));
        assert_eq!(closest("x", ["y", "z"]), Some("y"));
        assert_eq!(closest("total", ["count", "reserve"]), None);
    }

    #[test]
    fn renders_the_line_with_a_caret() {
        let mut e = Error::at(Pos { line: 12, col: 13, file: 0 }, "unknown name `ammount`").help("did you mean `amount`?");
        e.line_text = Some("    let a = ammount + 1;".into());
        assert_eq!(
            e.render(),
            "12:13: unknown name `ammount`\n   |\n12 |     let a = ammount + 1;\n   |             ^^^^^^^ did you mean `amount`?"
        );
        let mut e = Error::at(Pos { line: 2, col: 2, file: 0 }, "x");
        e.line_text = Some("\tlog(\"hi\")".into());
        assert_eq!(e.render(), "2:2: x\n  |\n2 |     log(\"hi\")\n  |     ^^^");
    }
}
