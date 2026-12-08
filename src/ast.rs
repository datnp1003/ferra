// Ferra AST — Phase 1. All nodes carry line/col for error messages.

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub items: Vec<Item>,
    /// Visibility of each top-level item, by name: which module
    /// defined it ("" for the root file) and whether it is `pub`.
    /// The parser fills this with module "" for a single file; the
    /// module loader (Phase 7) rewrites the module name for items
    /// loaded from another file. The type checker enforces it: a
    /// non-`pub` item is visible only inside its own module.
    pub visibility: HashMap<String, ItemVis>,
}

/// Where a top-level item came from, for `mod`/`pub` visibility.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemVis {
    /// Dotted module path ("" for the root file, "utils" for
    /// `mod utils;`, "utils::helpers" for a module inside it).
    pub module: String,
    /// True when the item was declared `pub`.
    pub public: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Fn(FnItem),
    Struct(StructItem),
    Enum(EnumItem),
    Const(ConstItem),
    /// `mod foo;` — resolved by the module loader (Phase 7) before
    /// typechecking; it never reaches the later passes.
    Mod { name: String, line: usize },
    /// `impl Type { ... }` / `impl Trait for Type { ... }` (Phase 8).
    /// The expansion pass (`expand.rs`) turns inherent impls on
    /// supported types into free functions and rejects trait impls
    /// before typechecking, so later passes never see this item.
    Impl {
        target: Type,
        trait_name: Option<String>,
        methods: Vec<FnItem>,
        line: usize,
    },
    /// `trait Name { fn sig; ... }` (Phase 8). Parsed, then dropped
    /// by the expansion pass: traits have no effect in v1.0.
    Trait {
        name: String,
        methods: Vec<TraitMethod>,
        line: usize,
    },
}

/// One method signature inside a `trait` declaration (no body in v1.0).
#[derive(Debug, Clone, PartialEq)]
pub struct TraitMethod {
    pub name: String,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnItem {
    pub name: String,
    /// Type parameter names (`fn id<T>(...)`), empty for a plain fn
    /// (Phase 8 generics).
    pub type_params: Vec<String>,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    pub body: Vec<Stmt>,
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    pub ty: Type,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StructItem {
    pub name: String,
    /// Type parameter names (`struct Box2<T> { ... }`), empty for a
    /// plain struct (Phase 8). Generic structs are parsed but not
    /// usable in v1.0 (struct codegen is unsupported).
    pub type_params: Vec<String>,
    pub fields: Vec<(String, Type)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumItem {
    pub name: String,
    pub variants: Vec<EnumVariant>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumVariant {
    pub name: String,
    pub fields: Vec<Type>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConstItem {
    pub name: String,
    pub ty: Option<Type>,
    pub value: Expr,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    Unit,
    Named(String, Vec<Type>),
    Ref { mutable: bool, inner: Box<Type> },
    Array { inner: Box<Type>, size: Option<usize> },
    Slice(Box<Type>),
    Tuple(Vec<Type>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Let {
        name: String,
        mutable: bool,
        ty: Option<Type>,
        value: Option<Expr>,
        line: usize,
    },
    Return(Option<Expr>, usize), // (expr, line)
    Break,
    Continue,
    Expr(Expr, bool, usize), // (expr, has_semicolon, line)
    Assign {
        target: Box<Expr>,
        op: AssignOp,
        value: Expr,
        line: usize,
    },
}

/// Assignment operator. Compound assignment (`+=` etc.) is kept explicit
/// here; later stages desugar it to a binary op + plain assignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    ModAssign,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Int(String),
    Float(String),
    Str(String),
    Char(char),
    Bool(bool),
    Ident(String),
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Unary {
        op: UnOp,
        expr: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<Expr>,
    },
    Index {
        base: Box<Expr>,
        index: Box<Expr>,
    },
    /// Struct literal: `Point { x: 1, y: 2 }`. Added in Phase 2: without
    /// it a struct value could not be constructed at all.
    Struct {
        name: String,
        fields: Vec<(String, Expr)>,
    },
    Field {
        base: Box<Expr>,
        name: String,
    },
    If {
        cond: Box<Expr>,
        then_branch: Vec<Stmt>,
        else_branch: Option<Box<Expr>>,
    },
    Block(Vec<Stmt>),
    Loop(Vec<Stmt>),
    While {
        cond: Box<Expr>,
        body: Vec<Stmt>,
    },
    For {
        var: String,
        iter: Box<Expr>,
        body: Vec<Stmt>,
    },
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    Array(Vec<Expr>),
    Tuple(Vec<Expr>),
    /// Explicit numeric cast: `x as i64`. Phase 1 parsed this but dropped
    /// the target type; Phase 2 keeps it so the checker can validate it.
    Cast {
        expr: Box<Expr>,
        ty: Type,
    },
    /// `?` error propagation: `read_num("42")?`. Phase 1 consumed the `?`
    /// with no node; Phase 2 keeps it so the checker can unwrap Result/Option.
    Try(Box<Expr>),
    Range {
        start: Box<Expr>,
        end: Box<Expr>,
        inclusive: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub body: Expr,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Pattern {
    Wildcard,
    Ident(String),
    Int(String),
    Bool(bool),
    Tuple(Vec<Pattern>),
    EnumVariant { name: String, args: Vec<Pattern> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
    Deref,
    Ref,
    RefMut,
}

// ---------- Phase 8 helpers ----------

/// A short, human-readable rendering of an AST type, for error
/// messages (there is no `Display` for `Type` elsewhere).
pub fn type_to_string(t: &Type) -> String {
    match t {
        Type::Unit => "()".to_string(),
        Type::Named(name, args) => {
            if args.is_empty() {
                name.clone()
            } else {
                let parts: Vec<String> = args.iter().map(type_to_string).collect();
                format!("{name}<{}>", parts.join(", "))
            }
        }
        Type::Ref { mutable, inner } => {
            if *mutable {
                format!("&mut {}", type_to_string(inner))
            } else {
                format!("&{}", type_to_string(inner))
            }
        }
        Type::Array { inner, size } => match size {
            Some(n) => format!("[{}; {n}]", type_to_string(inner)),
            None => format!("[{}]", type_to_string(inner)),
        },
        Type::Slice(inner) => format!("[{}]", type_to_string(inner)),
        Type::Tuple(tys) => {
            let parts: Vec<String> = tys.iter().map(type_to_string).collect();
            format!("({})", parts.join(", "))
        }
    }
}

/// A mangled, identifier-safe rendering of a type, for generated
/// function names (`__method_i32_double`, `__mono_id_i32`).
pub fn type_mangle(t: &Type) -> String {
    match t {
        Type::Unit => "unit".to_string(),
        Type::Named(name, args) => {
            let mut s = name.clone();
            for a in args {
                s.push('_');
                s.push_str(&type_mangle(a));
            }
            s
        }
        Type::Ref { mutable, inner } => {
            if *mutable {
                format!("refmut_{}", type_mangle(inner))
            } else {
                format!("ref_{}", type_mangle(inner))
            }
        }
        Type::Array { inner, size } => match size {
            Some(n) => format!("array_{}_{n}", type_mangle(inner)),
            None => format!("array_{}", type_mangle(inner)),
        },
        Type::Slice(inner) => format!("slice_{}", type_mangle(inner)),
        Type::Tuple(tys) => {
            let parts: Vec<String> = tys.iter().map(type_mangle).collect();
            format!("tuple_{}", parts.join("_"))
        }
    }
}

/// The internal free-function name for a method `method` on `target`.
/// Method names must be unique across all `impl` blocks in v1.0, so
/// the receiver type is only part of the generated name, never needed
/// to resolve a call.
pub fn method_fn_name(target: &Type, method: &str) -> String {
    format!("__method_{}_{}", type_mangle(target), method)
}
