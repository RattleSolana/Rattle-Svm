//! The syntax tree of the Rattle subset that rattle-svm compiles.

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
}

impl Type {
    /// How many 64-bit words a value of this type takes.
    pub fn words(self) -> usize {
        match self {
            Type::Unit => 0,
            Type::Str | Type::Bytes | Type::U128 | Type::I128 => 2,
            Type::Tuple(ts) => ts.iter().map(|t| t.words()).sum(),
            _ => 1,
        }
    }

    /// A tuple of these types.
    pub fn tuple(types: Vec<Type>) -> Type {
        Type::Tuple(Box::leak(types.into_boxed_slice()))
    }

    /// For a tuple, element `i`'s type and the word it starts at.
    pub fn element(self, i: usize) -> Option<(Type, usize)> {
        let Type::Tuple(ts) = self else { return None };
        let t = *ts.get(i)?;
        Some((t, ts[..i].iter().map(|t| t.words()).sum()))
    }

    /// A reference to a struct, `&mut` or not, by its struct's name.
    pub fn struct_ref(name: &str, mutable: bool) -> Type {
        Type::Struct(Box::leak(name.to_string().into_boxed_str()), mutable)
    }

    /// Whether a value of type `got` can go where a `self` is expected:
    /// the same type, or a `&mut S` where a `&S` is expected.
    pub fn accepts(self, got: Type) -> bool {
        self == got || matches!((self, got), (Type::Struct(a, false), Type::Struct(b, true)) if a == b)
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
            Type::Tuple(ts) => Box::leak(format!("({})", ts.iter().map(|t| t.name()).collect::<Vec<_>>().join(", ")).into_boxed_str()),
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
}

impl FieldTy {
    pub fn size(self) -> u64 {
        match self {
            FieldTy::Scalar(Type::Bool) => 1,
            FieldTy::Scalar(t) => t.bits() as u64 / 8,
            FieldTy::Bytes(n) => n,
            FieldTy::Array(t, n) => FieldTy::Scalar(t).size() * n,
        }
    }

    /// The type of one element, for `[u8; N]` and `[T; N]`, and their length.
    pub fn element(self) -> Option<(Type, u64)> {
        match self {
            FieldTy::Bytes(n) => Some((Type::U8, n)),
            FieldTy::Array(t, n) => Some((t, n)),
            FieldTy::Scalar(_) => None,
        }
    }

    /// Alignment as in `#[repr(C)]` on sBPF: a field's size, at most 8.
    pub fn align(self) -> u64 {
        match self {
            FieldTy::Bytes(_) => 1,
            FieldTy::Array(t, _) => FieldTy::Scalar(t).align(),
            t => t.size().min(8),
        }
    }

    /// The type of the field's value when read.
    pub fn value_type(self) -> Type {
        match self {
            FieldTy::Scalar(t) => t,
            FieldTy::Bytes(_) => Type::Bytes,
            FieldTy::Array(..) => Type::Unit,
        }
    }
}

/// Where a struct's fields are, and its size.
#[derive(Clone, Debug)]
pub struct Layout {
    /// Each field: name, byte offset, type.
    pub fields: Vec<(String, u64, FieldTy)>,
    pub size: u64,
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
            at += f.ty.size();
            max_align = max_align.max(align);
        }
        Layout { fields, size: at.div_ceil(max_align) * max_align }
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
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: String,
    pub ty: Type,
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
    Cast(Box<Expr>, Type),
    If(Box<Expr>, Block, Option<Box<Expr>>),
    While(Box<Expr>, Block),
    Loop(Block),
    Block(Block),
    Break,
    Continue,
    Return(Option<Box<Expr>>),
}
