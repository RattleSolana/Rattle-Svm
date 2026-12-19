//! `--idl-format anchor`: the program's interface in the format of Anchor's
//! IDL (spec 0.1.0, Anchor 0.30 and later), which Codama and Anchor's own
//! client generators read.
//!
//! It is made from rattlec's own IDL (docs/IDL.md):
//!
//! - an instruction's discriminator is its one tag byte (`[N]`, as
//!   Anchor's custom discriminators allow), and its arguments, packed and
//!   little-endian, are what Borsh makes of the same types;
//! - account data is the 8-byte discriminator and then a `#[repr(C)]`
//!   struct: its type has `"serialization": "bytemuck"` and the padding
//!   `#[repr(C)]` puts between fields as explicit `_paddingN` byte arrays,
//!   so that reading the fields in order, as a client does, finds each at
//!   its offset;
//! - events are logged as Anchor logs them (discriminator, then the fields
//!   packed), so their types are plain structs;
//! - `#[seeds]` become `pda` seeds, `#[address]` an account's `address`,
//!   and `#[has_one(f)]` on account `a` makes `f` list `a` in `relations`.
//!
//! What Anchor's format has no place for (owner checks, token and mint
//! checks, `init`, `close`, `realloc`) stays in rattlec's own IDL.

use crate::json::{n, obj, s, Json};

/// The sizes and alignments of the structs account data holds in place
/// (the IDL's `layouts`), by name.
type Layouts = Vec<(String, u64, u64)>;

/// The alignment of a field or element type in rattlec's IDL.
fn align_of(t: &Json, layouts: &Layouts) -> u64 {
    match t {
        Json::Str(name) if name == "pubkey" => 1,
        Json::Str(_) => size_of(t, layouts).min(8),
        _ if t.get("defined").str().is_some() => layouts.iter().find(|l| Some(l.0.as_str()) == t.get("defined").str()).map_or(1, |l| l.2),
        _ => 1,
    }
}

/// The fields of a `#[repr(C)]` struct for Anchor's `bytemuck` types: in
/// order, with the padding made explicit, and a `List<T, N>` field `x` as
/// `x_len: u32`, padding to `T`'s alignment and `x: [T; N]`.
fn bytemuck_fields(fields: &[Json], size: Option<u64>, layouts: &Layouts) -> Vec<Json> {
    let mut out = Vec::new();
    let mut at = 0u64;
    let mut pads = 0;
    for f in fields {
        let off = f.get("offset").num().unwrap_or(at as f64) as u64;
        if off > at {
            out.push(padding(pads, off - at));
            pads += 1;
        }
        let name = f.get("name").str().unwrap_or("");
        if let [e, count] = f.get("type").get("list").arr() {
            let items = if align_of(e, layouts) > 4 { 8 } else { 4 };
            out.push(obj(vec![("name", s(format!("{name}_len"))), ("type", s("u32"))]));
            if items > 4 {
                out.push(padding(pads, items - 4));
                pads += 1;
            }
            out.push(obj(vec![("name", s(name)), ("type", obj(vec![("array", Json::Arr(vec![anchor_type(e), count.clone()]))]))]));
            at = off + items + size_of(e, layouts) * count.num().unwrap_or(0.0) as u64;
            continue;
        }
        out.push(obj(vec![("name", f.get("name").clone()), ("type", anchor_type(f.get("type")))]));
        at = off + size_of(f.get("type"), layouts);
    }
    let size = size.unwrap_or(at);
    if size > at {
        out.push(padding(pads, size - at));
    }
    out
}

/// The size of a type in rattlec's IDL.
fn size_of(t: &Json, layouts: &Layouts) -> u64 {
    match t {
        Json::Str(name) => match name.as_str() {
            "u8" | "i8" | "bool" => 1,
            "u16" | "i16" => 2,
            "u32" | "i32" => 4,
            "u64" | "i64" => 8,
            "u128" | "i128" => 16,
            "pubkey" => 32,
            _ => 8,
        },
        Json::Obj(_) => {
            if let Some(n) = t.get("bytes").num() {
                return n as u64;
            }
            if let [e, count] = t.get("array").arr() {
                return size_of(e, layouts) * count.num().unwrap_or(0.0) as u64;
            }
            if let Some(d) = t.get("defined").str() {
                return layouts.iter().find(|l| l.0 == d).map_or(0, |l| l.1);
            }
            // `{ "ref": .. }`: an address.
            8
        }
        _ => 0,
    }
}

/// A type in Anchor's form.
fn anchor_type(t: &Json) -> Json {
    match t {
        Json::Str(_) => t.clone(),
        Json::Obj(_) if !matches!(t.get("option"), Json::Null) => obj(vec![("option", anchor_type(t.get("option")))]),
        Json::Obj(_) if !matches!(t.get("vec"), Json::Null) => obj(vec![("vec", anchor_type(t.get("vec")))]),
        Json::Obj(_) if t.get("defined").str().is_some() => {
            obj(vec![("defined", obj(vec![("name", s(t.get("defined").str().unwrap_or("").replace("::", "_")))]))])
        }
        Json::Obj(_) => {
            if let Some(n) = t.get("bytes").num() {
                return obj(vec![("array", Json::Arr(vec![s("u8"), Json::Num(n)]))]);
            }
            if let [e, count] = t.get("array").arr() {
                return obj(vec![("array", Json::Arr(vec![anchor_type(e), count.clone()]))]);
            }
            // A reference: its address.
            s("u64")
        }
        _ => s("u64"),
    }
}

/// `#[repr(C)]`, or `#[repr(C, packed)]` when the IDL says `packed`.
fn repr(st: &Json) -> Json {
    if st.get("packed") == &Json::Bool(true) {
        return obj(vec![("kind", s("c")), ("packed", Json::Bool(true))]);
    }
    obj(vec![("kind", s("c"))])
}

fn padding(k: usize, bytes: u64) -> Json {
    obj(vec![("name", s(format!("_padding{k}"))), ("type", obj(vec![("array", Json::Arr(vec![s("u8"), n(bytes as f64)]))]))])
}

/// Anchor's IDL for the program, from rattlec's IDL `own` (JSON text),
/// at program address `address` (base58).
pub fn from_idl(own: &str, address: &str, version: &str) -> Result<String, String> {
    let own = Json::parse(own).ok_or("rattlec's IDL isn't JSON")?;
    let name = own.get("name").str().unwrap_or("program").to_string();
    let mut types = Vec::new();

    // Who has a `has_one` naming whom, for `relations`.
    let mut relations: Vec<(String, String, String)> = Vec::new();
    for ix in own.get("instructions").arr() {
        let ix_name = ix.get("name").str().unwrap_or("");
        for a in ix.get("accounts").arr() {
            for f in a.get("hasOne").arr() {
                if let (Some(target), Some(holder)) = (f.str(), a.get("name").str()) {
                    relations.push((ix_name.to_string(), target.to_string(), holder.to_string()));
                }
            }
        }
    }

    let mut instructions = Vec::new();
    for ix in own.get("instructions").arr() {
        let ix_name = ix.get("name").str().unwrap_or("").to_string();
        let mut accounts = Vec::new();
        for a in ix.get("accounts").arr() {
            let a_name = a.get("name").str().unwrap_or("").to_string();
            let mut fields = vec![
                ("name", s(&a_name)),
                ("writable", Json::Bool(a.get("writable") == &Json::Bool(true))),
                ("signer", Json::Bool(a.get("signer") == &Json::Bool(true))),
            ];
            if let Some(addr) = a.get("address").str() {
                fields.push(("address", s(addr)));
            }
            if !a.get("seeds").arr().is_empty() {
                let mut seeds = Vec::new();
                for seed in a.get("seeds").arr() {
                    if let Some(text) = seed.get("const").str() {
                        seeds.push(obj(vec![
                            ("kind", s("const")),
                            ("value", Json::Arr(text.bytes().map(|b| n(b as f64)).collect())),
                        ]));
                    } else if let Some(acc) = seed.get("account").str() {
                        seeds.push(obj(vec![("kind", s("account")), ("path", s(acc))]));
                    } else if let Some(arg) = seed.get("arg").str() {
                        seeds.push(obj(vec![("kind", s("arg")), ("path", s(arg))]));
                    }
                }
                fields.push(("pda", obj(vec![("seeds", Json::Arr(seeds))])));
            }
            let rel: Vec<Json> = relations.iter().filter(|r| r.0 == ix_name && r.1 == a_name).map(|r| s(&r.2)).collect();
            if !rel.is_empty() {
                fields.push(("relations", Json::Arr(rel)));
            }
            accounts.push(obj(fields));
        }
        let args: Vec<Json> = ix
            .get("args")
            .arr()
            .iter()
            .map(|a| obj(vec![("name", a.get("name").clone()), ("type", anchor_type(a.get("type")))]))
            .collect();
        let tag = ix.get("discriminator").num().unwrap_or(0.0);
        instructions.push(obj(vec![
            ("name", s(&ix_name)),
            ("discriminator", Json::Arr(vec![Json::Num(tag)])),
            ("accounts", Json::Arr(accounts)),
            ("args", Json::Arr(args)),
        ]));
    }

    let layouts: Layouts = own
        .get("layouts")
        .arr()
        .iter()
        .map(|l| (l.get("name").str().unwrap_or("").to_string(), l.get("size").num().unwrap_or(0.0) as u64, l.get("align").num().unwrap_or(1.0) as u64))
        .collect();
    let mut accounts = Vec::new();
    for acc in own.get("accounts").arr() {
        let acc_name = acc.get("name").str().unwrap_or("").replace("::", "_");
        accounts.push(obj(vec![("name", s(&acc_name)), ("discriminator", acc.get("discriminator").clone())]));
        let fields = bytemuck_fields(acc.get("fields").arr(), acc.get("size").num().map(|n| n as u64), &layouts);
        types.push(obj(vec![
            ("name", s(&acc_name)),
            ("serialization", s("bytemuck")),
            ("repr", repr(acc)),
            ("type", obj(vec![("kind", s("struct")), ("fields", Json::Arr(fields))])),
        ]));
    }

    // The structs account data holds in place, as account data is laid out.
    for l in own.get("layouts").arr() {
        let l_name = l.get("name").str().unwrap_or("").replace("::", "_");
        if types.iter().any(|t: &Json| t.get("name").str() == Some(l_name.as_str())) {
            continue;
        }
        let fields = bytemuck_fields(l.get("fields").arr(), l.get("size").num().map(|n| n as u64), &layouts);
        types.push(obj(vec![
            ("name", s(&l_name)),
            ("serialization", s("bytemuck")),
            ("repr", repr(l)),
            ("type", obj(vec![("kind", s("struct")), ("fields", Json::Arr(fields))])),
        ]));
    }

    // Argument structs: Borsh structs, their fields packed in order.
    for st in own.get("types").arr() {
        let st_name = st.get("name").str().unwrap_or("").replace("::", "_");
        if types.iter().any(|t: &Json| t.get("name").str() == Some(st_name.as_str())) {
            return Err(format!("`{st_name}` is both account data and an instruction argument; Anchor's IDL has one type of a name"));
        }
        let fields: Vec<Json> = st
            .get("fields")
            .arr()
            .iter()
            .map(|f| obj(vec![("name", f.get("name").clone()), ("type", anchor_type(f.get("type")))]))
            .collect();
        types.push(obj(vec![("name", s(&st_name)), ("type", obj(vec![("kind", s("struct")), ("fields", Json::Arr(fields))]))]));
    }

    let mut events = Vec::new();
    for ev in own.get("events").arr() {
        let ev_name = ev.get("name").str().unwrap_or("").replace("::", "_");
        events.push(obj(vec![("name", s(&ev_name)), ("discriminator", ev.get("discriminator").clone())]));
        let fields: Vec<Json> = ev
            .get("fields")
            .arr()
            .iter()
            .map(|f| obj(vec![("name", f.get("name").clone()), ("type", anchor_type(f.get("type")))]))
            .collect();
        let ty = obj(vec![("name", s(&ev_name)), ("type", obj(vec![("kind", s("struct")), ("fields", Json::Arr(fields))]))]);
        // An event that is also an argument is already there, as the same
        // Borsh struct.
        if !types.iter().any(|x| x.text() == ty.text()) {
            types.push(ty);
        }
    }

    let errors: Vec<Json> = own
        .get("errors")
        .arr()
        .iter()
        .map(|e| {
            let mut f = vec![("code", e.get("code").clone()), ("name", e.get("name").clone())];
            if let Some(m) = e.get("msg").str() {
                f.push(("msg", s(m)));
            }
            obj(f)
        })
        .collect();

    let idl = obj(vec![
        ("address", s(address)),
        (
            "metadata",
            obj(vec![
                ("name", s(&name)),
                ("version", s(version)),
                ("spec", s("0.1.0")),
                ("description", s("Compiled by rattlec")),
            ]),
        ),
        ("instructions", Json::Arr(instructions)),
        ("accounts", Json::Arr(accounts)),
        ("events", Json::Arr(events)),
        ("errors", Json::Arr(errors)),
        ("types", Json::Arr(types)),
    ]);
    Ok(pretty(&idl, 0) + "\n")
}

/// JSON text, indented two spaces a level; short arrays of numbers on one line.
fn pretty(v: &Json, depth: usize) -> String {
    let pad = "  ".repeat(depth + 1);
    let end = "  ".repeat(depth);
    match v {
        Json::Arr(a) if a.is_empty() => "[]".into(),
        Json::Arr(a) if a.iter().all(|x| matches!(x, Json::Num(_))) && a.len() <= 40 => v.text().replace(',', ", "),
        Json::Arr(a) => {
            let items: Vec<String> = a.iter().map(|x| format!("{pad}{}", pretty(x, depth + 1))).collect();
            format!("[\n{}\n{end}]", items.join(",\n"))
        }
        Json::Obj(f) if f.is_empty() => "{}".into(),
        Json::Obj(f) => {
            let items: Vec<String> = f.iter().map(|(k, x)| format!("{pad}{}: {}", Json::Str(k.clone()).text(), pretty(x, depth + 1))).collect();
            format!("{{\n{}\n{end}}}", items.join(",\n"))
        }
        _ => v.text(),
    }
}
