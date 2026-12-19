//! Turns Rattle source into tokens.
//!
//! Contracts, ghost code and proofs are written in AnTT, which uses symbols
//! such as `≡`, `→` and `ℕ`. The lexer keeps any character it doesn't know as
//! an `Other` token, so the parser can skip such text by matching braces.

use crate::error::{Error, Pos};

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),
    /// An integer literal and its suffix, if any (`7u8` has suffix `u8`).
    Int(u128, Option<String>),
    Str(Vec<u8>),
    /// Punctuation and operators, longest match first.
    Punct(&'static str),
    /// Any character the language itself doesn't use, such as AnTT's symbols.
    Other(char),
    Eof,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub pos: Pos,
    /// The `///` doc comment just before it, its lines joined by spaces.
    pub doc: Option<String>,
}

const PUNCTS: [&str; 47] = [
    "<<=", ">>=", "...", "..=", "::", "->", "=>", "==", "!=", "<=", ">=", "&&", "||", "+=", "-=",
    "*=", "/=", "%=", "^=", "&=", "|=", "<<", ">>", "..", "+", "-", "*", "/", "%", "^", "!", "&",
    "|", "=", "<", ">", "@", ".", ",", ";", ":", "#", "(", ")", "[", "]", "{",
];

pub fn lex(src: &str) -> Result<Vec<Token>, Error> {
    lex_file(src, 0)
}

/// Splits the source of file number `file` into tokens.
pub fn lex_file(src: &str, file: u32) -> Result<Vec<Token>, Error> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let (mut i, mut line, mut col) = (0usize, 1u32, 1u32);
    let mut doc: Option<String> = None;

    // Advances over `n` characters, keeping line and column.
    let advance = |i: &mut usize, line: &mut u32, col: &mut u32, n: usize| {
        for _ in 0..n {
            if chars[*i] == '\n' {
                *line += 1;
                *col = 1;
            } else {
                *col += 1;
            }
            *i += 1;
        }
    };

    while i < chars.len() {
        let c = chars[i];
        let pos = Pos { line, col, file };
        if c.is_whitespace() {
            advance(&mut i, &mut line, &mut col, 1);
            continue;
        }
        // Comments: `//` to the end of the line, `/* */` nested.
        if c == '/' && chars.get(i + 1) == Some(&'/') {
            let start = i;
            while i < chars.len() && chars[i] != '\n' {
                advance(&mut i, &mut line, &mut col, 1);
            }
            // `/// text` documents what follows (`////` is a plain comment).
            let text: String = chars[start..i].iter().collect();
            if let Some(rest) = text.strip_prefix("///").filter(|r| !r.starts_with('/')) {
                let rest = rest.trim();
                doc = Some(match doc.take() {
                    Some(d) if !rest.is_empty() => format!("{d} {rest}"),
                    Some(d) => d,
                    None => rest.to_string(),
                });
            }
            continue;
        }
        if c == '/' && chars.get(i + 1) == Some(&'*') {
            let mut depth = 0;
            loop {
                if i >= chars.len() {
                    return Err(Error::at(pos, "unterminated block comment"));
                }
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    advance(&mut i, &mut line, &mut col, 2);
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    advance(&mut i, &mut line, &mut col, 2);
                    if depth == 0 {
                        break;
                    }
                } else {
                    advance(&mut i, &mut line, &mut col, 1);
                }
            }
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                advance(&mut i, &mut line, &mut col, 1);
            }
            // `b"..."` is a byte string.
            let word: String = chars[start..i].iter().collect();
            if word == "b" && chars.get(i) == Some(&'"') {
                let bytes = lex_string(&chars, &mut i, &mut line, &mut col, pos)?;
                out.push(Token { tok: Tok::Str(bytes), pos, doc: doc.take() });
                continue;
            }
            out.push(Token { tok: Tok::Ident(word), pos, doc: doc.take() });
            continue;
        }
        if c.is_ascii_digit() {
            let (value, suffix) = lex_number(&chars, &mut i, &mut line, &mut col, pos)?;
            out.push(Token { tok: Tok::Int(value, suffix), pos, doc: doc.take() });
            continue;
        }
        if c == '"' {
            let bytes = lex_string(&chars, &mut i, &mut line, &mut col, pos)?;
            out.push(Token { tok: Tok::Str(bytes), pos, doc: doc.take() });
            continue;
        }
        if c == '\'' {
            // A byte or char literal such as 'a' or '\n', as its code.
            let rest: String = chars[i..chars.len().min(i + 4)].iter().collect();
            let (value, len) = if rest.starts_with("'\\n'") {
                (b'\n' as u128, 4)
            } else if rest.starts_with("'\\0'") {
                (0, 4)
            } else if rest.starts_with("'\\\\'") {
                (b'\\' as u128, 4)
            } else if rest.starts_with("'\\''") {
                (b'\'' as u128, 4)
            } else if rest.chars().nth(2) == Some('\'') {
                (chars[i + 1] as u128, 3)
            } else {
                // Not a literal: a prime, as in AnTT's `x'`. Contracts are
                // skipped, and code that uses it fails in the parser.
                advance(&mut i, &mut line, &mut col, 1);
                out.push(Token { tok: Tok::Other('\''), pos, doc: doc.take() });
                continue;
            };
            advance(&mut i, &mut line, &mut col, len);
            out.push(Token { tok: Tok::Int(value, None), pos, doc: doc.take() });
            continue;
        }
        let rest: String = chars[i..chars.len().min(i + 3)].iter().collect();
        if c == '}' {
            advance(&mut i, &mut line, &mut col, 1);
            out.push(Token { tok: Tok::Punct("}"), pos, doc: doc.take() });
            continue;
        }
        if let Some(p) = PUNCTS.iter().find(|p| rest.starts_with(**p)) {
            advance(&mut i, &mut line, &mut col, p.chars().count());
            out.push(Token { tok: Tok::Punct(p), pos, doc: doc.take() });
            continue;
        }
        advance(&mut i, &mut line, &mut col, 1);
        out.push(Token { tok: Tok::Other(c), pos, doc: doc.take() });
    }
    out.push(Token { tok: Tok::Eof, pos: Pos { line, col, file }, doc: None });
    Ok(out)
}

fn lex_number(
    chars: &[char],
    i: &mut usize,
    line: &mut u32,
    col: &mut u32,
    pos: Pos,
) -> Result<(u128, Option<String>), Error> {
    let start = *i;
    let radix = if chars[*i] == '0' && matches!(chars.get(*i + 1), Some('x') | Some('b') | Some('o')) {
        let r = match chars[*i + 1] {
            'x' => 16,
            'b' => 2,
            _ => 8,
        };
        *i += 2;
        *col += 2;
        r
    } else {
        10
    };
    let mut digits = String::new();
    while *i < chars.len() && (chars[*i].is_digit(radix) || chars[*i] == '_') {
        if chars[*i] != '_' {
            digits.push(chars[*i]);
        }
        *i += 1;
        *col += 1;
    }
    let mut suffix = String::new();
    while *i < chars.len() && (chars[*i].is_ascii_alphanumeric() || chars[*i] == '_') {
        suffix.push(chars[*i]);
        *i += 1;
        *col += 1;
    }
    let _ = (line, start);
    let value = u128::from_str_radix(&digits, radix)
        .map_err(|_| Error::at(pos, "integer literal is too large or malformed"))?;
    Ok((value, if suffix.is_empty() { None } else { Some(suffix) }))
}

fn lex_string(
    chars: &[char],
    i: &mut usize,
    line: &mut u32,
    col: &mut u32,
    pos: Pos,
) -> Result<Vec<u8>, Error> {
    // Skip the opening quote.
    *i += 1;
    *col += 1;
    let mut out = Vec::new();
    let mut utf8 = [0u8; 4];
    loop {
        let Some(&c) = chars.get(*i) else {
            return Err(Error::at(pos, "unterminated string literal"));
        };
        *i += 1;
        *col += 1;
        match c {
            '"' => break,
            '\\' => {
                let Some(&e) = chars.get(*i) else {
                    return Err(Error::at(pos, "unterminated string literal"));
                };
                *i += 1;
                *col += 1;
                match e {
                    'n' => out.push(b'\n'),
                    't' => out.push(b'\t'),
                    '0' => out.push(0),
                    '\\' => out.push(b'\\'),
                    '"' => out.push(b'"'),
                    '\'' => out.push(b'\''),
                    // `\xNN`: one raw byte, so byte strings can hold any value.
                    'x' => {
                        let hex: String = chars.get(*i..*i + 2).map(|h| h.iter().collect()).unwrap_or_default();
                        let byte = u8::from_str_radix(&hex, 16)
                            .map_err(|_| Error::at(pos, "`\\x` needs two hex digits"))?;
                        out.push(byte);
                        *i += 2;
                        *col += 2;
                    }
                    _ => return Err(Error::at(pos, "unsupported escape in string literal")),
                }
            }
            '\n' => {
                *line += 1;
                *col = 1;
                out.push(b'\n');
            }
            _ => out.extend_from_slice(c.encode_utf8(&mut utf8).as_bytes()),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(src: &str) -> Vec<Tok> {
        lex(src).unwrap().into_iter().map(|t| t.tok).collect()
    }

    #[test]
    fn lexes_code_and_keeps_antt_symbols() {
        assert_eq!(
            toks("x += 0x10u8; // c\n ensures { r ≡ 1 }"),
            vec![
                Tok::Ident("x".into()),
                Tok::Punct("+="),
                Tok::Int(16, Some("u8".into())),
                Tok::Punct(";"),
                Tok::Ident("ensures".into()),
                Tok::Punct("{"),
                Tok::Ident("r".into()),
                Tok::Other('≡'),
                Tok::Int(1, None),
                Tok::Punct("}"),
                Tok::Eof,
            ]
        );
    }

    #[test]
    fn strings_and_nested_comments() {
        assert_eq!(
            toks("/* a /* b */ c */ \"hi\\n\" b\"ok\\xff\\x00\" \"é\""),
            vec![Tok::Str(b"hi\n".to_vec()), Tok::Str(b"ok\xff\x00".to_vec()), Tok::Str("é".as_bytes().to_vec()), Tok::Eof]
        );
    }
}
