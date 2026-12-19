//! `--idl-format anchor`: the IDL has the shape of Anchor's IDL spec 0.1.0,
//! and its types describe the bytes the program reads and writes.
//! (scripts/anchor-idl-check runs Codama and Anchor's own coder on it.)

use rattlec::json::Json;

fn idl(src: &str) -> Json {
    let text = rattlec::anchor_idl_files("p.rt", src, &mut |_| None, "p", "9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin").unwrap();
    Json::parse(&text).expect("JSON")
}

fn keys(v: &Json) -> Vec<&str> {
    match v {
        Json::Obj(f) => f.iter().map(|x| x.0.as_str()).collect(),
        _ => panic!("not an object: {}", v.text()),
    }
}

/// An `IdlType` of the spec; its size in bytes as Borsh (and bytemuck,
/// with no padding) lays it out.
fn type_size(t: &Json, types: &[Json]) -> u64 {
    match t {
        Json::Str(s) => match s.as_str() {
            "bool" | "u8" | "i8" => 1,
            "u16" | "i16" => 2,
            "u32" | "i32" | "f32" => 4,
            "u64" | "i64" | "f64" => 8,
            "u128" | "i128" => 16,
            "pubkey" => 32,
            other => panic!("not a fixed-size IdlType: {other}"),
        },
        _ => {
            if let [e, n] = t.get("array").arr() {
                return type_size(e, types) * n.num().expect("array length") as u64;
            }
            let name = t.get("defined").get("name").str().unwrap_or_else(|| panic!("unknown IdlType {}", t.text()));
            let def = types.iter().find(|d| d.get("name").str() == Some(name)).expect("defined type");
            def.get("type").get("fields").arr().iter().map(|f| type_size(f.get("type"), types)).sum()
        }
    }
}

#[test]
fn the_shape_of_anchors_idl() {
    let src = std::fs::read_to_string(format!("{}/tests/programs/anchor_idl.rt", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let v = idl(&src);
    assert_eq!(keys(&v), ["address", "metadata", "instructions", "accounts", "events", "errors", "types"]);
    assert_eq!(v.get("metadata").get("spec").str(), Some("0.1.0"));
    assert_eq!(v.get("metadata").get("name").str(), Some("p"));
    let types = v.get("types").arr();

    let ix = &v.get("instructions").arr()[0];
    assert_eq!(ix.get("name").str(), Some("deposit"));
    assert_eq!(ix.get("discriminator").text(), "[7]");
    for a in ix.get("accounts").arr() {
        assert!(matches!(a.get("writable"), Json::Bool(_)) && matches!(a.get("signer"), Json::Bool(_)));
    }
    let vault = &ix.get("accounts").arr()[1];
    assert_eq!(vault.get("pda").get("seeds").text(), r#"[{"kind":"const","value":[118,97,117,108,116]},{"kind":"account","path":"authority"}]"#);
    assert_eq!(ix.get("accounts").arr()[0].get("relations").text(), r#"["vault"]"#);
    // Arguments: the bytes after the tag, as rattlec reads them.
    let args: u64 = ix.get("args").arr().iter().map(|a| type_size(a.get("type"), types)).sum();
    assert_eq!(args, 8 + 1);

    // The account: its discriminator, and a bytemuck type whose fields,
    // padding included, cover the struct.
    let acc = &v.get("accounts").arr()[0];
    assert_eq!(acc.get("name").str(), Some("Vault"));
    let disc: Vec<u8> = acc.get("discriminator").arr().iter().map(|x| x.num().unwrap() as u8).collect();
    assert_eq!(u64::from_le_bytes(disc.try_into().unwrap()), rattlec::accounts::discriminator("Vault"));
    let vault_t = types.iter().find(|t| t.get("name").str() == Some("Vault")).unwrap();
    assert_eq!(vault_t.get("serialization").str(), Some("bytemuck"));
    assert_eq!(vault_t.get("repr").get("kind").str(), Some("c"));
    assert_eq!(type_size(&Json::parse(r#"{"defined":{"name":"Vault"}}"#).unwrap(), types), 56);
    let names: Vec<&str> = vault_t.get("type").get("fields").arr().iter().map(|f| f.get("name").str().unwrap()).collect();
    assert_eq!(names, ["flag", "authority", "_padding0", "amount", "small", "_padding1"]);

    // The event, as `emit!` logs it: packed.
    let ev = &v.get("events").arr()[0];
    assert_eq!(ev.get("name").str(), Some("Deposited"));
    assert_eq!(type_size(&Json::parse(r#"{"defined":{"name":"Deposited"}}"#).unwrap(), types), 32 + 8 + 1);

    // Errors: the program's, and the generated checks'.
    let errors = v.get("errors").arr();
    assert!(errors.iter().any(|e| e.get("code").num() == Some(6000.0) && e.get("name").str() == Some("Locked") && e.get("msg").str() == Some("The vault is locked.")));
    assert!(errors.iter().any(|e| e.get("code").num() == Some(2017.0)));
}

#[test]
fn a_program_without_instructions_has_an_empty_one() {
    let v = idl("use sol::*;\n#[entrypoint]\nfn main(input: u64) -> u64 {\n    0\n}\n");
    assert_eq!(v.get("instructions").text(), "[]");
    assert_eq!(v.get("types").text(), "[]");
}

/// Every kind of instruction argument, as the spec's types: what Anchor's
/// coder encodes from them is checked against the `borsh` crate's bytes by
/// scripts/anchor-idl-check and harness/tests/args.rs.
#[test]
fn argument_types() {
    let src = include_str!("programs/anchor_args.rt");
    let text = rattlec::anchor_idl_files("p.rt", src, &mut |_| None, "p", "9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin").unwrap();
    Json::parse(&text).expect("JSON");
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    for want in [
        r#"{"name":"owner","type":"pubkey"}"#,
        r#"{"name":"seed","type":{"array":["u8",4]}}"#,
        r#"{"name":"memo","type":"bytes"}"#,
        r#"{"name":"name","type":"string"}"#,
        r#"{"name":"x","type":{"option":"u64"}}"#,
        r#"{"name":"p","type":{"defined":{"name":"Params"}}}"#,
        r#"{"name":"legs","type":{"vec":{"defined":{"name":"Leg"}}}}"#,
        r#"{"name":"keys","type":{"vec":"pubkey"}}"#,
        r#"{"name":"flag","type":{"option":"bool"}}"#,
        r#"{"name":"Params","type":{"kind":"struct","fields":[{"name":"fee","type":"u16"},{"name":"amount","type":"u64"},{"name":"open","type":"bool"},{"name":"tag","type":{"array":["u8",3]}}]}}"#,
    ] {
        assert!(compact.contains(want), "{want}\n{text}");
    }
}

/// Audit I2: a struct that is an `#[event]` and an argument is one type.
#[test]
fn an_event_that_is_an_argument_is_one_type() {
    let src = "use sol::*;\n#[accounts]\nstruct A {}\n#[event]\nstruct Moved { amount: u64 }\n#[instruction(0)]\nfn f(a: &A, m: &Moved) -> u64 { emit!(Moved { amount: m.amount }); 0 }\n";
    let text = rattlec::anchor_idl_files("p.rt", src, &mut |_| None, "p", "9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin").unwrap();
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    assert_eq!(compact.matches(r#""name":"Moved","type":"#).count(), 1, "{text}");
}

/// Structs held in place and `List`s, in both IDLs: rattlec's own lists the
/// held structs in `layouts` and a list as `{ "list": [T, N] }`; Anchor's
/// has a `bytemuck` type for each, and a list as its length, padding and
/// slots, every type's fields adding up to its size.
#[test]
fn lists_and_structs_held_in_place() {
    let src = r#"
#[repr(C)]
struct Order { price: u64, size: u32, bid: bool }
#[repr(C, packed)]
struct Leg { a: u64, b: bool }
#[repr(C)]
struct Book { tag: u8, orders: List<Order, 3>, legs: List<Leg, 2>, best: Order, pair: [Leg; 2], admins: [Pubkey; 2], xs: List<u64, 2> }
#[accounts]
struct Use { #[writable] book: Account<Book> }
#[instruction(0)]
fn f(a: &Use) -> u64 { a.book.orders.push_zeroed().price = 1; 0 }
"#;
    let own = rattlec::idl_files("p.rt", src, &mut |_| None, "p").unwrap();
    for want in [
        r#"{ "name": "orders", "type": { "list": [{ "defined": "Order" }, 3] }, "offset": 8 }"#,
        r#"{ "name": "legs", "type": { "list": [{ "defined": "Leg" }, 2] }, "offset": 64 }"#,
        r#"{ "name": "best", "type": { "defined": "Order" }, "offset": 88 }"#,
        r#"{ "name": "pair", "type": { "array": [{ "defined": "Leg" }, 2] }, "offset": 104 }"#,
        r#"{ "name": "admins", "type": { "array": ["pubkey", 2] }, "offset": 122 }"#,
        r#"{ "name": "xs", "type": { "list": ["u64", 2] }, "offset": 192 }"#,
        r#""size": 216"#,
        r#"{ "name": "Leg", "size": 9, "align": 1, "packed": true, "fields": [{ "name": "a", "type": "u64", "offset": 0 }, { "name": "b", "type": "bool", "offset": 8 }] }"#,
        r#"{ "name": "Order", "size": 16, "align": 8, "fields": ["#,
    ] {
        assert!(own.contains(want), "no {want} in\n{own}");
    }
    let v = idl(src);
    let types = v.get("types").arr();
    let book = types.iter().find(|t| t.get("name").str() == Some("Book")).expect("Book");
    let names: Vec<&str> = book.get("type").get("fields").arr().iter().map(|f| f.get("name").str().unwrap()).collect();
    assert_eq!(
        names,
        ["tag", "_padding0", "orders_len", "_padding1", "orders", "legs_len", "legs", "_padding2", "best", "pair", "admins", "_padding3", "xs_len", "_padding4", "xs"]
    );
    for (name, size) in [("Book", 216), ("Order", 16), ("Leg", 9)] {
        let t = types.iter().find(|t| t.get("name").str() == Some(name)).unwrap_or_else(|| panic!("no {name}"));
        assert_eq!(t.get("serialization").str(), Some("bytemuck"));
        let sum: u64 = t.get("type").get("fields").arr().iter().map(|f| type_size(f.get("type"), types)).sum();
        assert_eq!(sum, size, "{name}");
    }
}

/// Audit of e53de27, MEDIUM: a struct from a module held in place is named
/// by its path, so two structs called `Inner` stay two types in both IDLs,
/// each with its own layout (and a list of the 8-aligned one keeps its
/// padding before the slots).
#[test]
fn held_structs_of_the_same_name_stay_apart() {
    let src = r#"
mod m {
    #[repr(C)]
    pub struct Inner { pub a: u64 }
}
#[repr(C, packed)]
struct Inner { b: u8 }
#[repr(C)]
struct Book { xs: List<m::Inner, 2>, y: Inner }
#[accounts]
struct Use { #[writable] book: Account<Book> }
#[instruction(0)]
fn f(a: &Use) -> u64 { a.book.xs.push_zeroed().a = 1; a.book.y.b = 2; 0 }
"#;
    let own = rattlec::idl_files("p.rt", src, &mut |_| None, "p").unwrap();
    for want in [
        r#"{ "name": "xs", "type": { "list": [{ "defined": "m::Inner" }, 2] }, "offset": 0 }"#,
        r#"{ "name": "y", "type": { "defined": "Inner" }, "offset": 24 }"#,
        r#"{ "name": "m::Inner", "size": 8, "align": 8"#,
        r#"{ "name": "Inner", "size": 1, "align": 1"#,
    ] {
        assert!(own.contains(want), "no {want} in\n{own}");
    }
    let v = idl(src);
    let types = v.get("types").arr();
    let book = types.iter().find(|t| t.get("name").str() == Some("Book")).expect("Book");
    let fields: Vec<String> = book.get("type").get("fields").arr().iter().map(|f| format!("{} {}", f.get("name").str().unwrap(), f.get("type").text())).collect();
    assert_eq!(fields[..3], [r#"xs_len "u32""#, r#"_padding0 {"array":["u8",4]}"#, r#"xs {"array":[{"defined":{"name":"m_Inner"}},2]}"#], "{fields:?}");
    assert_eq!(fields[3], r#"y {"defined":{"name":"Inner"}}"#, "{fields:?}");
    for name in ["m_Inner", "Inner"] {
        assert!(types.iter().any(|t| t.get("name").str() == Some(name)), "no {name}");
    }
}

/// Audit of e53de27, LOW: a packed struct, account data or held in place,
/// says so in both IDLs, so a client lays it out with no padding.
#[test]
fn packed_structs_say_so() {
    let src = r#"
#[repr(C, packed)]
struct Leg { a: u64, b: bool }
#[repr(C, packed)]
struct Book { tag: u8, legs: [Leg; 2] }
#[accounts]
struct Use { #[writable] book: Account<Book> }
#[instruction(0)]
fn f(a: &Use) -> u64 { a.book.legs[0].a = 1; 0 }
"#;
    let own = rattlec::idl_files("p.rt", src, &mut |_| None, "p").unwrap();
    assert!(own.contains(r#""size": 19,
      "packed": true,"#), "{own}");
    assert!(own.contains(r#"{ "name": "Leg", "size": 9, "align": 1, "packed": true, "fields""#), "{own}");
    let v = idl(src);
    for name in ["Book", "Leg"] {
        let t = v.get("types").arr().iter().find(|t| t.get("name").str() == Some(name)).cloned().unwrap();
        assert_eq!(t.get("repr").text(), r#"{"kind":"c","packed":true}"#, "{name}");
    }
}
