//! The syntax tree of the Rattle subset that rattlec compiles.

use crate::error::Pos;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    U8,
    U16,
    U32,
    U64,
    /// Two words: the low 64 bits, then the high 64 bits.
    U128,
    /// Signed integers: two's complement. In a register, an `i8` to `i64`
    /// is sign-extended to 64 bits; an `i128` is two words like a `u128`.
    I8,
    I16,
    I32,
    I64,
    I128,
    Bool,
    Unit,
    /// `&str`: a pointer and a length.
    Str,
    /// `&[u8]`: a pointer and a length.
    Bytes,
    /// `&S` or `&mut S` (when `true`) for a `struct S`: an address.
    Struct(&'static str, bool),
    /// `(A, B, ..)`: its elements' words in order, at most 4 in all, as a
    /// function returns them in r0 to r3.
    Tuple(&'static [Type]),
    /// `Option<T>`: a word that is 1 for `Some` and 0 for `None`, then
    /// `T`'s words (zero for `None`).
    Option(&'static Type),
    /// `&[T]` for an element other than `u8` (that is `Bytes`): the
    /// address of the first element and the length, the elements packed
    /// one after another. `T` is an integer, a `bool`, a struct (`&S`, the
    /// element read as a reference) or `Bytes` for `&[Pubkey]` (32 bytes
    /// each, read as a `&[u8]`).
    Slice(&'static Type),
    /// A `List<T, N>` field of a struct, by its address: a `u32` length,
    /// then the elements.
    List(&'static ListTy),
    /// `S`, a struct value: its bytes, in a region of a stack frame (or
    /// a caller's, for an argument). In a register it is the address of
    /// those bytes, and whoever takes the value copies them at once. `true`
    /// when the place holding it can change (a `let mut`).
    Val(&'static str, bool),
}

/// What a `List<T, N>` holds, and where.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListTy {
    /// An integer, a `bool`, `Bytes` (a `Pubkey`) or a struct reference,
    /// `&mut` when the list is.
    pub elem: Type,
    pub cap: u64,
    /// Each element's size; the first is at `list_items(align)`.
    pub size: u64,
    pub align: u64,
    /// Reached through a `&mut`: it can change.
    pub mutable: bool,
}

/// How an `#[instruction]` argument is laid out in the instruction data,
/// as Borsh lays it out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArgShape {
    /// An integer or `bool`, little-endian, of its width.
    Int(Type),
    /// `Pubkey`: 32 bytes.
    Pubkey,
    /// `[u8; N]`: N bytes.
    ByteArray(u64),
    /// `&[u8]` or `Vec<u8>`: a `u32` length, then the bytes.
    Bytes,
    /// `&str`: a `u32` length, then that many bytes of UTF-8.
    Str,
    /// `Option<T>`: a byte, 0 for `None` or 1 for `Some`, then a `T` after 1.
    Option(Box<ArgShape>),
    /// `&S`: the fields in order, without padding.
    Struct(String),
    /// `Vec<T>` for a fixed-size `T`: a `u32` count, then the elements.
    Vec(Box<ArgShape>),
    /// Not an instruction argument.
    Other,
}

impl Type {
    /// How many 64-bit words a value of this type takes.
    pub fn words(self) -> usize {
        match self {
            Type::Unit => 0,
            Type::Str | Type::Bytes | Type::U128 | Type::I128 | Type::Slice(_) => 2,
            Type::Tuple(ts) => ts.iter().map(|t| t.words()).sum(),
            Type::Option(t) => 1 + t.words(),
            _ => 1,
        }
    }

    /// A tuple of these types.
    /// Whether a tuple of these types can be: integers, `bool`s and
    /// struct references, at most 4 words.
    pub fn tuple_ok(t: Type) -> bool {
        !(t.words() > 4 || matches!(t, Type::Tuple(ts) if ts.iter().any(|e| !(e.is_int() || matches!(e, Type::Bool | Type::Struct(..))))))
    }

    pub fn tuple(types: Vec<Type>) -> Type {
        Type::Tuple(Box::leak(types.into_boxed_slice()))
    }

    /// For a tuple, element `i`'s type and the word it starts at.
    pub fn element(self, i: usize) -> Option<(Type, usize)> {
        let Type::Tuple(ts) = self else { return None };
        let t = *ts.get(i)?;
        Some((t, ts[..i].iter().map(|t| t.words()).sum()))
    }

    /// `Option<t>`.
    pub fn option(t: Type) -> Type {
        Type::Option(Box::leak(Box::new(t)))
    }

    /// `&[t]` (`&[u8]` is `Bytes`).
    pub fn slice(t: Type) -> Type {
        if t == Type::U8 {
            Type::Bytes
        } else {
            Type::Slice(Box::leak(Box::new(t)))
        }
    }

    /// A list of `elem`s, `&mut` or not.
    pub fn list(elem: Type, cap: u64, size: u64, align: u64, mutable: bool) -> Type {
        let elem = elem.with_mut(mutable);
        Type::List(Box::leak(Box::new(ListTy { elem, cap, size, align, mutable })))
    }

    /// A struct reference made `&mut` or not, as `mutable` says; inside an
    /// `Option` or a slice too. Other types are as they are.
    pub fn with_mut(self, mutable: bool) -> Type {
        match self {
            Type::Struct(s, _) => Type::Struct(s, mutable),
            Type::Option(t) => Type::option(t.with_mut(mutable)),
            Type::Slice(t @ Type::Struct(..)) => Type::slice(t.with_mut(mutable)),
            t => t,
        }
    }

    /// A reference to a struct, `&mut` or not, by its struct's name.
    pub fn struct_ref(name: &str, mutable: bool) -> Type {
        Type::Struct(Box::leak(name.to_string().into_boxed_str()), mutable)
    }

    /// Whether a value of type `got` can go where a `self` is expected:
    /// the same type, or a `&mut S` where a `&S` is expected.
    pub fn accepts(self, got: Type) -> bool {
        self == got
            || matches!((self, got), (Type::Struct(a, false), Type::Struct(b, true)) if a == b)
            || matches!((self, got), (Type::Val(a, _), Type::Val(b, _)) if a == b)
            || matches!((self, got), (Type::Option(a), Type::Option(b)) if a.accepts(*b))
            || matches!((self, got), (Type::Slice(a), Type::Slice(b)) if a.accepts(*b))
            || matches!((self, got), (Type::List(a), Type::List(b))
                if a.cap == b.cap && a.size == b.size && a.elem.with_mut(false) == b.elem.with_mut(false) && (!a.mutable || b.mutable))
    }

    pub fn is_int(self) -> bool {
        matches!(self, Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::U128) || self.is_signed()
    }

    pub fn is_signed(self) -> bool {
        matches!(self, Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::I128)
    }

    /// A 128-bit integer: two words.
    pub fn is_wide(self) -> bool {
        matches!(self, Type::U128 | Type::I128)
    }

    /// The width of an integer type in bits.
    pub fn bits(self) -> u32 {
        match self {
            Type::U8 | Type::I8 => 8,
            Type::U16 | Type::I16 => 16,
            Type::U32 | Type::I32 => 32,
            Type::U128 | Type::I128 => 128,
            _ => 64,
        }
    }

    /// The largest value (for a signed type, 2^(bits-1) - 1).
    pub fn max(self) -> u128 {
        match self {
            Type::U8 => u8::MAX as u128,
            Type::U16 => u16::MAX as u128,
            Type::U32 => u32::MAX as u128,
            Type::U128 => u128::MAX,
            Type::Bool => 1,
            t if t.is_signed() => (1u128 << (t.bits() - 1)) - 1,
            _ => u64::MAX as u128,
        }
    }

    /// The smallest value, as an `i128`.
    pub fn min_value(self) -> i128 {
        if self.is_signed() {
            -1i128 << (self.bits() - 1)
        } else {
            0
        }
    }

    /// `v` cut to this type's width: the low bits for an unsigned type,
    /// sign-extended to 128 bits for a signed one (the form an `i8` to
    /// `i128` value has throughout, as an `i128`'s bits).
    pub fn wrap(self, v: u128) -> u128 {
        let shift = 128 - self.bits();
        if self.is_signed() {
            (((v << shift) as i128) >> shift) as u128
        } else if self == Type::Bool {
            v & 1
        } else {
            (v << shift) >> shift
        }
    }

    /// Whether `v`, as 128 bits of this type's form, is in range.
    pub fn fits(self, v: u128) -> bool {
        self.wrap(v) == v
    }

    pub fn name(self) -> &'static str {
        match self {
            Type::U8 => "u8",
            Type::U16 => "u16",
            Type::U32 => "u32",
            Type::U64 => "u64",
            Type::U128 => "u128",
            Type::I8 => "i8",
            Type::I16 => "i16",
            Type::I32 => "i32",
            Type::I64 => "i64",
            Type::I128 => "i128",
            Type::Bool => "bool",
            Type::Unit => "()",
            Type::Str => "&str",
            Type::Bytes => "&[u8]",
            Type::Struct(name, mutable) => {
                Box::leak(format!("&{}{name}", if mutable { "mut " } else { "" }).into_boxed_str())
            }
            Type::Val(name, _) => name,
            Type::Tuple(ts) => Box::leak(format!("({})", ts.iter().map(|t| t.name()).collect::<Vec<_>>().join(", ")).into_boxed_str()),
            Type::Option(t) => Box::leak(format!("Option<{}>", t.name()).into_boxed_str()),
            Type::Slice(Type::Bytes) => "&[Pubkey]",
            Type::Slice(Type::Struct(s, m)) => Box::leak(format!("&{}[{s}]", if *m { "mut " } else { "" }).into_boxed_str()),
            Type::Slice(t) => Box::leak(format!("&[{}]", t.name()).into_boxed_str()),
            Type::List(l) => {
                let e = match l.elem {
                    Type::Bytes => "Pubkey",
                    Type::Struct(s, _) => s,
                    t => t.name(),
                };
                Box::leak(format!("&{}List<{e}, {}>", if l.mutable { "mut " } else { "" }, l.cap).into_boxed_str())
            }
        }
    }

    /// `u8::MAX`, `u64::MIN` and so on: the value and the type.
    pub fn assoc_const(path: &[String]) -> Option<(u128, Type)> {
        let [ty, name] = path else { return None };
        let ty = Type::from_name(ty).filter(|t| t.is_int())?;
        match name.as_str() {
            "MAX" => Some((ty.max(), ty)),
            "MIN" => Some((ty.min_value() as u128, ty)),
            _ => None,
        }
    }

    pub fn from_name(name: &str) -> Option<Type> {
        Some(match name {
            "u8" => Type::U8,
            "u16" => Type::U16,
            "u32" => Type::U32,
            "u64" | "usize" => Type::U64,
            "u128" => Type::U128,
            "i8" => Type::I8,
            "i16" => Type::I16,
            "i32" => Type::I32,
            "i64" | "isize" => Type::I64,
            "i128" => Type::I128,
            "bool" => Type::Bool,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Program {
    pub items: Vec<Item>,
    /// The `#[accounts]` structs, `#[instruction]` functions and `#[error]`
    /// enums, as `--idl` describes them.
    pub interface: crate::accounts::Interface,
    /// The names of the files it was read from, by `Pos::file`, relative
    /// to the root file's directory; panics in a file other than the root
    /// (0) name it.
    pub files: Vec<String>,
    /// What compiles but is likely a mistake: `rattlec` prints these.
    pub warnings: Vec<crate::error::Error>,
}

#[derive(Clone, Debug)]
pub enum Item {
    Fn(FnDef),
    Const(ConstDef),
    /// `use a::b;` or `use a::{b, c};`, as one path per name, with `*` for a glob.
    Use(Vec<Vec<String>>, Pos),
    Struct(StructDef),
    /// `mod name;` or `mod name { .. }`; the modules pass replaces these.
    Mod(ModDef),
}

#[derive(Clone, Debug)]
pub struct ModDef {
    pub name: String,
    /// The items of `mod name { .. }`; `None` for `mod name;`, whose items
    /// are in a file.
    pub items: Option<Vec<Item>>,
    /// The file named by `#[path = "file.rt"]`.
    pub path: Option<String>,
    pub public: bool,
    pub pos: Pos,
}

/// `struct Name { field: Type, .. }`, laid out as `#[repr(C)]` or, with
/// `#[repr(C, packed)]`, without padding.
#[derive(Clone, Debug)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<FieldDef>,
    pub packed: bool,
    pub public: bool,
    pub pos: Pos,
}

#[derive(Clone, Debug)]
pub struct FieldDef {
    pub name: String,
    pub ty: FieldTy,
    pub pos: Pos,
    /// Declared `Pubkey`: 32 bytes the IDL calls an address.
    pub pubkey: bool,
}

/// What a struct field can hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldTy {
    /// An integer or a `bool`.
    Scalar(Type),
    /// `[u8; N]`; reading the field gives a `&[u8]` of length N over it.
    Bytes(u64),
    /// `[T; N]` of another integer type or `bool`, used by element:
    /// `s.f[i]`, `s.f[i] = v` and `s.f.len()`.
    Array(Type, u64),
    /// `[Pubkey; N]`: reading the field gives a `&[Pubkey]` over it.
    Keys(u64),
    /// `[S; N]` of a struct (`Type::Struct`), its size and alignment
    /// (filled in by `size_structs` once every struct is known): reading
    /// the field gives a `&[S]` (or `&mut [S]`) over it.
    Structs(Type, u64, u64, u64),
    /// A struct `S` held in place, its size and alignment: reading the
    /// field gives a `&S` (or `&mut S`) to it.
    Embed(Type, u64, u64),
    /// `List<T, N>`: a `u32` length, then (at `list_items`) room for N
    /// elements of an integer, `bool`, `Pubkey` (`Type::Bytes`) or struct
    /// type, with the element's size and alignment.
    List(Type, u64, u64, u64),
}

/// Where a `List`'s elements start: after its `u32` length, at the
/// element's alignment.
pub fn list_items(align: u64) -> u64 {
    if align > 4 { 8 } else { 4 }
}

impl FieldTy {
    pub fn size(self) -> u64 {
        match self {
            FieldTy::Scalar(Type::Bool) => 1,
            FieldTy::Scalar(t) => t.bits() as u64 / 8,
            FieldTy::Bytes(n) => n,
            FieldTy::Array(t, n) => FieldTy::Scalar(t).size() * n,
            FieldTy::Keys(n) => 32 * n,
            // Saturating, so a size past every limit stays past it.
            FieldTy::Structs(_, n, size, _) => size.saturating_mul(n),
            FieldTy::Embed(_, size, _) => size,
            FieldTy::List(_, n, size, align) => {
                let a = align.max(4);
                (list_items(align).saturating_add(n.saturating_mul(size))).div_ceil(a).saturating_mul(a)
            }
        }
    }

    /// The type of one element, for `[u8; N]` and `[T; N]`, and their length.
    pub fn element(self) -> Option<(Type, u64)> {
        match self {
            FieldTy::Bytes(n) => Some((Type::U8, n)),
            FieldTy::Array(t, n) => Some((t, n)),
            _ => None,
        }
    }

    /// Alignment as in `#[repr(C)]` on sBPF: a field's size, at most 8.
    pub fn align(self) -> u64 {
        match self {
            FieldTy::Bytes(_) => 1,
            FieldTy::Array(t, _) => FieldTy::Scalar(t).align(),
            FieldTy::Keys(_) => 1,
            FieldTy::Structs(_, _, _, align) | FieldTy::Embed(_, _, align) => align,
            FieldTy::List(_, _, _, align) => align.max(4),
            t => t.size().min(8),
        }
    }

    /// The type of the field's value, read through a reference that is
    /// `&mut` or not.
    pub fn value_in(self, mutable: bool) -> Type {
        match self {
            FieldTy::List(e, c, s, a) => Type::list(e, c, s, a, mutable),
            // What the struct holds in place can change when it can.
            FieldTy::Structs(..) | FieldTy::Embed(..) => self.value_type().with_mut(mutable),
            // A reference is as it was declared.
            ft => ft.value_type(),
        }
    }

    /// The struct this field holds in place (`[S; N]`, `S`, `List<S, N>`).
    pub fn held_struct(self) -> Option<&'static str> {
        match self {
            FieldTy::Structs(Type::Struct(s, _), ..) | FieldTy::Embed(Type::Struct(s, _), ..) | FieldTy::List(Type::Struct(s, _), ..) => Some(s),
            _ => None,
        }
    }

    /// The type as it's written, such as `List<u64, 8>` or `[Order; 4]`.
    pub fn written(self) -> String {
        let elem = |t: Type| match t {
            Type::Struct(s, _) => s.to_string(),
            Type::Bytes => "Pubkey".to_string(),
            t => t.name().to_string(),
        };
        match self {
            FieldTy::Scalar(t) => t.name().to_string(),
            FieldTy::Bytes(n) => format!("[u8; {n}]"),
            FieldTy::Array(t, n) => format!("[{}; {n}]", t.name()),
            FieldTy::Keys(n) => format!("[Pubkey; {n}]"),
            FieldTy::Structs(t, n, ..) => format!("[{}; {n}]", elem(t)),
            FieldTy::Embed(t, ..) => elem(t),
            FieldTy::List(t, n, ..) => format!("List<{}, {n}>", elem(t)),
        }
    }

    /// Whether this holds a struct in place that isn't sized yet.
    pub fn needs_size(self) -> bool {
        matches!(self, FieldTy::Structs(_, _, _, 0) | FieldTy::Embed(_, _, 0) | FieldTy::List(Type::Struct(..), _, _, 0))
    }

    /// The same field with the struct it holds in place sized as given.
    pub fn sized(self, size: u64, align: u64) -> FieldTy {
        match self {
            FieldTy::Structs(t, n, _, _) => FieldTy::Structs(t, n, size, align),
            FieldTy::Embed(t, _, _) => FieldTy::Embed(t, size, align),
            FieldTy::List(t @ Type::Struct(..), n, _, _) => FieldTy::List(t, n, size, align),
            other => other,
        }
    }

    /// The type of the field's value when read.
    pub fn value_type(self) -> Type {
        match self {
            FieldTy::Scalar(t) => t,
            FieldTy::Bytes(_) => Type::Bytes,
            FieldTy::Keys(_) => Type::slice(Type::Bytes),
            FieldTy::Structs(t, ..) => Type::slice(t),
            FieldTy::Embed(t, ..) => t,
            FieldTy::Array(..) | FieldTy::List(..) => Type::Unit,
        }
    }
}

/// Fills in the size and alignment of every struct that a struct holds in
/// place (`[S; N]`, `S`, `List<S, N>`), in an order where each is sized
/// before the structs that hold it. `strict`: a struct that isn't among
/// `items`, or that holds itself, is an error (else it waits for a later
/// pass, once modules are resolved).
pub fn size_structs(items: &mut [Item], strict: bool) -> Result<(), crate::error::Error> {
    use crate::error::Error;
    loop {
        let mut progress = false;
        let mut waiting = None;
        for i in 0..items.len() {
            let Item::Struct(s) = &items[i] else { continue };
            for k in 0..s.fields.len() {
                let Item::Struct(s) = &items[i] else { unreachable!() };
                let f = &s.fields[k];
                let Some(held) = f.ty.held_struct() else { continue };
                if !f.ty.needs_size() {
                    continue;
                }
                let found = items.iter().find_map(|it| match it {
                    Item::Struct(d) if d.name == held => Some(d),
                    _ => None,
                });
                let Some(d) = found else {
                    if strict {
                        return Err(Error::at(f.pos, format!("unknown struct `{held}`")));
                    }
                    continue;
                };
                if d.fields.iter().any(|g| g.ty.needs_size()) {
                    waiting = Some((f.pos, held.to_string(), s.name.clone()));
                    continue;
                }
                if d.fields.is_empty() {
                    return Err(Error::at(f.pos, format!("`{held}` has no fields, so `{}` can't hold it: its elements would have no size", s.name)));
                }
                if d.fields.iter().any(|g| matches!(g.ty, FieldTy::Scalar(Type::Struct(..)))) {
                    return Err(Error::at(f.pos, format!("`{held}` holds a reference, so it can't be held in place in `{}`", s.name))
                        .help("a struct held in place, or in an array or `List`, holds plain data: integers, `bool`s, arrays and other such structs"));
                }
                let l = d.layout();
                let align = if d.packed { 1 } else { d.fields.iter().map(|g| g.ty.align()).max().unwrap_or(1) };
                let fpos = f.pos;
                let Item::Struct(s) = &mut items[i] else { unreachable!() };
                let ty = s.fields[k].ty.sized(l.size, align);
                if matches!(ty, FieldTy::List(..)) && ty.size() > 10240 {
                    return Err(Error::at(fpos, "a `List` holds at most 10,240 bytes"));
                }
                s.fields[k].ty = ty;
                if !s.fields.iter().any(|g| g.ty.needs_size()) && s.layout().size > MAX_STRUCT {
                    return Err(Error::at(s.pos, format!("`{}` is more than 10 MiB, the most an account can hold", s.name)));
                }
                progress = true;
            }
        }
        if !progress {
            if let (Some((pos, held, holder)), true) = (waiting, strict) {
                let what = if holder == held { format!("`{held}` holds itself") } else { format!("`{holder}` and `{held}` hold each other") };
                return Err(Error::at(pos, format!("{what}, so it would have no end")).help("hold a reference, `&S`, instead"));
            }
            return Ok(());
        }
    }
}

/// The largest struct: 10 MiB, the most an account can hold. Sizes stay
/// far below `u64::MAX` (each step at most 10,240 elements of one).
pub const MAX_STRUCT: u64 = 10 * 1024 * 1024;

/// Where a struct's fields are, and its size.
#[derive(Clone, Debug)]
pub struct Layout {
    /// Each field: name, byte offset, type.
    pub fields: Vec<(String, u64, FieldTy)>,
    pub size: u64,
    /// The largest field alignment (1 when packed).
    pub align: u64,
}

impl StructDef {
    /// Fields in order, each at the next offset that is a multiple of its
    /// alignment (1 when packed); the size rounds up to the largest
    /// alignment.
    pub fn layout(&self) -> Layout {
        let mut fields = Vec::new();
        let (mut at, mut max_align) = (0u64, 1u64);
        for f in &self.fields {
            let align = if self.packed { 1 } else { f.ty.align() };
            at = at.div_ceil(align) * align;
            fields.push((f.name.clone(), at, f.ty));
            at = at.saturating_add(f.ty.size());
            max_align = max_align.max(align);
        }
        Layout { fields, size: at.div_ceil(max_align) * max_align, align: max_align }
    }
}

#[derive(Clone, Debug)]
pub struct FnDef {
    pub name: String,
    pub params: Vec<Param>,
    pub ret: Type,
    pub body: Block,
    /// Names of its outer attributes, such as `entrypoint` or `total`.
    pub attrs: Vec<String>,
    /// The text of its `requires` and `ensures` clauses, for the prover.
    pub contracts: Vec<String>,
    /// Marked `pub`: usable from outside its module.
    pub public: bool,
    pub pos: Pos,
    /// Its generic parameters, in order: a name, and whether it is a
    /// `const N: usize`. A generic function is a template: `mono` makes
    /// the functions the code generator sees, one for each set of
    /// arguments it is used with.
    pub generics: Vec<String>,
    pub consts: Vec<bool>,
    /// For an instance of a generic function: its template's name and the
    /// call that first used it.
    pub origin: Option<(String, Pos)>,
}

/// An explicit generic argument, `f::<u64, 4>`: a type, or a constant (a
/// number, `{ expression }`, or the name of a `const`).
#[derive(Clone, Debug)]
pub enum GenericArg {
    Type(Type),
    Const(Expr),
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: String,
    pub ty: Type,
    /// `mut name: T`: the function's own copy, which it can change.
    pub mutable: bool,
    /// As written, for an `#[instruction]` argument's layout.
    pub shape: ArgShape,
    pub pos: Pos,
}

#[derive(Clone, Debug)]
pub struct ConstDef {
    pub name: String,
    pub ty: Type,
    pub value: Expr,
    pub public: bool,
    pub pos: Pos,
}

#[derive(Clone, Debug)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    /// The value of the block: its last expression, if it has no `;`.
    pub tail: Option<Box<Expr>>,
    pub pos: Pos,
}

#[derive(Clone, Debug)]
pub enum Stmt {
    Let { name: String, mutable: bool, ty: Option<Type>, init: Expr, pos: Pos },
    Expr(Expr),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

impl BinOp {
    pub fn is_comparison(self) -> bool {
        matches!(self, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Not,
    Neg,
    /// `*r`: the struct value a reference points at.
    Deref,
    /// `&x` (`&mut x` when `true`): a reference to a struct value.
    Ref(bool),
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub pos: Pos,
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    Int(u128, Option<Type>),
    Bool(bool),
    Str(Vec<u8>),
    /// A name, or a path such as `sol::log`, as its segments.
    Path(Vec<String>),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// `place = value`, or `place op= value` with the operator.
    Assign(Box<Expr>, Option<BinOp>, Box<Expr>),
    Call(Vec<String>, Vec<Expr>),
    /// `f::<A, 4>(args)`: a generic function's call with its generic
    /// arguments written; `mono` turns it into a `Call` of the instance.
    Generic(Vec<String>, Vec<GenericArg>, Vec<Expr>),
    MethodCall(Box<Expr>, String, Vec<Expr>),
    /// `base.field`, for a reference to a struct.
    Field(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    /// `[a, b, c]`: an array value, which only a `let` can hold.
    Array(Vec<Expr>),
    /// `[value; n]`, `n` a constant expression.
    Repeat(Box<Expr>, Box<Expr>),
    /// `(a, b, ..)`: a tuple, of two or more elements.
    Tuple(Vec<Expr>),
    /// `S { a: x, b: y }`: a struct value, its name and each field given,
    /// in the order written.
    StructLit(String, Vec<(String, Expr)>),
    Cast(Box<Expr>, Type),
    If(Box<Expr>, Block, Option<Box<Expr>>),
    While(Box<Expr>, Block),
    Loop(Block),
    Block(Block),
    Break,
    Continue,
    Return(Option<Box<Expr>>),
}

/// Whether evaluating `e` has no effect but its value, and gives the same
/// value when evaluated again: a name, a literal, or a field of one.
fn settled(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Path(_) | ExprKind::Int(..) | ExprKind::Bool(_) => true,
        ExprKind::Field(base, _) => settled(base),
        _ => false,
    }
}

/// `place op= value` on an element or a field, as Rust runs it for
/// integers: `value` first, then the place's base, then its index, each
/// once. When any of them would be evaluated twice by `place = place op
/// value`, a block that puts each in a hidden local first, then does the
/// assignment on those locals. `type_of` gives an expression's type, if
/// known; `None` when no rewrite is needed.
pub fn compound_assign(place: &Expr, op: BinOp, value: &Expr, type_of: &dyn Fn(&Expr) -> Option<Type>) -> Option<Expr> {
    let pos = place.pos;
    let mut stmts = Vec::new();
    let hidden = |what: &str, e: &Expr, ty: Option<Type>, stmts: &mut Vec<Stmt>| -> Expr {
        let name = format!("__{what}{}_{}", pos.line, pos.col);
        stmts.push(Stmt::Let { name: name.clone(), mutable: false, ty, init: e.clone(), pos });
        Expr { kind: ExprKind::Path(vec![name]), pos: e.pos }
    };
    let elem = type_of(place);
    let mut value = value.clone();
    let mut place = place.clone();
    let (base, idx) = match &mut place.kind {
        ExprKind::Field(base, _) => (Some(base), None),
        ExprKind::Index(array, idx) => match &mut array.kind {
            ExprKind::Field(base, _) => (Some(base), Some(idx)),
            _ => (None, Some(idx)),
        },
        _ => return None,
    };
    if !settled(&value) {
        let shift = matches!(op, BinOp::Shl | BinOp::Shr);
        let ty = type_of(&value).or(if shift { Some(Type::U32) } else { elem });
        value = hidden("cv", &value, ty, &mut stmts);
    }
    if let Some(base) = base {
        if !settled(base) {
            let ty = type_of(base);
            **base = hidden("cb", base, ty, &mut stmts);
        }
    }
    if let Some(idx) = idx {
        if !settled(idx) {
            **idx = hidden("ci", idx, Some(Type::U64), &mut stmts);
        }
    }
    if stmts.is_empty() {
        return None;
    }
    let assign = Expr { kind: ExprKind::Assign(Box::new(place), Some(op), Box::new(value)), pos };
    stmts.push(Stmt::Expr(assign));
    Some(Expr { kind: ExprKind::Block(Block { stmts, tail: None, pos }), pos })
}
