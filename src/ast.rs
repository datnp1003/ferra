// Ferra AST — Phase 1. All nodes carry line/col for error messages.

use std::collections::HashMap;
use std::path::PathBuf;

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
    /// Trait implementations, recorded by the expansion pass (v1.1)
    /// when it turns `impl Trait for Type` into free functions
    /// named `__trait_{Trait}_{mangle}_{method}`. The later passes
    /// (type checker, borrow checker, IR) resolve trait method
    /// calls from this list plus the `Item::Trait` declarations
    /// kept in `items`. Empty for a freshly parsed program; carried
    /// over unchanged when `expand_program` re-runs (idempotent).
    pub trait_impls: Vec<TraitImpl>,
    /// v2.0 (package manager): internal (mangled) name ->
    /// qualified display name (`text_utils::ascii::double`).
    /// Diagnostics show the display name, never the mangled one.
    /// Empty in single-file mode.
    pub display_names: HashMap<String, String>,
    /// v2.0: normalized package name -> original package name
    /// (`text_utils` -> `text-utils`). Empty in single-file mode.
    pub package_names: HashMap<String, String>,
    /// v2.0: normalized package name -> normalized names of its
    /// direct dependencies. Empty in single-file mode.
    pub pkg_deps: HashMap<String, Vec<String>>,
    /// LSP (§6.3 of docs/design/LSP-FMT.md): internal (mangled) name ->
    /// defining file. In single-file mode the key is the bare
    /// item name; in project mode it is the mangled internal
    /// name (and, for `impl` methods, the generated free-function
    /// name `__method_...` / `__trait_...`). Filled by the
    /// module loader; empty for a freshly parsed program.
    pub item_files: HashMap<String, PathBuf>,
}

/// Where a top-level item came from, for `mod`/`pub` visibility.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemVis {
    /// Dotted module path ("" for the root file, "utils" for
    /// `mod utils;`, "utils::helpers" for a module inside it).
    pub module: String,
    /// True when the item was declared `pub`.
    pub public: bool,
    /// v2.0: normalized package name the item belongs to ("" in
    /// single-file mode and for compiler prelude items).
    pub package: String,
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
    /// The expansion pass (`expand.rs`) turns inherent impls into
    /// free functions and trait impls into `__trait_...` free
    /// functions (recording them in `Program::trait_impls`), so
    /// later passes never see this item.
    Impl {
        target: Type,
        trait_name: Option<String>,
        methods: Vec<FnItem>,
        line: usize,
    },
    /// `trait Name { fn sig; ... }` (Phase 8). Parsed, and kept by
    /// the expansion pass since v1.1: the type checker registers
    /// the method signatures, and trait method calls resolve
    /// against them (see `Program::trait_impls`).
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

/// One trait implementation, as recorded by the expansion pass
/// (v1.1): `impl Trait for Type { ... }` becomes free functions
/// named `__trait_{Trait}_{mangle(Type)}_{method}` (see
/// `trait_method_fn_name`), and this record is what the later
/// passes use to resolve a trait method call on a value of the
/// target type. `methods` lists the trait method names this impl
/// provides (all of the trait's methods, validated by expand).
#[derive(Debug, Clone, PartialEq)]
pub struct TraitImpl {
    pub trait_name: String,
    pub target: Type,
    pub methods: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnItem {
    pub name: String,
    /// v3.1.0: `unsafe fn` — the body is implicitly an `unsafe`
    /// block; calling it requires `unsafe` (see typecheck).
    pub is_unsafe: bool,
    /// Type parameters with their trait bounds
    /// (`fn id<T>(...)`, `fn show<T: Show>(x: T)`), empty for a
    /// plain fn (Phase 8 generics; v1.1 bounds).
    pub type_params: Vec<TypeParam>,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    pub body: Vec<Stmt>,
    pub line: usize,
    pub col: usize,
}

/// One generic type parameter and its trait bounds
/// (`T` in `fn f<T>`, `T: Show` in `fn f<T: Show>`,
/// `T: Show + Doubled` in `fn f<T: Show + Doubled>`). Bounds are
/// trait names; an empty list means unbounded (v1.1).
#[derive(Debug, Clone, PartialEq)]
pub struct TypeParam {
    pub name: String,
    pub bounds: Vec<String>,
}

impl TypeParam {
    pub fn unbounded(name: &str) -> Self {
        TypeParam {
            name: name.to_string(),
            bounds: Vec::new(),
        }
    }
}

/// The names of a `Vec<TypeParam>` list, for the places that only
/// need names (generic-fn inference, `check_type_params`).
pub fn type_param_names(params: &[TypeParam]) -> Vec<String> {
    params.iter().map(|tp| tp.name.clone()).collect()
}

/// How a method receives its `self`: by value, `&self`, `&mut self`.
/// (Shared by expand, typecheck, borrowck and IR — the trait
/// method's self kind decides whether a call moves, borrows, or
/// mutably borrows its receiver.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelfKind {
    ByValue,
    Ref,
    RefMut,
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
    /// Line/col of the `struct` keyword (LSP §6.2).
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumItem {
    pub name: String,
    pub variants: Vec<EnumVariant>,
    /// Line/col of the `enum` keyword (LSP §6.2).
    pub line: usize,
    pub col: usize,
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
    /// Line/col of the `const` keyword (LSP §6.2).
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    Unit,
    Named(String, Vec<Type>),
    Ref { mutable: bool, inner: Box<Type> },
    /// v3.1.0 raw pointer: `*const T` / `*mut T`.
    RawPtr { mutable: bool, inner: Box<Type> },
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
    /// v1.3 (channels, docs/design/V1.3.md §9 Q1): tuple destructuring
    /// `let (a, b) = expr;` — the documented fallback for moving
    /// two `Move` fields out of one tuple. Moving `t.0` marks the
    /// whole tuple moved in the borrow checker (and the IR drops
    /// the sibling field at the move site), so `let tx = ends.0;
    /// let rx = ends.1;` is a use-after-move error; destructuring
    /// binds every element at once instead. `mutable` applies to
    /// all names; `ty` is the whole tuple's annotation, if any.
    LetTuple {
        names: Vec<String>,
        mutable: bool,
        ty: Option<Type>,
        value: Expr,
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
    /// v3.1.0: `unsafe { ... }` block. Parsed distinctly from a plain
    /// block so the checker / borrow checker / IR know the region
    /// is unsafe (raw-pointer deref, volatile, `asm!` are allowed
    /// inside it only).
    UnsafeBlock(Vec<Stmt>),
    /// v3.1.0: `&raw const place` / `&raw mut place` — address of a
    /// place as a raw pointer, without creating a borrow.
    RawAddr { mutable: bool, place: Box<Expr> },
    /// v3.1.0: `asm!(template, operands..., options(...))`.
    Asm {
        template: String,
        operands: Vec<AsmOperand>,
        options: Vec<String>,
        line: usize,
        col: usize,
    },
    Range {
        start: Box<Expr>,
        end: Box<Expr>,
        inclusive: bool,
    },
}

/// v3.1.0: one `asm!` operand.
#[derive(Debug, Clone, PartialEq)]
pub enum AsmOperand {
    /// `in(reg) expr` / `in("rax") expr`; `reg` is None for `reg`.
    In { reg: Option<String>, expr: Box<Expr> },
    /// `out(reg) place` / `out("rax") place`.
    Out { reg: Option<String>, place: Box<Expr> },
    /// `inout(reg) place`.
    InOut { reg: Option<String>, place: Box<Expr> },
    /// `const(expr)` — compile-time integer constant.
    Const(Box<Expr>),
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
        Type::RawPtr { mutable, inner } => {
            if *mutable {
                format!("*mut {}", type_to_string(inner))
            } else {
                format!("*const {}", type_to_string(inner))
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
        Type::RawPtr { mutable, inner } => {
            if *mutable {
                format!("rawmut_{}", type_mangle(inner))
            } else {
                format!("rawconst_{}", type_mangle(inner))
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

/// The internal free-function name for a trait method `method` of
/// trait `Trait` implemented for `target` (v1.1). Unlike inherent
/// methods, trait methods are NOT rewritten syntactically by the
/// expansion pass: the receiver type decides which trait's method a
/// call resolves to, so the name carries the trait and the target
/// type, and the type checker / borrow checker / IR resolve the
/// call from the `Program::trait_impls` record.
pub fn trait_method_fn_name(trait_name: &str, target: &Type, method: &str) -> String {
    format!(
        "__trait_{}_{}_{}",
        trait_name,
        type_mangle(target),
        method
    )
}

/// Is this type the `Self` placeholder of a trait declaration?
/// The parser writes `self` / `&self` / `&mut self` in a `trait`
/// method as the placeholder type `__Self`, and a user-written
/// `Self` in a signature (e.g. `fn add(self, other: Self) -> Self`)
/// parses as `Named("Self")`; both mean "the implementing type".
pub fn is_self_ty(t: &Type) -> bool {
    matches!(t, Type::Named(name, args) if args.is_empty() && (name == "Self" || name == "__Self"))
}

/// Substitute the implementing type for `Self` throughout a type
/// (v1.1): the `Self` in a trait method's signature becomes the
/// `impl Trait for Type` target, or a type parameter `T` when the
/// call is checked inside a generic function bounded by the trait.
pub fn subst_self_ty(t: &Type, target: &Type) -> Type {
    if is_self_ty(t) {
        return target.clone();
    }
    match t {
        Type::Named(name, args) => Type::Named(
            name.clone(),
            args.iter().map(|a| subst_self_ty(a, target)).collect(),
        ),
        Type::Ref { mutable, inner } => Type::Ref {
            mutable: *mutable,
            inner: Box::new(subst_self_ty(inner, target)),
        },
        Type::RawPtr { mutable, inner } => Type::RawPtr {
            mutable: *mutable,
            inner: Box::new(subst_self_ty(inner, target)),
        },
        Type::Array { inner, size } => Type::Array {
            inner: Box::new(subst_self_ty(inner, target)),
            size: *size,
        },
        Type::Slice(inner) => Type::Slice(Box::new(subst_self_ty(inner, target))),
        Type::Tuple(tys) => {
            Type::Tuple(tys.iter().map(|t| subst_self_ty(t, target)).collect())
        }
        Type::Unit => Type::Unit,
    }
}

/// The self kind of a method parameter type: `Self` (by value),
/// `&Self` or `&mut Self`. Used by the type checker, borrow
/// checker and IR to decide how a trait method call treats its
/// receiver. Returns `None` when the type is not a self form at
/// all (a plain parameter type, never a `self` parameter).
pub fn self_kind_of(t: &Type) -> Option<SelfKind> {
    match t {
        t if is_self_ty(t) => Some(SelfKind::ByValue),
        Type::Ref { mutable, inner } if is_self_ty(inner) => {
            if *mutable {
                Some(SelfKind::RefMut)
            } else {
                Some(SelfKind::Ref)
            }
        }
        _ => None,
    }
}
