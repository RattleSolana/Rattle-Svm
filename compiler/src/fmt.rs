//! `rattlec fmt`: Rattle source in one canonical layout.
//!
//! The formatter keeps the program's tokens, comments and line breaks; it
//! sets each line's indentation (four spaces for each bracket still open
//! from an earlier line, and four more for a line that continues an
//! expression), the spaces between tokens on a line, and the blank lines
//! (at most one in a row, none at the start or end). So it never changes
//! what a program means, and formatting its output again changes nothing.

/// A token as written, with what came before it.
#[derive(Clone, Debug)]
struct Tok {
    kind: Kind,
    text: String,
    /// Line breaks before it.
    breaks: usize,
    /// Whether any space or break came before it.
    spaced: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Word,
    Number,
    Str,
    Comment,
    Punct,
    Other,
}

const PUNCTS: [&str; 50] = [
    "<<=", ">>=", "...", "..=", "::", "->", "=>", "==", "!=", "<=", ">=", "&&", "||", "+=", "-=", "*=", "/=", "%=",
    "^=", "&=", "|=", "<<", ">>", "..", "+", "-", "*", "/", "%", "^", "!", "&", "|", "=", "<", ">", "@", ".", ",", ";",
    ":", "#", "(", ")", "[", "]", "{", "}", "?", "'",
];

const KEYWORDS: [&str; 30] = [
    "as", "break", "const", "continue", "crate", "else", "enum", "false", "fn", "for", "if", "impl", "in", "let", "loop",
    "match", "mod", "mut", "pub", "return", "self", "static", "struct", "super", "true", "type", "unsafe", "use",
    "where", "while",
];

/// The source as tokens; `None` for an unterminated string or comment.
fn tokens(src: &str) -> Option<Vec<Tok>> {
    let c: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let (mut i, mut breaks, mut spaced) = (0, 0, false);
    while i < c.len() {
        let ch = c[i];
        if ch == '\n' {
            breaks += 1;
            spaced = true;
            i += 1;
            continue;
        }
        if ch.is_whitespace() {
            spaced = true;
            i += 1;
            continue;
        }
        let start = i;
        let kind = if ch == '/' && c.get(i + 1) == Some(&'/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            Kind::Comment
        } else if ch == '/' && c.get(i + 1) == Some(&'*') {
            let mut depth = 0;
            loop {
                if i + 1 >= c.len() {
                    return None;
                }
                if c[i] == '/' && c[i + 1] == '*' {
                    depth += 1;
                    i += 2;
                } else if c[i] == '*' && c[i + 1] == '/' {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            Kind::Comment
        } else if ch == '"' || (ch == 'b' && c.get(i + 1) == Some(&'"')) {
            i += if ch == 'b' { 2 } else { 1 };
            loop {
                match c.get(i) {
                    None => return None,
                    Some('\\') => i += 2,
                    Some('"') => {
                        i += 1;
                        break;
                    }
                    Some(_) => i += 1,
                }
            }
            Kind::Str
        } else if ch == '\'' && c.get(i + 2) == Some(&'\'') || ch == '\'' && c.get(i + 1) == Some(&'\\') {
            // A character, `'a'` or `'\n'`.
            i += 1;
            while i < c.len() && c[i] != '\'' {
                i += if c[i] == '\\' { 2 } else { 1 };
            }
            i += 1;
            Kind::Str
        } else if ch.is_ascii_digit() {
            while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            Kind::Number
        } else if ch.is_alphabetic() || ch == '_' {
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            Kind::Word
        } else if let Some(p) = PUNCTS.iter().find(|p| p.chars().enumerate().all(|(k, pc)| c.get(i + k) == Some(&pc))) {
            i += p.chars().count();
            Kind::Punct
        } else {
            i += 1;
            Kind::Other
        };
        let text: String = c[start..i.min(c.len())].iter().collect();
        out.push(Tok { kind, text: text.trim_end().to_string(), breaks, spaced });
        breaks = 0;
        spaced = false;
    }
    Some(out)
}

fn is_keyword(t: &Tok) -> bool {
    t.kind == Kind::Word && KEYWORDS.contains(&t.text.as_str())
}

fn opens(t: &Tok) -> bool {
    t.kind == Kind::Punct && matches!(t.text.as_str(), "(" | "[" | "{")
}

fn closes(t: &Tok) -> bool {
    t.kind == Kind::Punct && matches!(t.text.as_str(), ")" | "]" | "}")
}

/// Whether an operator after `p` is a prefix one (`-x`, `!x`, `&x`).
fn prefix_after(p: Option<&Tok>) -> bool {
    match p {
        None => true,
        Some(p) if p.kind == Kind::Punct => !matches!(p.text.as_str(), ")" | "]" | "}" | "?"),
        Some(p) => is_keyword(p) && !matches!(p.text.as_str(), "self" | "true" | "false"),
    }
}

/// The text of Rattle source `src`, formatted; `None` if it isn't made of
/// whole tokens (an unterminated string or comment).
pub fn format(src: &str) -> Option<String> {
    let toks = tokens(src)?;
    let mut out = String::new();
    // Brackets still open: each with the line it opened on.
    let mut open: Vec<(String, usize)> = Vec::new();
    let mut line = 0usize;
    // The last token of the last line with code on it, and whether that
    // line was an attribute.
    let mut last_code: Option<Tok> = None;
    let mut attribute_line = false;
    // For each open `{`: whether it is a use tree's (`sol::{a, b}`), with
    // no spaces inside.
    let mut braces: Vec<bool> = Vec::new();
    // Inside `Name<..>`: how many.
    let mut generic = 0usize;
    // Whether the token before closed generics: `f::<u64>(`, no gap.
    let mut closed_generic = false;
    let mut prev: Option<Tok> = None;
    let mut prev_prefix = false;
    for (k, t) in toks.iter().enumerate() {
        let new_line = k == 0 || t.breaks > 0;
        if new_line {
            if k > 0 {
                out.push('\n');
                if t.breaks > 1 {
                    out.push('\n');
                }
                line += 1;
            }
            // Leading closers close before the line's indentation.
            let mut stack: Vec<usize> = open.iter().map(|o| o.1).collect();
            let mut j = k;
            while j < toks.len() && closes(&toks[j]) && (j == k || toks[j].breaks == 0) {
                stack.pop();
                j += 1;
            }
            stack.dedup();
            let mut level = stack.len();
            // A line that continues the expression of the line before.
            {
                let continues = match &last_code {
                    Some(l) if !attribute_line => {
                        !(l.kind == Kind::Comment
                            || l.kind == Kind::Punct && matches!(l.text.as_str(), ";" | "{" | "}" | "," | "(" | "[")
                            || closes(t)
                            || t.text == "#"
                            || t.kind == Kind::Word && t.text == "else")
                    }
                    _ => false,
                };
                // A function's contract clauses, after its signature.
                let clause = t.kind == Kind::Word && matches!(t.text.as_str(), "requires" | "ensures" | "decreases" | "invariant");
                if (continues || clause) && !(t.kind == Kind::Comment && last_code.as_ref().is_some_and(|l| l.text == ";")) {
                    level += 1;
                }
            }
            out.push_str(&"    ".repeat(level));
            if t.kind != Kind::Comment {
                attribute_line = t.text == "#";
            }
            prev = None;
        } else {
            let p = prev.as_ref().unwrap();
            let tight = (t.text == "{" && p.text == "::")
                || (p.text == "{" && braces.last() == Some(&true) && p.kind == Kind::Punct)
                || (t.text == "}" && t.kind == Kind::Punct && braces.last() == Some(&true));
            let call = closed_generic && t.kind == Kind::Punct && t.text == "(";
            let gap = !tight && !call && gap(p, t, prev_prefix, generic > 0, is_generic_open(&toks, k), toks.get(k + 1));
            if gap {
                out.push(' ');
            }
        }
        out.push_str(&t.text);
        // Bookkeeping for the next token.
        let p = prev.as_ref();
        let this_prefix = t.kind == Kind::Punct && matches!(t.text.as_str(), "-" | "!" | "&" | "*") && prefix_after(p);
        closed_generic = false;
        if t.kind == Kind::Punct && t.text == "<" && is_generic_open(&toks, k) {
            generic += 1;
        } else if t.kind == Kind::Punct && t.text == ">" && generic > 0 {
            generic -= 1;
            closed_generic = true;
        }
        if t.kind == Kind::Punct && t.text == "{" {
            braces.push(p.is_some_and(|p| p.text == "::"));
        } else if t.kind == Kind::Punct && t.text == "}" {
            braces.pop();
        }
        if opens(t) {
            open.push((t.text.clone(), line));
        } else if closes(t) {
            open.pop();
        }
        // A comment on its own line leaves the line before as it was.
        if t.kind != Kind::Comment || !new_line {
            last_code = Some(t.clone());
        }
        prev = Some(t.clone());
        prev_prefix = this_prefix;
    }
    // No trailing spaces, at most one blank line in a row, one final break.
    let mut text: Vec<&str> = out.lines().map(|l| l.trim_end()).collect();
    while text.first() == Some(&"") {
        text.remove(0);
    }
    while text.last() == Some(&"") {
        text.pop();
    }
    let mut result = String::new();
    for (i, l) in text.iter().enumerate() {
        if l.is_empty() && i > 0 && text[i - 1].is_empty() {
            continue;
        }
        result.push_str(l);
        result.push('\n');
    }
    Some(result)
}

/// Whether token `k`, a `<`, opens generics: `Name<` of a type, as in
/// `Account<Vault>` (a capitalized name right before it, with nothing
/// between), a generic function's `fn name<`, or a call's `f::<`.
fn is_generic_open(toks: &[Tok], k: usize) -> bool {
    let t = &toks[k];
    if !(t.kind == Kind::Punct && t.text == "<") || k == 0 {
        return false;
    }
    let p = &toks[k - 1];
    let type_name = p.kind == Kind::Word && p.text.starts_with(|c: char| c.is_ascii_uppercase()) && !t.spaced;
    let turbofish = p.kind == Kind::Punct && p.text == "::";
    let fn_name = k >= 2 && p.kind == Kind::Word && toks[k - 2].kind == Kind::Word && toks[k - 2].text == "fn";
    type_name || turbofish || fn_name
}

/// Whether a space goes between `p` and `t` on one line.
fn gap(p: &Tok, t: &Tok, p_prefix: bool, in_generic: bool, t_opens: bool, next: Option<&Tok>) -> bool {
    let punct = |x: &Tok, s: &[&str]| x.kind == Kind::Punct && s.contains(&x.text.as_str());
    if t.kind == Kind::Comment || p.kind == Kind::Comment {
        return true;
    }
    // Symbols the language doesn't use: as written.
    if p.kind == Kind::Other || t.kind == Kind::Other || punct(p, &["'", "@"]) || punct(t, &["'", "@"]) {
        return t.spaced;
    }
    if punct(p, &["#"]) {
        return false;
    }
    if punct(t, &[",", ";", ")", "]", "?", ".", "::"]) {
        return false;
    }
    if punct(p, &["(", "[", ".", "::"]) {
        return false;
    }
    if punct(t, &["}"]) {
        return !punct(p, &["{"]);
    }
    if punct(p, &["{"]) {
        return true;
    }
    if punct(t, &[":"]) {
        return false;
    }
    if punct(t, &["..", "..=", "..."]) {
        return !(matches!(p.kind, Kind::Word | Kind::Number) && !is_keyword(p) || punct(p, &[")", "]"])) && t.spaced;
    }
    if punct(p, &["..", "..=", "..."]) {
        return false;
    }
    // A prefix operator, then its operand.
    if p_prefix {
        return false;
    }
    // Generics: `Account<Vault>`.
    if punct(t, &["<"]) && t_opens {
        return false;
    }
    if in_generic && (punct(t, &[">"]) || punct(p, &["<"])) {
        return false;
    }
    // A macro: `emit!(..)`.
    if punct(t, &["!"]) && p.kind == Kind::Word && !is_keyword(p) && next.is_some_and(|n| punct(n, &["("])) {
        return false;
    }
    if punct(p, &["!"]) && punct(t, &["("]) {
        return false;
    }
    if punct(t, &["(", "["]) {
        return !(p.kind == Kind::Word && !is_keyword(p) || punct(p, &[")", "]"]));
    }
    true
}

/// The tokens of `a` and `b` are the same, as the compiler reads them.
pub fn same_tokens(a: &str, b: &str) -> bool {
    match (crate::lexer::lex(a), crate::lexer::lex(b)) {
        (Ok(x), Ok(y)) => x.len() == y.len() && x.iter().zip(&y).all(|(s, t)| s.tok == t.tok && s.doc == t.doc),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::format;

    #[test]
    fn spacing_and_indentation() {
        let src = "fn  f(a:u64,b : u64)->u64{\nlet x=a+ -b*(a-1);\n   if !x==0&&a<b{return a}\n\n\n\nx\n}\n";
        let want = "fn f(a: u64, b: u64) -> u64 {\n    let x = a + -b * (a - 1);\n    if !x == 0 && a < b { return a }\n\n    x\n}\n";
        assert_eq!(format(src).unwrap(), want);
        assert_eq!(format(want).unwrap(), want);
    }

    #[test]
    fn attributes_generics_ranges_comments() {
        let generic = "fn  id < T ,const N:usize > (a:T)->T{a}\nfn g()->u64{ id::< u64 ,4 > (1) }\n";
        let want = "fn id<T, const N: usize>(a: T) -> T { a }\nfn g() -> u64 { id::<u64, 4>(1) }\n";
        assert_eq!(format(generic).unwrap(), want);
        assert_eq!(format(want).unwrap(), want);
        let src = "# [accounts]\nstruct S {\n  #[signer] user : Account , // who\n  v: Account<V >,\n}\nfn g() {\n  for i in 0 .. 3 { emit ! (E { n: i }); }\n  let s = b\"a  b\";\n  /* a\n     block */\n}\nuse sol::{ log, f };\n";
        let want = "#[accounts]\nstruct S {\n    #[signer] user: Account, // who\n    v: Account<V>,\n}\nfn g() {\n    for i in 0..3 { emit!(E { n: i }); }\n    let s = b\"a  b\";\n    /* a\n     block */\n}\nuse sol::{log, f};\n";
        let got = format(src).unwrap();
        assert_eq!(got, want);
        assert_eq!(format(&got).unwrap(), got);
    }

    #[test]
    fn continuation_lines() {
        let src = "fn f() -> u64 {\nlet x = 1\n+ 2;\nlet y = g(\n1,\n2,\n);\nx\n}\n";
        let want = "fn f() -> u64 {\n    let x = 1\n        + 2;\n    let y = g(\n        1,\n        2,\n    );\n    x\n}\n";
        assert_eq!(format(src).unwrap(), want);
    }

    #[test]
    fn contract_clauses() {
        let src = "fn f(c: u64) -> u64\nrequires { c > 0 }\nensures { result ≡ c }\n{\nc\n}\n";
        let want = "fn f(c: u64) -> u64\n    requires { c > 0 }\n    ensures { result ≡ c }\n{\n    c\n}\n";
        assert_eq!(format(src).unwrap(), want);
    }
}
