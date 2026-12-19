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
    Bool,
    Unit,
    /// `&str`: a pointer and a length.
    Str,
    /// `&[u8]`: a pointer and a length.
    Bytes,
}

impl Type {
    /// How many 64-bit words a value of this type takes.
    pub fn words(self) -> usize {
        match self {
            Type::Unit => 0,
            Type::Str | Type::Bytes | Type::U128 => 2,
            _ => 1,
        }
    }

    pub fn is_int(self) -> bool {
        matches!(self, Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::U128)
    }

    /// The width of an integer type in bits.
    pub fn bits(self) -> u32 {
        match self {
            Type::U8 => 8,
            Type::U16 => 16,
            Type::U32 => 32,
            Type::U128 => 128,
            _ => 64,
        }
    }

    pub fn max(self) -> u128 {
        match self {
            Type::U8 => u8::MAX as u128,
            Type::U16 => u16::MAX as u128,
            Type::U32 => u32::MAX as u128,
            Type::U128 => u128::MAX,
            Type::Bool => 1,
            _ => u64::MAX as u128,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Type::U8 => "u8",
            Type::U16 => "u16",
            Type::U32 => "u32",
            Type::U64 => "u64",
            Type::U128 => "u128",
            Type::Bool => "bool",
            Type::Unit => "()",
            Type::Str => "&str",
            Type::Bytes => "&[u8]",
        }
    }

    /// `u8::MAX`, `u64::MIN` and so on: the value and the type.
    pub fn assoc_const(path: &[String]) -> Option<(u128, Type)> {
        let [ty, name] = path else { return None };
        let ty = Type::from_name(ty).filter(|t| t.is_int())?;
        match name.as_str() {
            "MAX" => Some((ty.max(), ty)),
            "MIN" => Some((0, ty)),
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
            "bool" => Type::Bool,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Program {
    pub items: Vec<Item>,
}

#[derive(Clone, Debug)]
pub enum Item {
    Fn(FnDef),
    Const(ConstDef),
    /// `use a::b;` or `use a::{b, c};`, as one path per name, with `*` for a glob.
    Use(Vec<Vec<String>>, Pos),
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
    Index(Box<Expr>, Box<Expr>),
    Cast(Box<Expr>, Type),
    If(Box<Expr>, Block, Option<Box<Expr>>),
    While(Box<Expr>, Block),
    Loop(Block),
    Block(Block),
    Break,
    Continue,
    Return(Option<Box<Expr>>),
}
