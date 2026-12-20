//! Attribute syntax is shared by items and accounts. Consume the entire
//! attribute before interpreting it so that extra arguments cannot disappear.

use super::{parse_number, split_args, Error, Parser, Pos, Tok};
use crate::error::did_you_mean;

const PROOF_MARKS: &[&str] = &["total", "never_panics", "partial", "unconfined"];
const ITEMS: &[&str] = &[
    "entrypoint",
    "instruction",
    "accounts",
    "event",
    "error",
    "repr",
    "path",
];
pub(super) const FIELDS: &[&str] = &[
    "signer",
    "writable",
    "mut",
    "owner",
    "address",
    "discriminator",
    "init",
    "seeds",
    "token",
    "mint",
    "close",
    "has_one",
    "constraint",
    "realloc",
];

struct Attribute {
    name: String,
    args: Option<String>,
    pos: Pos,
    inner: bool,
}

impl Attribute {
    fn bare(&self) -> Result<(), Error> {
        if self.args.is_some() {
            return Err(Error::at(
                self.pos,
                format!("`#[{}]` takes no arguments", self.name),
            ));
        }
        Ok(())
    }

    fn duplicate(&self) -> Error {
        Error::at(self.pos, format!("duplicate `#[{}]` attribute", self.name))
    }
}

impl Parser {
    pub(super) fn unchecked(&mut self, pos: Pos, what: &str) {
        self.warnings.push(
            Error::at(pos, format!("`{what}` is unchecked by rattlec build")).help(
                "no proof or runtime check is generated. Use executable code for a runtime check",
            ),
        );
    }

    fn attribute(&mut self) -> Result<Attribute, Error> {
        let pos = self.bump().pos;
        let inner = self.eat_punct("!");
        self.expect_punct("[")?;
        let name = self.ident()?;
        let args = if name == "path" {
            self.expect_punct("=")?;
            let Tok::Str(bytes) = self.bump().tok else {
                return Err(Error::at(
                    pos,
                    "`#[path = \"file.rt\"]` needs a quoted file name",
                ));
            };
            Some(
                String::from_utf8(bytes)
                    .map_err(|_| Error::at(pos, "`#[path]` needs a UTF-8 file name"))?,
            )
        } else if self.is_punct("(") {
            let group = self.skip_group()?;
            Some(group[1..group.len() - 1].trim().to_string())
        } else {
            None
        };
        self.expect_punct("]")?;
        Ok(Attribute {
            name,
            args,
            pos,
            inner,
        })
    }

    /// Check the item the attributes modify, including a possible `pub`.
    pub(super) fn attributes(&mut self) -> Result<Vec<String>, Error> {
        if !self.is_punct("#") {
            return Ok(Vec::new());
        }
        let start = self.i;
        let mut attrs: Vec<Attribute> = Vec::new();
        while self.is_punct("#") {
            let a = self.attribute()?;
            if a.inner && (start != 0 || attrs.iter().any(|other| !other.inner)) {
                return Err(Error::at(
                    a.pos,
                    "`#![..]` belongs at the start of the file",
                ));
            }
            if attrs
                .iter()
                .any(|other| a.name == other.name && a.inner == other.inner)
            {
                return Err(a.duplicate());
            }
            attrs.push(a);
        }
        let offset = usize::from(self.is_ident("pub"));
        let target = match self.peek_at(offset) {
            Tok::Ident(word) => word.clone(),
            _ => String::new(),
        };
        let mut names = Vec::new();
        for a in attrs {
            let name = a.name.as_str();
            if a.inner {
                match name {
                    "dialect" if a.args.as_deref() == Some("Rust") => {}
                    "dialect" => {
                        return Err(Error::at(a.pos, "only `#![dialect(Rust)]` is supported"))
                    }
                    "targets" if a.args.as_ref().is_some_and(|args| !args.is_empty()) => {
                        self.warnings.push(
                            Error::at(a.pos, "`#![targets(..)]` is unchecked by rattlec")
                                .help("rattlec always targets Solana sBPF"),
                        );
                    }
                    mark if PROOF_MARKS.contains(&mark) => {
                        a.bare()?;
                        self.unchecked(a.pos, &format!("#![{mark}]"));
                    }
                    _ => {
                        return Err(Error::at(
                            a.pos,
                            format!("unsupported file attribute `#![{name}]`"),
                        ))
                    }
                }
                continue;
            }

            let kind = match name {
                "entrypoint" | "instruction" => "fn",
                "accounts" | "event" | "repr" => "struct",
                "error" => "enum",
                "path" => "mod",
                mark if PROOF_MARKS.contains(&mark) => "fn",
                field if FIELDS.contains(&field) => {
                    return Err(Error::at(
                        a.pos,
                        format!("`#[{field}]` belongs on an `#[accounts]` field"),
                    ));
                }
                _ => {
                    let help = did_you_mean(name, ITEMS.iter().chain(PROOF_MARKS).copied());
                    return Err(
                        Error::at(a.pos, format!("unknown attribute `#[{name}]`")).maybe_help(help)
                    );
                }
            };
            if target != kind {
                return Err(Error::at(
                    a.pos,
                    format!("`#[{name}]` belongs on a `{kind}` item"),
                ));
            }
            match name {
                "path" => {
                    if !matches!(self.peek_at(offset + 2), Tok::Punct(";")) {
                        return Err(Error::at(
                            a.pos,
                            "`#[path]` needs a module loaded from a file",
                        ));
                    }
                    names.push(format!("path={}", a.args.as_deref().unwrap_or_default()));
                }
                "instruction" => {
                    let Some(n) = a
                        .args
                        .as_deref()
                        .and_then(parse_number)
                        .filter(|n| *n <= 255)
                    else {
                        return Err(Error::at(
                            a.pos,
                            "`#[instruction(N)]` takes a number from 0 to 255",
                        ));
                    };
                    names.push(format!("instruction={n}"));
                }
                "repr" => {
                    let args = a.args.as_deref().unwrap_or_default();
                    match args.split_whitespace().collect::<Vec<_>>().as_slice() {
                        ["C"] => {}
                        ["C", ",", "packed"] | ["packed"] => names.push("repr_packed".to_string()),
                        _ => {
                            return Err(Error::at(
                                a.pos,
                                "use `#[repr(C)]` or `#[repr(C, packed)]`",
                            ))
                        }
                    }
                }
                mark if PROOF_MARKS.contains(&mark) => {
                    a.bare()?;
                    self.unchecked(a.pos, &format!("#[{mark}]"));
                }
                _ => a.bare()?,
            }
            if names.iter().any(|other| {
                matches!(
                    (other.as_str(), name),
                    ("accounts", "event" | "repr")
                        | ("event" | "repr", "accounts")
                        | ("entrypoint", "instruction")
                        | ("instruction", "entrypoint")
                )
            }) {
                return Err(Error::at(
                    a.pos,
                    format!("`#[{name}]` conflicts with another attribute on this item"),
                ));
            }
            names.push(a.name);
        }
        Ok(names)
    }

    pub(super) fn field_attributes(&mut self) -> Result<Vec<(String, String, Pos)>, Error> {
        let mut out = Vec::new();
        let mut seen = Vec::new();
        while self.is_punct("#") {
            let a = self.attribute()?;
            if a.inner {
                return Err(Error::at(a.pos, "`#![..]` cannot go on an account field"));
            }
            let name = a.name.as_str();
            let canonical = if name == "mut" { "writable" } else { name };
            if !matches!(name, "has_one" | "constraint") && seen.iter().any(|s| s == canonical) {
                return Err(a.duplicate());
            }
            if (name == "mint" && seen.iter().any(|s| s == "token"))
                || (name == "token" && seen.iter().any(|s| s == "mint"))
            {
                return Err(Error::at(
                    a.pos,
                    "an account cannot be both `#[mint]` and `#[token]`",
                ));
            }
            seen.push(canonical.to_string());
            if matches!(name, "signer" | "mut" | "writable") {
                a.bare()?;
            }
            if let Some(args) = &a.args {
                if args.is_empty() && matches!(name, "token" | "init" | "mint") {
                    return Err(Error::at(a.pos, format!("empty arguments on `#[{name}]`")));
                }
                if matches!(name, "token" | "init" | "realloc") {
                    let mut keys = Vec::new();
                    for part in split_args(args) {
                        let key = part.split('=').next().unwrap_or_default().trim();
                        if keys.iter().any(|k| k == key) {
                            return Err(Error::at(
                                a.pos,
                                format!("duplicate `{key}` in `#[{name}(..)]`"),
                            ));
                        }
                        keys.push(key.to_string());
                    }
                }
            }
            out.push((a.name, a.args.unwrap_or_default(), a.pos));
        }
        Ok(out)
    }
}
