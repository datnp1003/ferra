// Ferra AST — Phase 1. All nodes carry line/col for error messages.

use std::collections::HashMap;
use std::path::PathBuf;

/// v4.5: internal name prefix for `#[test]` functions
/// (docs/design/V4.5.md §9.1). The parser renames a test `f` to
/// `__ferra_test__f`; the loader drops such items in normal
/// loads, and `ferra test` discovers them by this prefix. The
/// prefix is reserved: user functions may not use it.
pub const TEST_FN_PREFIX: &str = "__ferra_test__";

/// True when `name` is the internal name of a `#[test]` fn
/// (possibly package-mangled: `__ferra__pkg____ferra_test__f`).
pub fn is_test_fn_name(name: &str) -> bool {
    name.starts_with(TEST_FN_PREFIX)
        || name.contains(&format!("__{TEST_FN_PREFIX}"))
        || name.contains(&format!("::{TEST_FN_PREFIX}"))
}

/// The source name of a test fn internal/display name: strips
/// the `__ferra_test__` marker wherever it sits (bare,
/// package-mangled `__ferra__pkg____ferra_test__f`, or display
/// `pkg::__ferra_test__f`).
pub fn strip_test_prefix(name: &str) -> String {
    if let Some(rest) = name.strip_prefix(TEST_FN_PREFIX) {
        return rest.to_string();
    }
    name.replace(&format!("::{TEST_FN_PREFIX}"), "::")
        .replace(&format!("__{TEST_FN_PREFIX}"), "")
}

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
    /// v4.0: async functions, recorded by the expansion pass when
    /// it renames an `async fn f` body to `__async_body_f`. Each
    /// entry is the user-visible signature (name, parameters,
    /// return type): a call to `f(...)` returns `Future<T>` and
    /// the type checker / borrow checker / IR resolve it from here.
    /// Empty for a freshly parsed program.
    pub async_fns: Vec<AsyncFn>,
    /// v4.0: `impl Trait` return types resolved by the type
    /// checker: function name -> concrete AST type the function
    /// returns. Filled by `check_program` from the check info
    /// (the checker itself only returns `CheckInfo`); the IR
    /// lowering reads it to lower `impl Trait` calls. Empty when
    /// no function returns `impl Trait`.
    pub impl_trait_concrete: HashMap<String, Type>,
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
    /// v4.3.1: normalized package name -> normalized names of its
    /// optional dependencies that are NOT enabled in this build
    /// (docs/design/V4.3.1.md §3.3), so referencing one gets a
    /// specific diagnostic. Empty in single-file mode.
    pub pkg_disabled_deps: HashMap<String, Vec<String>>,
    /// LSP (§6.3 of docs/design/LSP-FMT.md): internal (mangled) name ->
    /// defining file. In single-file mode the key is the bare
    /// item name; in project mode it is the mangled internal
    /// name (and, for `impl` methods, the generated free-function
    /// name `__method_...` / `__trait_...`). Filled by the
    /// module loader; empty for a freshly parsed program.
    pub item_files: HashMap<String, PathBuf>,
    /// v4.3.1: `#[cfg(...)]` predicates, parallel to `items`
    /// (docs/design/V4.3.1.md §5). Each entry is `""` for an
    /// ungated item, or `<pub-flag><encoded-predicate>` where
    /// pub-flag is `'1'`/`'0'` and the predicate is the canonical
    /// encoding (`feature=NAME`, `not(...)`, `all(...)`,
    /// `any(...)`) the parser produced. The module loader filters
    /// items by this table before merging, so every later pass
    /// sees a cfg-free program; a freshly parsed program carries
    /// the table, a loaded/expanded one carries it empty or
    /// all-`""`.
    pub item_cfgs: Vec<String>,
    /// v4.11: closure literals resolved by the type checker
    /// (docs/design/V4.11.md §4): signature + captures + body per
    /// closure id (ids assigned by the expansion pass). Filled by
    /// `check_program` from the check info, like
    /// `impl_trait_concrete`; empty for a freshly parsed program.
    pub closures: Vec<ClosureInfo>,
}

/// v4.11: one closure literal as resolved by the type checker:
/// the concrete parameter/return types, the captured locals
/// (name + type, in environment-slot order) and the body. IR
/// lowering synthesizes `__closure_<id>` + `__closure_<id>_drop`
/// from this record; the borrow checker reads the capture list.
#[derive(Debug, Clone, PartialEq)]
pub struct ClosureInfo {
    pub id: usize,
    /// (name, type, mutable) per parameter.
    pub params: Vec<(String, Type, bool)>,
    pub ret: Type,
    /// (name, type) per captured local, in slot order.
    pub captures: Vec<(String, Type)>,
    pub body: Expr,
    pub line: usize,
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
        /// v4.0: associated-type definitions (`type Name = T;`) in
        /// an `impl Trait for Type` block. Empty for inherent impls.
        assoc_types: Vec<(String, Type)>,
        /// v4.0: associated-constant definitions
        /// (`const NAME: i32 = 5;`) in an `impl Trait for Type`
        /// block: (name, type, value expression). The value must be
        /// an integer literal; expand evaluates it to an `i64` for
        /// `TraitImpl::assoc_consts`. Empty for inherent impls.
        assoc_consts: Vec<(String, Type, Expr)>,
        line: usize,
    },
    /// `trait Name { fn sig; ... }` (Phase 8). Parsed, and kept by
    /// the expansion pass since v1.1: the type checker registers
    /// the method signatures, and trait method calls resolve
    /// against them (see `Program::trait_impls`).
    Trait {
        name: String,
        methods: Vec<TraitMethod>,
        /// v4.0: associated-type declarations (`type Name;`).
        assoc_types: Vec<String>,
        /// v4.0: associated-constant declarations
        /// (`const NAME: Type;`).
        assoc_consts: Vec<(String, Type)>,
        line: usize,
    },
}

/// v4.0: one async function, as recorded by the expansion pass
/// when it renames `async fn f` to `__async_body_f` (see
/// `Program::async_fns`). The type checker resolves calls to `f`
/// from this record (the call returns `Future<T>`); the IR
/// lowering synthesizes the `__async_tramp_f` trampoline from it.
#[derive(Debug, Clone, PartialEq)]
pub struct AsyncFn {
    pub name: String,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    pub line: usize,
}

/// One method signature inside a `trait` declaration (no body in v1.0).
#[derive(Debug, Clone, PartialEq)]
pub struct TraitMethod {
    pub name: String,
    /// v4.0: the method's own type parameters
    /// (`fn m<T>(&self, x: T) -> T` — generic trait methods).
    /// Empty for a plain method.
    pub type_params: Vec<TypeParam>,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    /// v4.0: a default method body (`fn m(...) { ... }` in the
    /// trait declaration). `None` means the method is signature-only
    /// and every impl must provide it.
    pub body: Option<Vec<Stmt>>,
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
    /// v4.0: associated-type definitions of this impl
    /// (`type Name = Concrete;`), in declaration order.
    pub assoc_types: Vec<(String, Type)>,
    /// v4.0: associated-constant definitions of this impl
    /// (`const NAME: i32 = value;`), in declaration order.
    /// The value is the evaluated integer literal.
    pub assoc_consts: Vec<(String, i64)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnItem {
    pub name: String,
    /// v3.1.0: `unsafe fn` — the body is implicitly an `unsafe`
    /// block; calling it requires `unsafe` (see typecheck).
    pub is_unsafe: bool,
    /// v4.0: `async fn` — the call returns a `Future<T>` instead
    /// of running the body (see docs/design/V4.0.md §1). The
    /// expansion pass renames the body to `__async_body_{name}`
    /// and records the signature in `Program::async_fns`.
    pub is_async: bool,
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
    /// v4.0: `dyn Trait` — a trait object (docs/design/V4.0.md
    /// §2). The string is the trait's name.
    Dyn(String),
    /// v4.0: `impl Trait` — an opaque return type
    /// (docs/design/V4.0.md §8.5). Only valid as a function's
    /// return type. The string is the trait's name.
    ImplTrait(String),
    /// v4.11: `fn(T, U) -> R` — a closure/function value type
    /// (docs/design/V4.11.md §2.2). Single slot (an environment
    /// box pointer); every closure and bare fn with this
    /// signature has this type.
    Fn { params: Vec<Type>, ret: Box<Type> },
}

/// v4.11: one closure parameter (`|x|`, `|mut x: i64|`, `|_|`).
/// The type annotation is optional when the use site determines
/// it (docs/design/V4.11.md §2.2).
#[derive(Debug, Clone, PartialEq)]
pub struct ClosureParam {
    pub name: String,
    pub mutable: bool,
    pub ty: Option<Type>,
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
    /// v4.0: `.await` on a `Future<T>` — waits for the task and
    /// yields its `T`. Only valid inside an `async fn` body
    /// (docs/design/V4.0.md §1); `std::future::block_on` is the
    /// sync entry point. Parsed from the `.await` postfix.
    Await(Box<Expr>),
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
    /// v4.11: a closure literal `|x| x + k` / `|x: i64| -> i64 { .. }`
    /// (docs/design/V4.11.md §1). `id` is 0 as parsed; the
    /// expansion pass assigns a program-unique id (the generated
    /// function is `__closure_<id>`). `body` is the body
    /// expression, or `Expr::Block` for a block body.
    Closure {
        id: usize,
        params: Vec<ClosureParam>,
        ret: Option<Type>,
        body: Box<Expr>,
        line: usize,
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
        Type::Dyn(name) => format!("dyn {name}"),
        Type::ImplTrait(name) => format!("impl {name}"),
        Type::Fn { params, ret } => {
            let parts: Vec<String> = params.iter().map(type_to_string).collect();
            if **ret == Type::Unit {
                format!("fn({})", parts.join(", "))
            } else {
                format!("fn({}) -> {}", parts.join(", "), type_to_string(ret))
            }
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
        // v4.0: `dyn Trait` / `impl Trait` mangle to their trait
        // name — they never appear in a generated function name
        // (a `dyn` value dispatches through a vtable; an `impl
        // Trait` return erases to its concrete type), but the
        // mangle must be total for the passes that call it.
        Type::Dyn(name) => format!("dyn_{name}"),
        Type::ImplTrait(name) => format!("impl_{name}"),
        // v4.11: `fn(T) -> R` mangles from its signature.
        Type::Fn { params, ret } => {
            let parts: Vec<String> = params.iter().map(type_mangle).collect();
            format!("fn_{}_to_{}", parts.join("_"), type_mangle(ret))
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
        // v4.0: `dyn Trait` / `impl Trait` never mention `Self`.
        Type::Dyn(_) | Type::ImplTrait(_) => t.clone(),
        Type::Fn { params, ret } => Type::Fn {
            params: params.iter().map(|t| subst_self_ty(t, target)).collect(),
            ret: Box::new(subst_self_ty(ret, target)),
        },
    }
}

/// v4.0: split an associated-type projection `A::B` (parsed as one
/// `Named("A::B")` by `parse_path`) into its (`A`, `B`) halves.
/// Returns `None` for any other type shape.
pub fn split_assoc_ty(t: &Type) -> Option<(&str, &str)> {
    match t {
        Type::Named(name, args) if args.is_empty() => {
            let mut parts = name.splitn(2, "::");
            match (parts.next(), parts.next()) {
                (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => Some((a, b)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// v4.0: does this type mention `Self` anywhere (not just as a
/// bare `Self` — also inside `Vec<Self>`, `Option<Self>`,
/// `&Self`, ...)? Used by the object-safety check (§2.3 rule 3):
/// a trait method whose signature mentions `Self` outside the
/// receiver is not object-safe.
pub fn type_mentions_self(t: &Type) -> bool {
    if is_self_ty(t) {
        return true;
    }
    match t {
        Type::Named(_, args) => args.iter().any(type_mentions_self),
        Type::Ref { inner, .. } | Type::RawPtr { inner, .. } => {
            type_mentions_self(inner)
        }
        Type::Array { inner, .. } | Type::Slice(inner) => type_mentions_self(inner),
        Type::Tuple(tys) => tys.iter().any(type_mentions_self),
        Type::Unit => false,
        Type::Dyn(_) | Type::ImplTrait(_) => false,
        Type::Fn { params, ret } => {
            params.iter().any(type_mentions_self) || type_mentions_self(ret)
        }
    }
}

/// v4.11: does this type mention the bare type name `name`
/// anywhere (a type parameter, typically)? Used to tell a
/// concrete field type from one that still needs substitution.
pub fn type_mentions_name(t: &Type, name: &str) -> bool {
    match t {
        Type::Named(n, args) => {
            (args.is_empty() && n == name)
                || args.iter().any(|a| type_mentions_name(a, name))
        }
        Type::Ref { inner, .. } | Type::RawPtr { inner, .. } => {
            type_mentions_name(inner, name)
        }
        Type::Array { inner, .. } | Type::Slice(inner) => {
            type_mentions_name(inner, name)
        }
        Type::Tuple(tys) => {
            tys.iter().any(|t| type_mentions_name(t, name))
        }
        Type::Unit => false,
        Type::Dyn(_) | Type::ImplTrait(_) => false,
        Type::Fn { params, ret } => {
            params.iter().any(|p| type_mentions_name(p, name))
                || type_mentions_name(ret, name)
        }
    }
}

/// v4.0: does this type mention an associated-type projection
/// (`Self::Item`, `T::Item`, `Counter::Item` — any `A::B` name)?
/// Used by the object-safety check (§2.3 rule 4).
pub fn type_mentions_assoc(t: &Type) -> bool {
    if split_assoc_ty(t).is_some() {
        return true;
    }
    match t {
        Type::Named(_, args) => args.iter().any(type_mentions_assoc),
        Type::Ref { inner, .. } | Type::RawPtr { inner, .. } => {
            type_mentions_assoc(inner)
        }
        Type::Array { inner, .. } | Type::Slice(inner) => type_mentions_assoc(inner),
        Type::Tuple(tys) => tys.iter().any(type_mentions_assoc),
        Type::Unit => false,
        Type::Dyn(_) | Type::ImplTrait(_) => false,
        Type::Fn { params, ret } => {
            params.iter().any(type_mentions_assoc) || type_mentions_assoc(ret)
        }
    }
}

/// v4.0: the trait name when this type is (or contains) an
/// `impl Trait` type, or `None`. `impl Trait` is only allowed as
/// a function return type (§8.5.1).
pub fn type_contains_impl_trait(t: &Type) -> Option<String> {
    match t {
        Type::ImplTrait(name) => Some(name.clone()),
        Type::Named(_, args) => args.iter().find_map(type_contains_impl_trait),
        Type::Ref { inner, .. } | Type::RawPtr { inner, .. } => {
            type_contains_impl_trait(inner)
        }
        Type::Array { inner, .. } | Type::Slice(inner) => type_contains_impl_trait(inner),
        Type::Tuple(tys) => tys.iter().find_map(type_contains_impl_trait),
        Type::Unit | Type::Dyn(_) => None,
        Type::Fn { params, ret } => params
            .iter()
            .find_map(type_contains_impl_trait)
            .or_else(|| type_contains_impl_trait(ret)),
    }
}

/// v4.0: substitute associated-type projections for `Self`
/// (`Self::Item`) with the impl's definitions: `defs` maps the
/// associated-type name to its concrete type. Projections of any
/// other base are left alone.
pub fn subst_self_assoc_ty(t: &Type, defs: &[(String, Type)]) -> Type {
    match t {
        Type::Named(_, _) => {
            if let Some((base, name)) = split_assoc_ty(t) {
                if base == "Self" {
                    if let Some((_, def)) = defs.iter().find(|(n, _)| n == name) {
                        return def.clone();
                    }
                }
            }
            match t {
                Type::Named(name, args) => Type::Named(
                    name.clone(),
                    args.iter().map(|a| subst_self_assoc_ty(a, defs)).collect(),
                ),
                _ => unreachable!(),
            }
        }
        Type::Ref { mutable, inner } => Type::Ref {
            mutable: *mutable,
            inner: Box::new(subst_self_assoc_ty(inner, defs)),
        },
        Type::RawPtr { mutable, inner } => Type::RawPtr {
            mutable: *mutable,
            inner: Box::new(subst_self_assoc_ty(inner, defs)),
        },
        Type::Array { inner, size } => Type::Array {
            inner: Box::new(subst_self_assoc_ty(inner, defs)),
            size: *size,
        },
        Type::Slice(inner) => Type::Slice(Box::new(subst_self_assoc_ty(inner, defs))),
        Type::Tuple(tys) => {
            Type::Tuple(tys.iter().map(|t| subst_self_assoc_ty(t, defs)).collect())
        }
        Type::Fn { params, ret } => Type::Fn {
            params: params
                .iter()
                .map(|t| subst_self_assoc_ty(t, defs))
                .collect(),
            ret: Box::new(subst_self_assoc_ty(ret, defs)),
        },
        _ => t.clone(),
    }
}

/// v4.0: rewrite associated-type projections off `Self`
/// (`Self::Item`) to projections off another base
/// (`T::Item`) — a trait method call on a type-parameter
/// receiver, where the associated type stays opaque (§3).
pub fn subst_self_assoc_base(t: &Type, base: &str) -> Type {
    match t {
        Type::Named(_, _) => {
            if let Some((b, name)) = split_assoc_ty(t) {
                if b == "Self" {
                    return Type::Named(format!("{base}::{name}"), vec![]);
                }
            }
            match t {
                Type::Named(name, args) => Type::Named(
                    name.clone(),
                    args.iter().map(|a| subst_self_assoc_base(a, base)).collect(),
                ),
                _ => unreachable!(),
            }
        }
        Type::Ref { mutable, inner } => Type::Ref {
            mutable: *mutable,
            inner: Box::new(subst_self_assoc_base(inner, base)),
        },
        Type::RawPtr { mutable, inner } => Type::RawPtr {
            mutable: *mutable,
            inner: Box::new(subst_self_assoc_base(inner, base)),
        },
        Type::Array { inner, size } => Type::Array {
            inner: Box::new(subst_self_assoc_base(inner, base)),
            size: *size,
        },
        Type::Slice(inner) => Type::Slice(Box::new(subst_self_assoc_base(inner, base))),
        Type::Tuple(tys) => {
            Type::Tuple(tys.iter().map(|t| subst_self_assoc_base(t, base)).collect())
        }
        Type::Fn { params, ret } => Type::Fn {
            params: params
                .iter()
                .map(|t| subst_self_assoc_base(t, base))
                .collect(),
            ret: Box::new(subst_self_assoc_base(ret, base)),
        },
        _ => t.clone(),
    }
}

/// v4.0: substitute associated-type projections for one type
/// parameter (`T::Item`) with the definitions from the impl of the
/// trait for the concrete type `T` instantiates to.
pub fn subst_param_assoc_ty(t: &Type, param: &str, defs: &[(String, Type)]) -> Type {
    match t {
        Type::Named(_, _) => {
            if let Some((base, name)) = split_assoc_ty(t) {
                if base == param {
                    if let Some((_, def)) = defs.iter().find(|(n, _)| n == name) {
                        return def.clone();
                    }
                }
            }
            match t {
                Type::Named(name, args) => Type::Named(
                    name.clone(),
                    args.iter()
                        .map(|a| subst_param_assoc_ty(a, param, defs))
                        .collect(),
                ),
                _ => unreachable!(),
            }
        }
        Type::Ref { mutable, inner } => Type::Ref {
            mutable: *mutable,
            inner: Box::new(subst_param_assoc_ty(inner, param, defs)),
        },
        Type::RawPtr { mutable, inner } => Type::RawPtr {
            mutable: *mutable,
            inner: Box::new(subst_param_assoc_ty(inner, param, defs)),
        },
        Type::Array { inner, size } => Type::Array {
            inner: Box::new(subst_param_assoc_ty(inner, param, defs)),
            size: *size,
        },
        Type::Slice(inner) => Type::Slice(Box::new(subst_param_assoc_ty(inner, param, defs))),
        Type::Tuple(tys) => Type::Tuple(
            tys.iter()
                .map(|t| subst_param_assoc_ty(t, param, defs))
                .collect(),
        ),
        Type::Fn { params, ret } => Type::Fn {
            params: params
                .iter()
                .map(|t| subst_param_assoc_ty(t, param, defs))
                .collect(),
            ret: Box::new(subst_param_assoc_ty(ret, param, defs)),
        },
        _ => t.clone(),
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
