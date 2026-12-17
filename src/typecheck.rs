// Ferra type checker — Phase 2.
// Symbol tables with scopes, function signatures, struct/enum definitions.
// Rules follow docs/SPEC.md §4 (types) and §5.5 (no struct holding `&`).
//
// Deliberately NOT done here (later phases):
// - Move / use-after-move and borrow conflicts (§5.1–§5.3) — Phase 4 borrow checker.
// - `?` requires the enclosing function to return a compatible
//   `Result`/`Option` (Phase 7; SPEC §6's example now puts the `?`
//   in a helper returning `Result`, and `main` handles it with
//   `match`).
// - Error locations carry an accurate line but column 1: the Phase 1 AST
//   stores no per-expression columns, only per-statement lines.

use crate::ast::*;
use std::collections::{HashMap, HashSet};
use std::fmt;

/// A type error with the line it was found on (column is 1: see header).
#[derive(Debug, Clone, PartialEq)]
pub struct TypeError {
    pub message: String,
    pub line: usize,
    pub col: usize,
    /// File the error belongs to, when known (LSP §6.5). The
    /// checker sets this from the item→file map for the item
    /// being checked; `None` means "not yet attributed".
    pub file: Option<std::path::PathBuf>,
}

impl TypeError {
    pub fn new(message: impl Into<String>, line: usize, col: usize) -> Self {
        TypeError {
            message: message.into(),
            line,
            col,
            file: None,
        }
    }

}

/// One local binding recorded by the checker (LSP §6.4): a
/// parameter, a `let` / `let mut` binding, a tuple-destructuring
/// element, a `for` variable, or a `match` pattern binding.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalInfo {
    /// Internal name of the enclosing function (mangled for
    /// `impl` methods, after expansion).
    pub fn_name: String,
    /// Line of the enclosing function's `fn` keyword.
    pub fn_line: usize,
    pub name: String,
    /// Resolved type, as displayed (`i32`, `Point`, `Vec<String>`).
    pub ty: String,
    /// Definition line (the `let` / parameter / `for` line).
    pub line: usize,
    pub mutable: bool,
    pub is_param: bool,
    /// Scope depth at declaration (for shadowing disambiguation).
    pub depth: usize,
    pub file: Option<std::path::PathBuf>,
}

/// One method-call site recorded by the checker (LSP §6.4): the
/// receiver's resolved type, so completion after `.` can offer
/// that type's methods without guessing.
#[derive(Debug, Clone, PartialEq)]
pub struct MethodCallInfo {
    pub fn_name: String,
    pub method: String,
    pub receiver_ty: String,
    /// Line of the enclosing statement.
    pub line: usize,
    pub file: Option<std::path::PathBuf>,
}

/// Everything the checker recorded for the LSP index (§6.4).
/// Carried in `ProgramInfo` so the borrow checker and the LSP
/// share one check result.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CheckInfo {
    pub locals: Vec<LocalInfo>,
    pub method_calls: Vec<MethodCallInfo>,
    /// v4.0: function name -> concrete return type for functions
    /// declared `-> impl Trait`, collected while checking their
    /// bodies. `check_program` (main.rs) copies this into
    /// `Program::impl_trait_concrete` for IR lowering.
    pub impl_trait_concrete: HashMap<String, Ty>,
    /// v4.11: closure literals resolved while checking
    /// (docs/design/V4.11.md §4). `check_program` (main.rs)
    /// copies this into `Program::closures` for IR lowering;
    /// the borrow checker reads it from here.
    pub closures: Vec<ClosureInfo>,
}

impl fmt::Display for TypeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "error: {} at {}:{}", self.message, self.line, self.col)
    }
}
impl std::error::Error for TypeError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntTy {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    Isize,
    Usize,
}

impl IntTy {
    pub fn name(&self) -> &'static str {
        match self {
            IntTy::I8 => "i8",
            IntTy::I16 => "i16",
            IntTy::I32 => "i32",
            IntTy::I64 => "i64",
            IntTy::U8 => "u8",
            IntTy::U16 => "u16",
            IntTy::U32 => "u32",
            IntTy::U64 => "u64",
            IntTy::Isize => "isize",
            IntTy::Usize => "usize",
        }
    }

    pub fn from_name(s: &str) -> Option<IntTy> {
        match s {
            "i8" => Some(IntTy::I8),
            "i16" => Some(IntTy::I16),
            "i32" => Some(IntTy::I32),
            "i64" => Some(IntTy::I64),
            "u8" => Some(IntTy::U8),
            "u16" => Some(IntTy::U16),
            "u32" => Some(IntTy::U32),
            "u64" => Some(IntTy::U64),
            "isize" => Some(IntTy::Isize),
            "usize" => Some(IntTy::Usize),
            _ => None,
        }
    }

    /// Largest value a non-negative literal of this type may hold
    /// (x86-64: `isize`/`usize` are 64-bit).
    pub fn max_literal(&self) -> u128 {
        match self {
            IntTy::I8 => 127,
            IntTy::I16 => 32_767,
            IntTy::I32 => 2_147_483_647,
            IntTy::I64 | IntTy::Isize => i64::MAX as u128,
            IntTy::U8 => 255,
            IntTy::U16 => 65_535,
            IntTy::U32 => 4_294_967_295,
            IntTy::U64 | IntTy::Usize => u64::MAX as u128,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatTy {
    F32,
    F64,
}

impl FloatTy {
    pub fn name(&self) -> &'static str {
        match self {
            FloatTy::F32 => "f32",
            FloatTy::F64 => "f64",
        }
    }

    pub fn from_name(s: &str) -> Option<FloatTy> {
        match s {
            "f32" => Some(FloatTy::F32),
            "f64" => Some(FloatTy::F64),
            _ => None,
        }
    }
}

/// v4.8 (docs/design/V4.8.md §1): the builtin SIMD vector types.
/// Resolved as `Ty::Named(name, [])`; this table is the single
/// source for lane count / lane type in the checker.
pub(crate) fn simd_lane_ty(name: &str) -> Option<(usize, Ty)> {
    match name {
        "f32x4" => Some((4, Ty::Float(FloatTy::F32))),
        "f64x2" => Some((2, Ty::Float(FloatTy::F64))),
        "i32x4" => Some((4, Ty::Int(IntTy::I32))),
        "i64x2" => Some((2, Ty::Int(IntTy::I64))),
        _ => None,
    }
}

/// v4.8: is this resolved type one of the SIMD vector types?
/// Returns (type name, lane count, lane type).
pub(crate) fn simd_of_ty(ty: &Ty) -> Option<(&str, usize, Ty)> {
    match ty {
        Ty::Named(name, args) if args.is_empty() => {
            simd_lane_ty(name).map(|(lanes, lane)| (name.as_str(), lanes, lane))
        }
        _ => None,
    }
}

/// A resolved Ferra type. `Named` covers user structs/enums plus the
/// builtin generic enums `Option<T>` and `Result<T, E>`.
#[derive(Debug, Clone, PartialEq)]
pub enum Ty {
    Int(IntTy),
    Float(FloatTy),
    Bool,
    Char,
    Unit,
    /// Bare `str`: only valid behind a reference (`&str`).
    Str,
    String,
    Array(Box<Ty>, Option<usize>),
    Slice(Box<Ty>),
    Vec(Box<Ty>),
    Box(Box<Ty>),
    Ref { mutable: bool, inner: Box<Ty> },
    /// v3.1.0 raw pointer `*const T` / `*mut T`. `Copy`, never
    /// `Send`/`Sync`, owns nothing.
    RawPtr { mutable: bool, inner: Box<Ty> },
    Tuple(Vec<Ty>),
    Named(String, Vec<Ty>),
    /// Internal: the result of `a..b`. Only iterable, never a value type.
    Range(Box<Ty>),
    /// `panic!()` and friends: unifies with any expected type.
    Never,
    /// Error recovery: unifies with anything, suppresses follow-on errors.
    Error,
    /// v4.0: `dyn Trait` — a trait object (a heap box
    /// `[vtable, data]`). Never `Send`; single-slot; `Move`.
    Dyn(String),
    /// v4.0: `impl Trait` in return position — an opaque type
    /// whose concrete type the checker knows once the producing
    /// function has been checked (recorded in
    /// `Checker::impl_trait_concrete`; `None` while the producer
    /// has not been checked yet, e.g. a forward reference).
    /// `Send` iff the concrete type is `Send` (when known).
    ImplTrait(String, Option<Box<Ty>>),
    /// v4.11: `fn(T, U) -> R` — a closure/function value
    /// (docs/design/V4.11.md §2.2). Single slot (environment box
    /// pointer), `Move`, never `Send`/`Sync` in v4.11.
    Fn(Vec<Ty>, Box<Ty>),
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ty::Int(t) => write!(f, "{}", t.name()),
            Ty::Float(t) => write!(f, "{}", t.name()),
            Ty::Bool => write!(f, "bool"),
            Ty::Char => write!(f, "char"),
            Ty::Unit => write!(f, "()"),
            Ty::Str => write!(f, "str"),
            Ty::String => write!(f, "String"),
            Ty::Array(inner, Some(n)) => write!(f, "[{inner}; {n}]"),
            Ty::Array(inner, None) => write!(f, "[{inner}]"),
            Ty::Slice(inner) => write!(f, "[{inner}]"),
            Ty::Vec(inner) => write!(f, "Vec<{inner}>"),
            Ty::Box(inner) => write!(f, "Box<{inner}>"),
            Ty::Ref { mutable, inner } => {
                if *mutable {
                    write!(f, "&mut {inner}")
                } else {
                    write!(f, "&{inner}")
                }
            }
            Ty::RawPtr { mutable, inner } => {
                if *mutable {
                    write!(f, "*mut {inner}")
                } else {
                    write!(f, "*const {inner}")
                }
            }
            Ty::Tuple(elems) => {
                if elems.is_empty() {
                    write!(f, "()")
                } else if elems.len() == 1 {
                    write!(f, "({},)", elems[0])
                } else {
                    let parts: Vec<String> =
                        elems.iter().map(|t| t.to_string()).collect();
                    write!(f, "({})", parts.join(", "))
                }
            }
            Ty::Named(name, args) => {
                if args.is_empty() {
                    write!(f, "{name}")
                } else {
                    let parts: Vec<String> =
                        args.iter().map(|t| t.to_string()).collect();
                    write!(f, "{name}<{}>", parts.join(", "))
                }
            }
            Ty::Range(inner) => write!(f, "Range<{inner}>"),
            Ty::Never => write!(f, "!"),
            Ty::Error => write!(f, "<error>"),
            Ty::Dyn(name) => write!(f, "dyn {name}"),
            Ty::ImplTrait(name, _) => write!(f, "impl {name}"),
            Ty::Fn(params, ret) => {
                let parts: Vec<String> =
                    params.iter().map(|t| t.to_string()).collect();
                if **ret == Ty::Unit {
                    write!(f, "fn({})", parts.join(", "))
                } else {
                    write!(f, "fn({}) -> {ret}", parts.join(", "))
                }
            }
        }
    }
}

fn is_int(ty: &Ty) -> bool {
    matches!(ty, Ty::Int(_))
}

fn is_float(ty: &Ty) -> bool {
    matches!(ty, Ty::Float(_))
}

fn is_numeric(ty: &Ty) -> bool {
    is_int(ty) || is_float(ty)
}

/// Two types are compatible where it matters: equal, or either side is
/// `!` (diverges, e.g. `panic!()`) or the error-recovery type.
fn types_match(a: &Ty, b: &Ty) -> bool {
    a == b || *a == Ty::Never || *b == Ty::Never || *a == Ty::Error || *b == Ty::Error
}

/// B0c (G-29): a `&Vec<T>` value coerces to a `&[T]` at value
/// positions (call arguments, `let` annotations, returns,
/// assignments) — lowering converts the pointer-to-a-Vec-slot into
/// a real slice box (see `ir::FnLower::coerce_vec_ptr_to_slice`),
/// so the coercion is only sound where lowering performs it. It
/// deliberately does NOT apply to `==` (pointer comparison would
/// be wrong), generic unification, or `Option`/`Result` payloads.
fn vec_to_slice_coercion(actual: &Ty, expected: &Ty) -> bool {
    matches!(
        (actual, expected),
        (
            Ty::Ref {
                mutable: false,
                inner: a
            },
            Ty::Ref {
                mutable: false,
                inner: e
            }
        ) if matches!((a.as_ref(), e.as_ref()), (Ty::Vec(x), Ty::Slice(y)) if x == y)
    )
}

/// `types_match`, plus the `&Vec<T>` → `&[T]` coercion above.
fn types_match_or_coerce(actual: &Ty, expected: &Ty) -> bool {
    types_match(actual, expected)
        || vec_to_slice_coercion(actual, expected)
        || raw_ptr_coercion(actual, expected)
}

/// v3.1.0: `*mut T` coerces to `*const T` implicitly (same
/// direction as `&mut T` -> `&T`). No other pointer coercion.
fn raw_ptr_coercion(actual: &Ty, expected: &Ty) -> bool {
    matches!(
        (actual, expected),
        (
            Ty::RawPtr {
                mutable: true,
                inner: a
            },
            Ty::RawPtr {
                mutable: false,
                inner: e
            }
        ) if a == e
    )
}

/// v3.1.0: does this type contain a raw pointer at any depth?
/// Used for the `spawn` argument check (raw pointers are not
/// `Send`, §2.6) and for diagnostics.
pub fn contains_raw_ptr(ty: &Ty) -> bool {
    match ty {
        Ty::RawPtr { .. } => true,
        Ty::Array(inner, _) | Ty::Slice(inner) | Ty::Vec(inner) | Ty::Box(inner) => {
            contains_raw_ptr(inner)
        }
        Ty::Ref { inner, .. } => contains_raw_ptr(inner),
        Ty::Tuple(elems) | Ty::Named(_, elems) => elems.iter().any(contains_raw_ptr),
        Ty::Range(inner) => contains_raw_ptr(inner),
        // v4.11: a closure value holds no raw pointer itself,
        // whatever its signature mentions.
        Ty::Fn(_, _) => false,
        _ => false,
    }
}

/// v3.1.0: is this a scalar type a volatile access may use
/// (1/2/4/8-byte integer, `bool` or `char`)?
fn is_volatile_scalar(ty: &Ty) -> bool {
    matches!(
        ty,
        Ty::Int(_) | Ty::Bool | Ty::Char
    )
}

/// Substitute type parameters in a type (Phase 8 generics): every
/// bare `Ty::Named(name, [])` whose name is a key of `subst` is
/// replaced by the mapped type, recursively.
pub(crate) fn subst_ty(ty: &Ty, subst: &HashMap<String, Ty>) -> Ty {
    match ty {
        Ty::Named(name, args) if args.is_empty() => subst
            .get(name)
            .cloned()
            .unwrap_or_else(|| ty.clone()),
        Ty::Named(name, args) => Ty::Named(
            name.clone(),
            args.iter().map(|a| subst_ty(a, subst)).collect(),
        ),
        Ty::Array(inner, n) => Ty::Array(Box::new(subst_ty(inner, subst)), *n),
        Ty::Slice(inner) => Ty::Slice(Box::new(subst_ty(inner, subst))),
        Ty::Vec(inner) => Ty::Vec(Box::new(subst_ty(inner, subst))),
        Ty::Box(inner) => Ty::Box(Box::new(subst_ty(inner, subst))),
        Ty::Ref { mutable, inner } => Ty::Ref {
            mutable: *mutable,
            inner: Box::new(subst_ty(inner, subst)),
        },
        Ty::RawPtr { mutable, inner } => Ty::RawPtr {
            mutable: *mutable,
            inner: Box::new(subst_ty(inner, subst)),
        },
        Ty::Tuple(elems) => {
            Ty::Tuple(elems.iter().map(|e| subst_ty(e, subst)).collect())
        }
        Ty::Range(inner) => Ty::Range(Box::new(subst_ty(inner, subst))),
        // v4.0: `dyn Trait` never mentions a type parameter;
        // an `impl Trait` value's concrete type may (a generic
        // fn returning `impl Trait` with `C = T`, §8.5.1), so
        // substitute inside it.
        Ty::Dyn(name) => Ty::Dyn(name.clone()),
        Ty::Fn(params, ret) => Ty::Fn(
            params.iter().map(|t| subst_ty(t, subst)).collect(),
            Box::new(subst_ty(ret, subst)),
        ),
        Ty::ImplTrait(name, concrete) => Ty::ImplTrait(
            name.clone(),
            concrete
                .as_ref()
                .map(|c| Box::new(subst_ty(c, subst))),
        ),
        _ => ty.clone(),
    }
}

/// B0a: bind the type parameters of a generic struct by unifying a
/// declared field type (`pattern`, which may mention the parameters
/// in `params`) against the inferred type of the field expression
/// (`concrete`). Returns an error string on a conflicting or
/// mismatched binding.
fn unify_ty_param(
    pattern: &Ty,
    concrete: &Ty,
    params: &[String],
    bindings: &mut HashMap<String, Ty>,
) -> Result<(), String> {
    if *concrete == Ty::Error || *pattern == Ty::Error {
        return Ok(());
    }
    match (pattern, concrete) {
        (Ty::Named(p, pargs), _) if pargs.is_empty() && params.iter().any(|x| x == p) => {
            if let Some(bound) = bindings.get(p) {
                if types_match(bound, concrete) {
                    Ok(())
                } else {
                    Err(format!(
                        "type argument `{p}` is `{bound}` in one field but `{concrete}` in another"
                    ))
                }
            } else {
                bindings.insert(p.clone(), concrete.clone());
                Ok(())
            }
        }
        (Ty::Named(pn, pargs), Ty::Named(cn, cargs))
            if pn == cn && pargs.len() == cargs.len() =>
        {
            for (p, c) in pargs.iter().zip(cargs.iter()) {
                unify_ty_param(p, c, params, bindings)?;
            }
            Ok(())
        }
        (Ty::Tuple(pe), Ty::Tuple(ce)) if pe.len() == ce.len() => {
            for (p, c) in pe.iter().zip(ce.iter()) {
                unify_ty_param(p, c, params, bindings)?;
            }
            Ok(())
        }
        (Ty::Fn(pp, pr), Ty::Fn(cp, cr)) if pp.len() == cp.len() => {
            for (p, c) in pp.iter().zip(cp.iter()) {
                unify_ty_param(p, c, params, bindings)?;
            }
            unify_ty_param(pr, cr, params, bindings)
        }
        (Ty::Ref { inner: pi, .. }, Ty::Ref { inner: ci, .. })
        | (Ty::Array(pi, _), Ty::Array(ci, _))
        | (Ty::Slice(pi), Ty::Slice(ci))
        | (Ty::Vec(pi), Ty::Vec(ci))
        | (Ty::Box(pi), Ty::Box(ci))
        | (Ty::Range(pi), Ty::Range(ci)) => unify_ty_param(pi, ci, params, bindings),
        (p, c) if types_match(p, c) => Ok(()),
        (p, c) => Err(format!("cannot unify `{p}` with `{c}`")),
    }
}

/// True if the type contains a reference anywhere, including nested
/// inside `Vec`, `Box`, tuples and arrays (SPEC §5.5: no struct/enum
/// may hold a reference in v1).
pub(crate) fn contains_ref(ty: &Ty) -> bool {
    match ty {
        Ty::Ref { .. } => true,
        Ty::Array(inner, _) | Ty::Slice(inner) | Ty::Vec(inner) | Ty::Box(inner) => {
            contains_ref(inner)
        }
        Ty::Tuple(elems) | Ty::Named(_, elems) => elems.iter().any(contains_ref),
        Ty::Range(inner) => contains_ref(inner),
        // v4.11: a closure value holds no reference itself
        // (captures are owned; `fn(&T) -> R` mentions a borrow
        // only in its signature), so it may sit in a struct field.
        Ty::Fn(_, _) => false,
        _ => false,
    }
}

/// v1.2 (`Send` / `Sync`, see docs/design/V1.2.md §2): whether a value of this
/// type may be moved to another thread (`Send`), and whether a `&T`
/// may be shared between threads (`Sync`).
///
/// `Send`: scalars, `bool`, `char`, `String` are always `Send`;
/// `Vec`/`Box`/`HashMap`/`Option`/`Result` are `Send` iff their
/// inner type(s) are; `Mutex<T>` / `JoinHandle<T>` iff `T: Send`;
/// structs/enums iff every field / variant payload is `Send`.
/// References are **never** `Send` in v1.2 (no borrowed value may
/// cross a thread boundary, §2.3), `MutexGuard<T>` is never `Send`,
/// and a bare type parameter is never `Send` (v1.2 has no `Send`
/// bounds, so a generic spawn argument is rejected). `!` and the
/// error type count as `Send` so one error does not cascade.
///
/// `Sync`: scalars/`String` always; `Vec`/`Box`/`HashMap` iff the
/// inner type(s) are `Sync`; `Mutex<T>` iff `T: Send`; structs/enums
/// iff every field / payload is `Sync`; `&T` / `&mut T` iff `T: Sync`;
/// `MutexGuard<T>` never. `Sync` has no enforcement site in v1.2
/// (references cannot cross threads at all) — it is specified now so
/// the predicates are total.
pub(crate) fn ty_is_send(
    ty: &Ty,
    structs: &std::collections::HashMap<String, Vec<(String, Ty)>>,
    enums: &std::collections::HashMap<String, Vec<(String, Vec<Ty>)>>,
    generic_structs: &std::collections::HashMap<String, Vec<String>>,
) -> bool {
    match ty {
        Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char | Ty::String | Ty::Unit => true,
        Ty::Never | Ty::Error => true,
        Ty::Str => false,
        Ty::Ref { .. } | Ty::Slice(_) => false,
        // v3.1.0 (§2.6): raw pointers are neither `Send` nor `Sync`.
        Ty::RawPtr { .. } => false,
        Ty::Array(inner, _) | Ty::Vec(inner) | Ty::Box(inner) | Ty::Range(inner) => {
            ty_is_send(inner, structs, enums, generic_structs)
        }
        Ty::Tuple(elems) => elems
            .iter()
            .all(|e| ty_is_send(e, structs, enums, generic_structs)),
        // v4.0: `dyn Trait` is never `Send` (§2.1); `impl Trait`
        // is `Send` iff its concrete type is (§8.5) — when the
        // concrete type is not known yet (a forward reference),
        // conservatively not `Send`.
        Ty::Dyn(_) => false,
        // v4.11: closures are never `Send` (the environment's
        // captures are not analysed for thread crossing).
        Ty::Fn(_, _) => false,
        Ty::ImplTrait(_, concrete) => match concrete {
            Some(c) => ty_is_send(c, structs, enums, generic_structs),
            None => false,
        },
        Ty::Named(name, args) => match name.as_str() {
            // v1.3: `Sender<T>` / `Receiver<T>` are `Send` iff
            // `T: Send` (same recursion as `JoinHandle<T>`).
            // v4.0: `Future<T>` is `Send` iff `T: Send` (§1.1);
            // `Condvar` is a `Send` handle like `Mutex` (§6.1).
            "Mutex" | "JoinHandle" | "Sender" | "Receiver" | "Future" | "Condvar" => args
                .iter()
                .all(|a| ty_is_send(a, structs, enums, generic_structs)),
            // `std::net` (docs/design/NET.md §1.3): the socket handles are
            // `Send` — a single-slot owned fd box, no reference —
            // so a `TcpStream` can cross into a handler thread.
            // v3.2: the atomics are `Send` too (sharing them
            // between threads is the point).
            "TcpListener" | "TcpStream" | "UdpSocket" => true,
            "AtomicBool" | "AtomicI32" | "AtomicUsize" => true,
            // v4.8: SIMD vectors are plain data — `Send`.
            "f32x4" | "f64x2" | "i32x4" | "i64x2" => true,
            "MutexGuard" => false,
            "Option" | "Result" | "HashMap" => args
                .iter()
                .all(|a| ty_is_send(a, structs, enums, generic_structs)),
            _ => {
                if let Some(fields) = structs.get(name) {
                    let bindings: std::collections::HashMap<String, Ty> =
                        match generic_structs.get(name) {
                            Some(params) => params
                                .iter()
                                .cloned()
                                .zip(args.iter().cloned())
                                .collect(),
                            None => std::collections::HashMap::new(),
                        };
                    fields.iter().all(|(_, f)| {
                        ty_is_send(
                            &subst_ty(f, &bindings),
                            structs,
                            enums,
                            generic_structs,
                        )
                    })
                } else if let Some(variants) = enums.get(name) {
                    variants.iter().all(|(_, fs)| {
                        fs.iter().all(|f| {
                            ty_is_send(f, structs, enums, generic_structs)
                        })
                    })
                } else {
                    // A bare type parameter, or an unknown type
                    // (the type checker rejects unknown types
                    // elsewhere): conservatively not `Send`.
                    false
                }
            }
        },
    }
}

#[allow(dead_code)]
pub(crate) fn ty_is_sync(
    ty: &Ty,
    structs: &std::collections::HashMap<String, Vec<(String, Ty)>>,
    enums: &std::collections::HashMap<String, Vec<(String, Vec<Ty>)>>,
    generic_structs: &std::collections::HashMap<String, Vec<String>>,
) -> bool {
    match ty {
        Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char | Ty::String | Ty::Unit => true,
        Ty::Never | Ty::Error => true,
        Ty::Str => false,
        Ty::Ref { inner, .. } => ty_is_sync(inner, structs, enums, generic_structs),
        // v3.1.0 (§2.6): raw pointers are neither `Send` nor `Sync`.
        Ty::RawPtr { .. } => false,
        Ty::Slice(inner) => ty_is_sync(inner, structs, enums, generic_structs),
        Ty::Array(inner, _) | Ty::Vec(inner) | Ty::Box(inner) | Ty::Range(inner) => {
            ty_is_sync(inner, structs, enums, generic_structs)
        }
        Ty::Tuple(elems) => elems
            .iter()
            .all(|e| ty_is_sync(e, structs, enums, generic_structs)),
        // v4.0: `dyn Trait` is never `Sync`; `impl Trait` is
        // `Sync` iff its concrete type is (when known).
        Ty::Dyn(_) => false,
        Ty::Fn(_, _) => false,
        Ty::ImplTrait(_, concrete) => match concrete {
            Some(c) => ty_is_sync(c, structs, enums, generic_structs),
            None => false,
        },
        Ty::Named(name, args) => match name.as_str() {
            "Mutex" => args
                .iter()
                .all(|a| ty_is_send(a, structs, enums, generic_structs)),
            // v1.3: `Sender<T>` / `Receiver<T>` are never `Sync`
            // (like `JoinHandle<T>`).
            "MutexGuard" | "JoinHandle" | "Sender" | "Receiver" => false,
            // v3.2: the atomics are `Sync` — a shared `&AtomicI32`
            // is the point (unlike `Mutex`, whose `Sync` comes
            // only via its lock, an atomic's operations are
            // themselves the synchronisation).
            "AtomicBool" | "AtomicI32" | "AtomicUsize" => true,
            // v4.8: SIMD vectors are plain data — `Sync`.
            "f32x4" | "f64x2" | "i32x4" | "i64x2" => true,
            // `std::net` (docs/design/NET.md §1.3): socket handles are never
            // `Sync` — a `&TcpStream` cannot be shared between
            // threads (references never cross, §2.3).
            "TcpListener" | "TcpStream" | "UdpSocket" => false,
            "Option" | "Result" | "HashMap" => args
                .iter()
                .all(|a| ty_is_sync(a, structs, enums, generic_structs)),
            _ => {
                if let Some(fields) = structs.get(name) {
                    let bindings: std::collections::HashMap<String, Ty> =
                        match generic_structs.get(name) {
                            Some(params) => params
                                .iter()
                                .cloned()
                                .zip(args.iter().cloned())
                                .collect(),
                            None => std::collections::HashMap::new(),
                        };
                    fields.iter().all(|(_, f)| {
                        ty_is_sync(
                            &subst_ty(f, &bindings),
                            structs,
                            enums,
                            generic_structs,
                        )
                    })
                } else if let Some(variants) = enums.get(name) {
                    variants.iter().all(|(_, fs)| {
                        fs.iter().all(|f| {
                            ty_is_sync(f, structs, enums, generic_structs)
                        })
                    })
                } else {
                    false
                }
            }
        },
    }
}

/// v1.2: whether a value of this type fits in one 64-bit slot, so it
/// can be passed to / returned from a thread function (§1.3) or held
/// in a `Mutex` box. User structs, enums, tuples and arrays are
/// multi-slot (they use the by-pointer / flattened ABI) and are
/// rejected at thread boundaries even when they have a single field.
pub(crate) fn ty_is_single_slot(ty: &Ty) -> bool {
    match ty {
        Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char | Ty::Unit | Ty::String => true,
        Ty::Vec(_) | Ty::Box(_) | Ty::Ref { .. } | Ty::Slice(_) => true,
        // v4.0: a `dyn Trait` value is one slot (the box
        // pointer, §2.1) and an `impl Trait` value is one slot
        // (its concrete type must be, §8.5).
        Ty::Dyn(_) | Ty::ImplTrait(_, _) => true,
        // v4.11: a closure value is one slot (the environment
        // box pointer).
        Ty::Fn(_, _) => true,
        Ty::Named(name, _) => matches!(
            name.as_str(),
            // v1.3: `Sender<T>` / `Receiver<T>` are one 64-bit
            // slot (the box pointer).
            // `std::net` (docs/design/NET.md §1.3): the socket handles are
            // one 64-bit slot (the fd box pointer) too.
            // v3.2: the atomics are one 64-bit slot (the box
            // pointer) too.
            // v4.0: `Future<T>` is one slot (the handle box
            // pointer, §1.1) and `Condvar` is one slot (the box
            // pointer, §6.1).
            "Option" | "Result" | "HashMap" | "Mutex" | "MutexGuard" | "JoinHandle" | "Sender" | "Receiver"
                | "TcpListener" | "TcpStream" | "UdpSocket"
                | "AtomicBool" | "AtomicI32" | "AtomicUsize"
                | "Future" | "Condvar"
        ),
        Ty::Never | Ty::Error => true,
        _ => false,
    }
}

/// v1.3 (docs/design/V1.3.md §4.4): the error message for a channel payload
/// type that fails the (1) reference → (2) `Send` → (3)
/// single-slot checks, in that order — or `None` when `T` may
/// cross a channel. The order decides which error a value gets.
/// Used by `resolve_type` (`Sender<T>` / `Receiver<T>`
/// annotations) and by the `channel()` call site.
fn channel_payload_error(
    inner: &Ty,
    structs: &std::collections::HashMap<String, Vec<(String, Ty)>>,
    enums: &std::collections::HashMap<String, Vec<(String, Vec<Ty>)>>,
    generic_structs: &std::collections::HashMap<String, Vec<String>>,
) -> Option<String> {
    if contains_ref(inner) {
        Some(format!(
            "cannot send a borrowed value through a channel: type `{inner}` contains a reference"
        ))
    } else if !ty_is_send(inner, structs, enums, generic_structs) {
        Some(format!(
            "type `{inner}` is not Send and cannot be sent through a channel"
        ))
    } else if !ty_is_single_slot(inner) {
        Some(format!(
            "type `{inner}` cannot be sent through a channel: only single-slot values can be sent through a channel"
        ))
    } else {
        None
    }
}

/// v1.2: whether `ty` may be the protected value of a `Mutex<T>`.
/// Only single-slot values whose drop (if any) the guard store can
/// perform: integers, `bool`, `char`, `f32`/`f64` and `String`.
/// (`Vec`/`Box`/`HashMap` inside a mutex are a v1.2 limitation:
/// method calls through `*guard` cannot store a possibly-moved
/// collection back into the box yet.)
pub(crate) fn ty_mutex_inner_ok(ty: &Ty) -> bool {
    matches!(
        ty,
        Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char | Ty::String
    )
}

/// True if values of this type are `Copy`: assignment copies instead of
/// moving (SPEC §4). `&mut T` is deliberately NOT `Copy`; neither are
/// `String`, `Vec<T>`, `Box<T>`, `str`, slices, or user structs/enums
/// (no `Copy` derive in v1). Tuples, arrays and `Option`/`Result` are
/// `Copy` iff all of their elements are. `!` and the error-recovery type
/// count as `Copy` so one error does not cascade into spurious move
/// errors in the borrow checker.
///
/// Phase 5b: a slice `&[T]` is Move, not Copy (unlike Rust, where it
/// is Copy): a slice value is a heap-allocated `[ptr, len]` box with
/// exactly one owner, so copying it would alias the box and free it
/// twice. Every other `&T` stays Copy.
///
/// Phase 7: `Option<T>` / `Result<T, E>` are Move, not Copy, even
/// when `T`/`E` are `Copy` (unlike Rust, where `Option<i32>` is
/// `Copy`): an `Option`/`Result` value is a heap-allocated
/// `[tag, payload]` box, so copying it would alias the box and free
/// it twice. A v1 simplification, documented in SPEC §4.
///
/// v1.2: `Mutex<T>` IS `Copy` — it is a handle (a pointer to a heap
/// box), and copying the handle shares the box, so many threads can
/// hold the same mutex. Dropping a `Mutex` never frees the box (see
/// docs/design/V1.2.md §3.1). `MutexGuard<T>` and `JoinHandle<T>` are Move.
pub fn is_copy(ty: &Ty) -> bool {
    match ty {
        Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char | Ty::Unit => true,
        // Phase 5b: `&[T]` is Move (see above); every other `&T` is Copy.
        Ty::Ref { mutable, inner } => {
            !*mutable && !matches!(inner.as_ref(), Ty::Slice(_))
        }
        Ty::RawPtr { .. } => true,
        Ty::Array(inner, _) => is_copy(inner),
        Ty::Tuple(elems) => elems.iter().all(is_copy),
        Ty::Named(name, _) if name == "Option" || name == "Result" => false,
        Ty::Named(name, _) if name == "Mutex" => true,
        // v4.0: `Condvar` is a `Copy` handle like `Mutex` (§6.1).
        Ty::Named(name, _) if name == "Condvar" => true,
        // v4.8: SIMD vectors are `Copy` plain data (two slots,
        // no ownership — docs/design/V4.8.md §1).
        Ty::Named(name, _)
            if matches!(name.as_str(), "f32x4" | "f64x2" | "i32x4" | "i64x2") =>
        {
            true
        }
        // v3.2: the atomics are `Copy` handles like `Mutex<T>`
        // (docs/design/V3.2.md §1.2).
        Ty::Named(name, _)
            if name == "AtomicBool"
                || name == "AtomicI32"
                || name == "AtomicUsize" =>
        {
            true
        }
        Ty::Range(inner) => is_copy(inner),
        Ty::Never | Ty::Error => true,
        _ => false,
    }
}

/// Information the borrow checker needs from the type checker, so it
/// never re-derives types from scratch (Phase 4): function signatures,
/// struct/enum definitions, const types, and the resolved type of every
/// variable declaration, keyed by (function, name, scope depth at
/// declaration). The scope depth mirrors the type checker's own scope
/// discipline (`check_fn` declares parameters at depth 1, each block
/// pushes one more level), so the borrow checker can look a variable's
/// type up by name + depth as it walks the same scopes.
#[derive(Debug, Clone)]
pub struct FnSigInfo {
    pub params: Vec<(String, Ty)>,
    pub ret: Ty,
}

#[derive(Debug, Clone, Default)]
pub struct ProgramInfo {
    pub fns: HashMap<String, FnSigInfo>,
    pub structs: HashMap<String, Vec<(String, Ty)>>,
    pub enums: HashMap<String, Vec<(String, Vec<Ty>)>>,
    pub consts: HashMap<String, Ty>,
    pub var_types: HashMap<(String, String, usize), Ty>,
    /// B0a: generic struct name -> its type parameter names, so the
    /// borrow checker can substitute concrete arguments into field
    /// types (e.g. `Pair<i32>` has field `a: i32`, which is `Copy`).
    pub generic_structs: HashMap<String, Vec<String>>,
    /// LSP (§6.4): locals and method-call sites recorded while
    /// checking. Empty when the program was checked by a caller
    /// that did not use `check_with_info`.
    pub check_info: CheckInfo,
}

/// True if a bare `str` occurs anywhere it is not behind a reference.
/// `&str` is fine; `str`, `Vec<str>`, `[str; 2]` are unsized and rejected.
fn contains_bare_str(ty: &Ty) -> bool {
    match ty {
        Ty::Str => true,
        Ty::Ref { .. } => false,
        Ty::Array(inner, _) | Ty::Slice(inner) | Ty::Vec(inner) | Ty::Box(inner) => {
            contains_bare_str(inner)
        }
        Ty::Tuple(elems) | Ty::Named(_, elems) => elems.iter().any(contains_bare_str),
        Ty::Range(inner) => contains_bare_str(inner),
        Ty::Fn(params, ret) => {
            params.iter().any(contains_bare_str) || contains_bare_str(ret)
        }
        _ => false,
    }
}

#[derive(Debug, Clone)]
struct FnSig {
    params: Vec<(String, Ty)>,
    ret: Ty,
    /// v3.1.0: `unsafe fn` — calling it requires `unsafe`.
    is_unsafe: bool,
    /// Type parameters with their trait bounds for a generic fn
    /// (`fn id<T>(...)`, `fn show<T: Show>(...)`), empty for a
    /// plain fn (Phase 8 generics; v1.1 bounds).
    type_params: Vec<TypeParam>,
}

#[derive(Debug, Clone)]
struct VarInfo {
    ty: Ty,
    mutable: bool,
    /// v4.11: this binding is a closure capture — read-only
    /// inside the body, never moved out (docs/design/V4.11.md
    /// §2.1). The borrow checker enforces the move rule; the
    /// type checker uses this for diagnostics and for the
    /// nested-capture rule.
    capture: bool,
}

pub struct Checker {
    fns: HashMap<String, FnSig>,
    structs: HashMap<String, Vec<(String, Ty)>>,
    enums: HashMap<String, Vec<(String, Vec<Ty>)>>,
    consts: HashMap<String, Ty>,
    /// Names of user-defined struct/enum types (known before their
    /// fields are resolved, so types may refer to each other).
    type_names: HashSet<String>,
    scopes: Vec<HashMap<String, VarInfo>>,
    cur_ret: Ty,
    cur_line: usize,
    loop_depth: usize,
    /// Function currently being checked (for `var_types` keys).
    cur_fn: String,
    /// Resolved type of every variable declaration, keyed by
    /// (function, name, scope depth at declaration) — see `ProgramInfo`.
    var_types: HashMap<(String, String, usize), Ty>,
    /// Names of generic structs (`struct Box2<T> { ... }`, Phase 8)
    /// mapped to their type parameter names. B0a: a generic struct
    /// used with concrete type arguments (e.g. `Pair<i32>`) is a
    /// usable type; see `resolve_type` and the struct-literal arm
    /// of `infer`.
    generic_structs: HashMap<String, Vec<String>>,
    /// Type parameters in scope while registering/checking one
    /// generic item (Phase 8). A bare `T` in scope resolves to the
    /// placeholder type `Ty::Named("T", [])`.
    type_params: HashSet<String>,
    /// Trait bounds of the type parameters in scope, by name
    /// (`T` -> `["Show", "Doubled"]` inside `fn f<T: Show +
    /// Doubled>(...)`, v1.1). Used to resolve trait method calls
    /// on a type-parameter receiver.
    type_param_bounds: HashMap<String, Vec<String>>,
    /// Trait declarations, by name (v1.1): method signatures as
    /// parsed, with `Self` as the `__Self` placeholder type.
    /// Registered before function signatures so bounds can be
    /// validated against them.
    traits: HashMap<String, Vec<TraitMethod>>,
    /// Trait implementations recorded by the expansion pass
    /// (`Program::trait_impls`, v1.1): used to resolve trait
    /// method calls on a concrete receiver.
    trait_impls: Vec<TraitImpl>,
    /// Item name -> (module, `pub`), from `Program::visibility`
    /// (Phase 7). A non-`pub` item is visible only inside its own
    /// module; names missing from the map are builtins, which are
    /// always visible.
    vis: HashMap<String, ItemVis>,
    /// Module of the item currently being checked ("" for the root
    /// file). Used by `check_visible`.
    cur_module: String,
    /// v2.0: internal (mangled) name -> qualified display name
    /// (`text_utils::double`), for diagnostics.
    display: HashMap<String, String>,
    /// v2.0: normalized package name -> original package name.
    package_names: HashMap<String, String>,
    /// v2.0: normalized package name -> its direct dependencies.
    pkg_deps: HashMap<String, Vec<String>>,
    /// v4.3.1: disabled optional deps per package (§3.3).
    pkg_disabled_deps: HashMap<String, Vec<String>>,
    /// Package of the item currently being checked ("" in
    /// single-file mode). Used by `check_visible`.
    cur_package: String,
    /// LSP (§6.3/§6.5): internal name -> defining file, from
    /// `Program::item_files`.
    item_files: std::collections::HashMap<String, std::path::PathBuf>,
    /// File of the item currently being checked.
    cur_file: Option<std::path::PathBuf>,
    /// Line of the function currently being checked.
    cur_fn_line: usize,
    /// v3.1.0: freestanding mode (§1) — hosted-only items are errors.
    freestanding: bool,
    /// v3.1.0: nesting depth of `unsafe` blocks in the function
    /// currently being checked (an `unsafe fn` counts as depth 1).
    unsafe_depth: usize,
    /// v3.1.0: whether the function currently being checked is an
    /// `unsafe fn`.
    cur_fn_is_unsafe: bool,
    /// v3.1.0 (§4.2 rule 5): local names accessed volatile in the
    /// current function, and names accessed non-volatile (deref /
    /// `read` / `write` / `offset`), for the mixing check.
    volatile_names: std::collections::HashSet<String>,
    nonvolatile_names: std::collections::HashSet<String>,
    /// v4.0: trait name -> (associated type names, associated
    /// constant declarations (name, type)). Registered with the
    /// trait declaration; used to resolve `T::Item` / `Self::Item`
    /// projections and to validate `dyn` object safety.
    trait_assoc: HashMap<String, (Vec<String>, Vec<(String, Ty)>)>,
    /// v4.0: async functions by name, from `Program::async_fns`.
    /// A call to one returns a `Future<T>` (see `infer_call`).
    async_fns: HashMap<String, AsyncFn>,
    /// v4.0: whether the function currently being checked is an
    /// async body (its `__async_body_` wrapper) — `.await` is
    /// only allowed there.
    cur_fn_is_async: bool,
    /// v4.0: concrete return type collected while checking a
    /// function declared `-> impl Trait`; `None` outside such a
    /// function, or before its first `return`.
    impl_concrete_cur: Option<Ty>,
    /// v4.0: function name -> concrete return type for `-> impl
    /// Trait` functions, once checked. Copied into
    /// `CheckInfo::impl_trait_concrete` at the end of
    /// `check_with_info_opts`.
    impl_trait_concrete: HashMap<String, Ty>,
    /// LSP (§6.4): locals and method-call sites recorded so far.
    check_info: CheckInfo,
    /// v4.11: closure literals resolved so far, in checking
    /// order (copied into `CheckInfo::closures` at the end).
    closures: Vec<ClosureInfo>,
}

/// Typecheck a whole program. Returns the first error found.
/// (Kept as the embedding/test entry point; the CLI uses
/// `check_with_info` so the borrow checker gets the type information.)
#[allow(dead_code)]
pub fn check(prog: &Program) -> Result<(), TypeError> {
    check_with_info(prog).map(|_| ())
}

/// Typecheck a whole program and return the information the borrow
/// checker needs (`ProgramInfo`) alongside.
pub fn check_with_info(prog: &Program) -> Result<ProgramInfo, TypeError> {
    check_with_info_opts(prog, false)
}

/// v3.1.0: typecheck with freestanding mode on (`--target
/// freestanding-x86_64`): hosted-only items are compile errors (§1.4)
/// and the entry-point rules of §1.2 apply.
pub fn check_with_info_opts(
    prog: &Program,
    freestanding: bool,
) -> Result<ProgramInfo, TypeError> {
    // Phase 8: expand `impl`/`trait` items first (idempotent — the
    // CLI already expanded once in `parse_and_check`).
    let prog = crate::expand::expand_program(prog).map_err(|e| {
        TypeError::new(e.message, e.line, e.col)
    })?;
    let prog = &prog;
    let mut ck = Checker {
        fns: HashMap::new(),
        structs: HashMap::new(),
        enums: HashMap::new(),
        consts: HashMap::new(),
        type_names: HashSet::new(),
        generic_structs: HashMap::new(),
        type_params: HashSet::new(),
        type_param_bounds: HashMap::new(),
        traits: HashMap::new(),
        trait_impls: prog.trait_impls.clone(),
        trait_assoc: HashMap::new(),
        async_fns: prog
            .async_fns
            .iter()
            .map(|a| (a.name.clone(), a.clone()))
            .collect(),
        cur_fn_is_async: false,
        impl_concrete_cur: None,
        impl_trait_concrete: HashMap::new(),
        scopes: Vec::new(),
        cur_ret: Ty::Unit,
        cur_line: 1,
        loop_depth: 0,
        cur_fn: String::new(),
        var_types: HashMap::new(),
        vis: prog.visibility.clone(),
        cur_module: String::new(),
        display: prog.display_names.clone(),
        package_names: prog.package_names.clone(),
        pkg_deps: prog.pkg_deps.clone(),
        pkg_disabled_deps: prog.pkg_disabled_deps.clone(),
        cur_package: String::new(),
        item_files: prog.item_files.clone(),
        cur_file: None,
        cur_fn_line: 1,
        freestanding,
        unsafe_depth: 0,
        cur_fn_is_unsafe: false,
        volatile_names: std::collections::HashSet::new(),
        nonvolatile_names: std::collections::HashSet::new(),
        check_info: CheckInfo::default(),
        closures: Vec::new(),
    };
    if let Err(mut e) = ck.check_program(prog) {
        // Attribute the error to the file of the item being
        // checked, when the error itself carries no file (§6.5).
        if e.file.is_none() {
            e.file = ck.cur_file.clone();
        }
        return Err(e);
    }
    // v4.0: the `-> impl Trait` concrete types, for IR lowering
    // (via `check_program` in main.rs).
    ck.check_info.impl_trait_concrete = ck.impl_trait_concrete.clone();
    ck.check_info.closures = ck.closures.clone();
    let check_info = std::mem::take(&mut ck.check_info);
    Ok(ProgramInfo {
        fns: ck
            .fns
            .into_iter()
            .map(|(name, sig)| {
                (
                    name,
                    FnSigInfo {
                        params: sig.params,
                        ret: sig.ret,
                    },
                )
            })
            .collect(),
        structs: ck.structs,
        enums: ck.enums,
        consts: ck.consts,
        var_types: ck.var_types,
        generic_structs: ck.generic_structs,
        check_info,
    })
}

fn item_name(item: &Item) -> &str {
    match item {
        Item::Fn(f) => &f.name,
        Item::Struct(s) => &s.name,
        Item::Enum(e) => &e.name,
        Item::Const(c) => &c.name,
        Item::Mod { name, .. } => name,
        // `impl`/`trait` items are expanded away before
        // typechecking; these arms only exist so the match is
        // exhaustive if one ever slips through.
        Item::Impl { .. } => "impl",
        Item::Trait { name, .. } => name,
    }
}

fn stmt_line(stmt: &Stmt) -> Option<usize> {
    match stmt {
        Stmt::Let { line, .. } => Some(*line),
        Stmt::LetTuple { line, .. } => Some(*line),
        Stmt::Return(_, line) => Some(*line),
        Stmt::Expr(_, _, line) => Some(*line),
        Stmt::Assign { line, .. } => Some(*line),
        Stmt::Break | Stmt::Continue => None,
    }
}

impl Checker {
    fn err<T>(&self, message: String) -> Result<T, TypeError> {
        let mut e = TypeError::new(message, self.cur_line, 1);
        e.file = self.cur_file.clone();
        Err(e)
    }

    fn err_at<T>(&self, message: String, line: usize) -> Result<T, TypeError> {
        let mut e = TypeError::new(message, line, 1);
        e.file = self.cur_file.clone();
        Err(e)
    }

    // ---------- program / registration ----------

    /// Module of the named item ("" when unknown / root). Used to
    /// set `cur_module` before checking that item, so `check_visible`
    /// can tell whether a name is being used from its own module.
    fn module_of(&self, name: &str) -> String {
        self.vis
            .get(name)
            .map(|v| v.module.clone())
            .unwrap_or_default()
    }

    /// Package of the named item ("" in single-file mode).
    fn package_of(&self, name: &str) -> String {
        self.vis
            .get(name)
            .map(|v| v.package.clone())
            .unwrap_or_default()
    }

    /// Set `cur_module` and `cur_package` before checking an item.
    fn set_cur_item(&mut self, name: &str) {
        self.cur_module = self.module_of(name);
        self.cur_package = self.package_of(name);
        self.cur_file = self.item_files.get(name).cloned();
    }

    /// The display name for an internal (mangled) name: the
    /// qualified name in project mode, the name itself otherwise.
    /// Diagnostics must show this, never a mangled name (§5.5).
    fn disp(&self, name: &str) -> String {
        self.display
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.to_string())
    }

    /// Is `first` the first segment of a module path of the current
    /// package? (Module paths are tried before package names, §5.3
    /// rule 4.)
    fn is_module_first_seg(&self, first: &str) -> bool {
        self.vis.values().any(|v| {
            v.package == self.cur_package
                && !v.module.is_empty()
                && v.module.split("::").next() == Some(first)
        })
    }

    /// The §5.3-rule-2 error for a qualified path whose first
    /// segment names a package that is not a dependency of the
    /// current package — or no package in the graph at all. Returns
    /// `None` when the first segment is not a package-like name
    /// (a module path, `std::...`, a type name, or single-file
    /// mode), in which case the caller's generic error applies.
    fn package_first_seg_error(&self, first: &str) -> Option<TypeError> {
        if self.cur_package.is_empty() {
            return None; // single-file mode: no packages
        }
        if first == "std" || first == self.cur_package {
            return None;
        }
        if !first
            .chars()
            .next()
            .map(|c| c.is_ascii_lowercase())
            .unwrap_or(false)
        {
            return None; // type names start uppercase
        }
        if self.is_module_first_seg(first) {
            return None;
        }
        let cur_orig = self
            .package_names
            .get(&self.cur_package)
            .cloned()
            .unwrap_or_else(|| self.cur_package.clone());
        // v4.3.1 (§3.3): an optional dependency that no enabled
        // feature turned on gets its own diagnostic.
        if self
            .pkg_disabled_deps
            .get(&self.cur_package)
            .map(|d| d.iter().any(|x| x == first))
            .unwrap_or(false)
        {
            return Some(TypeError::new(
                format!(
                    "package '{first}' is an optional dependency of '{cur_orig}' that is not enabled; enable it with a feature (dep:{first} in [features]) or gate this code with #[cfg(feature = \"...\")]"
                ),
                self.cur_line,
                1,
            ));
        }
        if let Some(orig) = self.package_names.get(first) {
            if self
                .pkg_deps
                .get(&self.cur_package)
                .map(|d| d.iter().any(|x| x == first))
                .unwrap_or(false)
            {
                return None; // a direct dependency: item genuinely unknown
            }
            Some(TypeError::new(
                format!(
                    "package '{orig}' is not a dependency of '{cur_orig}' (add it to [dependencies] in ferra.toml)"
                ),
                self.cur_line,
                1,
            ))
        } else {
            Some(TypeError::new(
                format!(
                    "package '{first}' is not a dependency of '{cur_orig}' (no such package in the dependency graph)"
                ),
                self.cur_line,
                1,
            ))
        }
    }

    /// Error unless `name` is visible from the module currently
    /// being checked: a non-`pub` item may only be used inside its
    /// own module (Phase 7), and in project mode a non-`pub` item
    /// may not be named from another package at all (§5.4).
    /// Builtins are not in `vis` and are always visible.
    fn check_visible(&self, name: &str) -> Result<(), TypeError> {
        if let Some(v) = self.vis.get(name) {
            // v2.0 package boundary: an item of another package is
            // visible only when `pub`. Prelude items (package "")
            // are always visible.
            if !v.package.is_empty()
                && !self.cur_package.is_empty()
                && v.package != self.cur_package
                && !v.public
            {
                let display = self.disp(name);
                let orig = self
                    .package_names
                    .get(&v.package)
                    .cloned()
                    .unwrap_or_else(|| v.package.clone());
                return Err(TypeError::new(
                    format!(
                        "'{display}' is private; it is defined in package '{orig}' but not marked 'pub'"
                    ),
                    self.cur_line,
                    1,
                ));
            }
            // Same-package module rule (Phase 7). Prelude items
            // (package "") called from a project package skip the
            // module rule: they are compiler builtins.
            let skip_module_rule = v.package.is_empty() && !self.cur_package.is_empty();
            if !skip_module_rule && v.module != self.cur_module && !v.public {
                let display = self.disp(name);
                return Err(TypeError::new(
                    format!(
                        "`{display}` is private to module `{}`; mark it `pub` to use it from another module",
                        v.module
                    ),
                    self.cur_line,
                    1,
                ));
            }
        }
        Ok(())
    }

    fn check_program(&mut self, prog: &Program) -> Result<(), TypeError> {
        // Pass 1: duplicate item names; collect struct/enum type names.
        let mut item_names: HashSet<&str> = HashSet::new();
        for item in &prog.items {
            // A `mod` item here means the program was not loaded
            // through the module loader (the CLI always loads it).
            if let Item::Mod { name, line } = item {
                return self.err_at(
                    format!(
                        "module `{name}` was not loaded; compile the root file so its `mod` items are resolved"
                    ),
                    *line,
                );
            }
            // `impl` items are expanded away before typechecking
            // (see `check_with_info`); reaching here means a caller
            // bypassed the expansion pass. `trait` declarations are
            // kept since v1.1 and registered below.
            if matches!(item, Item::Impl { .. }) {
                return self.err_at(
                    "internal error: `impl` item reached the type checker without expansion".to_string(),
                    1,
                );
            }
            let name = item_name(item);
            if !item_names.insert(name) {
                let line = match item {
                    Item::Fn(f) => f.line,
                    Item::Struct(s) => s.line,
                    Item::Enum(e) => e.line,
                    Item::Const(c) => c.line,
                    Item::Trait { line, .. } => *line,
                    Item::Impl { line, .. } => *line,
                    Item::Mod { line, .. } => *line,
                };
                return self.err_at(
                    format!("duplicate definition of `{}`", self.disp(name)),
                    line,
                );
            }
            // v4.8: the SIMD vector names are builtin types; a
            // user struct/enum may not shadow them.
            if matches!(item, Item::Struct(_) | Item::Enum(_))
                && simd_lane_ty(name).is_some()
            {
                let line = match item {
                    Item::Struct(s) => s.line,
                    Item::Enum(e) => e.line,
                    _ => 1,
                };
                return self.err_at(
                    format!(
                        "`{name}` is a builtin SIMD vector type and cannot be redefined"
                    ),
                    line,
                );
            }
            if matches!(item, Item::Struct(_) | Item::Enum(_)) {
                self.type_names.insert(name.to_string());
            }
        }
        // Pass 2: struct/enum definitions (field types resolved).
        for item in &prog.items {
            match item {
                Item::Struct(s) => {
                    self.set_cur_item(&s.name);
                    self.register_struct(s)?
                }
                Item::Enum(e) => {
                    self.set_cur_item(&e.name);
                    self.register_enum(e)?
                }
                _ => {}
            }
        }
        // Pass 2b (v1.1): trait declarations (method signatures).
        // Before function signatures, so trait bounds on generic
        // fns can be validated against them.
        for item in &prog.items {
            if let Item::Trait {
                name,
                methods,
                assoc_types,
                assoc_consts,
                line,
            } = item
            {
                self.set_cur_item(name);
                self.register_trait(name, methods, assoc_types, assoc_consts, *line)?;
            }
        }
        // Pass 2c (v4.0): struct/enum fields are registered in
        // pass 2, before the traits — so a `dyn Trait` field
        // could not be object-safety-checked there. Re-validate
        // every `dyn` inside a registered field type now that
        // all traits are known.
        for fields in self.structs.values() {
            for (_, ty) in fields {
                self.check_dyn_in_ty(ty)?;
            }
        }
        for variants in self.enums.values() {
            for (_, payloads) in variants {
                for ty in payloads {
                    self.check_dyn_in_ty(ty)?;
                }
            }
        }
        // Pass 3: function signatures.
        for item in &prog.items {
            if let Item::Fn(f) = item {
                self.set_cur_item(&f.name);
                self.register_fn(f)?;
            }
        }
        // Pass 4: const initializers.
        for item in &prog.items {
            if let Item::Const(c) = item {
                self.set_cur_item(&c.name);
                self.register_const(c)?;
            }
        }
        // v3.1.0 (§1.2): freestanding entry-point rules.
        if self.freestanding {
            let has_main = prog
                .items
                .iter()
                .any(|i| matches!(i, Item::Fn(f) if f.name == "main"));
            let has_kernel = prog
                .items
                .iter()
                .any(|i| matches!(i, Item::Fn(f) if f.name == "kernel_main"));
            if has_main && has_kernel {
                return self.err_at(
                    "freestanding program defines both main and kernel_main; define exactly one entry point"
                        .to_string(),
                    1,
                );
            }
            if !has_main && !has_kernel {
                return self.err_at(
                    "freestanding program has no entry point: define fn main() or fn kernel_main()"
                        .to_string(),
                    1,
                );
            }
            if has_main {
                if let Some(sig) = self.fns.get("main") {
                    if sig.ret != Ty::Unit {
                        return self.err_at(
                            format!(
                                "freestanding main must return (), not {}: there is no exit code to return to",
                                sig.ret
                            ),
                            1,
                        );
                    }
                    if !sig.params.is_empty() {
                        return self.err_at(
                            "freestanding main must take no parameters".to_string(),
                            1,
                        );
                    }
                }
            }
            if has_kernel {
                if let Some(sig) = self.fns.get("kernel_main") {
                    if sig.ret != Ty::Unit || !sig.params.is_empty() {
                        return self.err_at(
                            "kernel_main must have signature fn kernel_main() (no parameters, returns ())"
                                .to_string(),
                            1,
                        );
                    }
                }
            }
        }
        // v4.0: `async fn` is a compile error in freestanding
        // mode (§1.2).
        if self.freestanding && !prog.async_fns.is_empty() {
            return self.err_at(
                "async functions are not available in freestanding mode: the executor needs the hosted runtime"
                    .to_string(),
                1,
            );
        }
        // Pass 5: function bodies.
        for item in &prog.items {
            if let Item::Fn(f) = item {
                self.check_fn(f)?;
            }
        }
        Ok(())
    }

    /// Validate a `fn f<T, U>` / `struct S<T>` parameter list: no
    /// duplicates, and no name that already means a type (Phase 8).
    /// Returns the names as a set, for `resolve_type`.
    fn check_type_params(&self, params: &[String]) -> Result<HashSet<String>, TypeError> {
        let mut out = HashSet::new();
        for tp in params {
            if !out.insert(tp.clone()) {
                return Err(TypeError::new(
                    format!("duplicate type parameter `{tp}`"),
                    1, 1,
                ));
            }
            let builtin = IntTy::from_name(tp).is_some()
                || FloatTy::from_name(tp).is_some()
                || matches!(
                    tp.as_str(),
                    "bool" | "char" | "str" | "String" | "Vec" | "Box" | "Option"
                        | "Result" | "TcpListener" | "TcpStream" | "UdpSocket"
                )
                || self.type_names.contains(tp);
            if builtin {
                return Err(TypeError::new(
                    format!("type parameter `{tp}` conflicts with an existing type name"),
                    1, 1,
                ));
            }
        }
        Ok(out)
    }

    /// Validate a generic fn's type parameters with their trait
    /// bounds (v1.1): the same name checks as `check_type_params`,
    /// plus every bound must name a declared trait. Returns the
    /// names as a set and the bounds by name.
    fn check_fn_type_params(
        &self,
        params: &[TypeParam],
    ) -> Result<(HashSet<String>, HashMap<String, Vec<String>>), TypeError> {
        let names: Vec<String> = params.iter().map(|tp| tp.name.clone()).collect();
        let out = self.check_type_params(&names)?;
        let mut bounds: HashMap<String, Vec<String>> = HashMap::new();
        for tp in params {
            for b in &tp.bounds {
                if !self.traits.contains_key(b) {
                    return Err(TypeError::new(
                        format!(
                            "unknown trait `{b}` in bound of type parameter `{}`",
                            tp.name
                        ),
                        1, 1,
                    ));
                }
            }
            bounds.insert(tp.name.clone(), tp.bounds.clone());
        }
        Ok((out, bounds))
    }

    /// Register a trait declaration (v1.1): validate that every
    /// method takes `self` / `&self` / `&mut self` first, that
    /// method names are unique, and that the other parameter and
    /// return types name real types (checked with `Self` replaced
    /// by a dummy concrete type — the resolved types are
    /// discarded; only the error matters). The signatures are
    /// stored as parsed (with the `__Self` placeholder); each call
    /// site substitutes the receiver type in.
    ///
    /// v4.0: associated types / constants are registered too
    /// (constants must be `i32`, §3.3); a method's own type
    /// parameters (§5) are in scope for its signature; `Self::Item`
    /// in a signature stands for the impl's definition and is
    /// replaced by the dummy for validation, like `Self` itself.
    fn register_trait(
        &mut self,
        name: &str,
        methods: &[TraitMethod],
        assoc_types: &[String],
        assoc_consts: &[(String, Type)],
        line: usize,
    ) -> Result<(), TypeError> {
        self.type_params = HashSet::new();
        self.type_param_bounds = HashMap::new();
        // The trait itself is visible to its own methods' bounds
        // (`fn m<T: Show>` inside `trait Show`).
        self.traits.insert(name.to_string(), methods.to_vec());
        // v4.0: associated constants must be `i32` (§3.3).
        let mut assoc_const_tys: Vec<(String, Ty)> = Vec::new();
        for (cname, cty) in assoc_consts {
            let rt = self.resolve_type(cty).map_err(|mut e| {
                e.line = line;
                e
            })?;
            if rt != Ty::Int(IntTy::I32) {
                return Err(TypeError::new(
                    format!(
                        "associated constant `{cname}` of trait `{name}` must have type `i32`; found `{rt}`"
                    ),
                    line, 1,
                ));
            }
            assoc_const_tys.push((cname.clone(), rt));
        }
        self.trait_assoc.insert(
            name.to_string(),
            (assoc_types.to_vec(), assoc_const_tys),
        );
        let dummy = Type::Named("i32".to_string(), vec![]);
        let assoc_dummy: Vec<(String, Type)> = assoc_types
            .iter()
            .map(|n| (n.clone(), dummy.clone()))
            .collect();
        let mut seen: HashSet<&str> = HashSet::new();
        for m in methods {
            if !seen.insert(m.name.as_str()) {
                return Err(TypeError::new(
                    format!("duplicate method `{}` in trait `{name}`", m.name),
                    line, 1,
                ));
            }
            match m.params.first() {
                Some(p) if self_kind_of(&p.ty).is_some() => {}
                _ => {
                    return Err(TypeError::new(
                        format!(
                            "trait method `{}` of trait `{name}` must take `self`, `&self` or `&mut self` as its first parameter",
                            m.name
                        ),
                        line, 1,
                    ));
                }
            }
            // v4.0: a generic trait method's own type parameters
            // are in scope for its signature (§5).
            let (tps, bounds) =
                self.check_fn_type_params(&m.type_params).map_err(|mut e| {
                    e.line = line;
                    e
                })?;
            self.type_params = tps;
            self.type_param_bounds = bounds;
            for p in &m.params {
                let t = subst_self_assoc_ty(&subst_self_ty(&p.ty, &dummy), &assoc_dummy);
                if let Some(it) = type_contains_impl_trait(&t) {
                    return Err(TypeError::new(
                        format!("`impl {it}` is only allowed as a function return type"),
                        line, 1,
                    ));
                }
                self.resolve_type(&t).map_err(|mut e| {
                    e.line = line;
                    e
                })?;
            }
            if let Some(ret) = &m.ret {
                let t = subst_self_assoc_ty(&subst_self_ty(ret, &dummy), &assoc_dummy);
                if let Some(it) = type_contains_impl_trait(&t) {
                    return Err(TypeError::new(
                        format!("`impl {it}` is only allowed as a function return type"),
                        line, 1,
                    ));
                }
                self.resolve_type(&t).map_err(|mut e| {
                    e.line = line;
                    e
                })?;
            }
        }
        self.traits.insert(name.to_string(), methods.to_vec());
        Ok(())
    }

    /// v4.0: validate every `dyn Trait` inside a resolved type —
    /// the trait must be declared and object-safe (§2.3). Used for
    /// struct/enum fields, whose types are resolved before the
    /// traits (pass 2c).
    fn check_dyn_in_ty(&self, ty: &Ty) -> Result<(), TypeError> {
        match ty {
            Ty::Dyn(name) => {
                let Some(methods) = self.traits.get(name) else {
                    return Err(TypeError::new(
                        format!("`dyn {name}` requires trait `{name}` to be declared"),
                        1, 1,
                    ));
                };
                if let Some((m, reason)) =
                    Self::object_safety_violation(methods)
                {
                    return Err(TypeError::new(
                        format!(
                            "trait `{name}` is not object-safe and cannot be used as `dyn {name}`: method `{m}` {reason}"
                        ),
                        1, 1,
                    ));
                }
                Ok(())
            }
            Ty::Array(inner, _)
            | Ty::Slice(inner)
            | Ty::Vec(inner)
            | Ty::Box(inner)
            | Ty::Range(inner) => self.check_dyn_in_ty(inner),
            Ty::Ref { inner, .. } | Ty::RawPtr { inner, .. } => {
                self.check_dyn_in_ty(inner)
            }
            Ty::Tuple(elems) | Ty::Named(_, elems) => {
                for e in elems {
                    self.check_dyn_in_ty(e)?;
                }
                Ok(())
            }
            Ty::ImplTrait(_, concrete) => {
                if let Some(c) = concrete {
                    self.check_dyn_in_ty(c)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// v4.0: the first object-safety violation in a trait (§2.3),
    /// as (method, reason), or `None` when the trait is
    /// object-safe. The reasons are the §2.4 strings.
    fn object_safety_violation(methods: &[TraitMethod]) -> Option<(String, &'static str)> {
        for m in methods {
            match m.params.first().and_then(|p| self_kind_of(&p.ty)) {
                Some(SelfKind::Ref) | Some(SelfKind::RefMut) => {}
                _ => {
                    return Some((m.name.clone(), "takes `self` by value"));
                }
            }
            if !m.type_params.is_empty() {
                return Some((m.name.clone(), "is generic"));
            }
            for p in m.params.iter().skip(1) {
                if type_mentions_self(&p.ty) {
                    return Some((
                        m.name.clone(),
                        "mentions `Self` in its signature",
                    ));
                }
                if type_mentions_assoc(&p.ty) {
                    return Some((
                        m.name.clone(),
                        "mentions an associated type in its signature",
                    ));
                }
            }
            if let Some(ret) = &m.ret {
                if type_mentions_self(ret) {
                    return Some((
                        m.name.clone(),
                        "mentions `Self` in its signature",
                    ));
                }
                if type_mentions_assoc(ret) {
                    return Some((
                        m.name.clone(),
                        "mentions an associated type in its signature",
                    ));
                }
            }
        }
        None
    }

    /// v4.0: `types_match_or_coerce`, plus the `dyn Trait`
    /// coercion: a concrete single-slot value implementing `T`
    /// coerces to `dyn T` (§2.5). Used at every value-flow check
    /// site (let annotations, call arguments, returns, struct
    /// fields).
    fn types_match_c(&self, actual: &Ty, expected: &Ty) -> bool {
        if types_match_or_coerce(actual, expected) {
            return true;
        }
        match expected {
            Ty::Dyn(tr) => self.dyn_coercion_ok(actual, tr),
            _ => false,
        }
    }

    /// v4.0 (§2.4): when a value fails to flow into a `dyn Trait`
    /// position because the coercion does not apply, the error
    /// names the coercion, not the generic mismatch. A multi-slot
    /// value (or a reference) gets the doc's message; a
    /// single-slot value that simply does not implement the trait
    /// gets the implementation reason. `None` when this is not a
    /// failed `dyn` coercion.
    fn dyn_coercion_error(&self, actual: &Ty, expected: &Ty) -> Option<String> {
        match expected {
            Ty::Dyn(tr) if !self.dyn_coercion_ok(actual, tr) => {
                if !ty_is_single_slot(actual) || contains_ref(actual) {
                    Some(format!(
                        "cannot coerce `{actual}` to `dyn {tr}`: only single-slot values can be a trait object"
                    ))
                } else {
                    Some(format!(
                        "cannot coerce `{actual}` to `dyn {tr}`: type `{actual}` does not implement trait `{tr}`"
                    ))
                }
            }
            _ => None,
        }
    }

    /// v4.0: does a value of type `actual` coerce to `dyn Trait`?
    /// Only a concrete single-slot, reference-free value whose
    /// type implements the trait (§2.5).
    fn dyn_coercion_ok(&self, actual: &Ty, tr: &str) -> bool {
        if matches!(actual, Ty::Dyn(_) | Ty::ImplTrait(_, _)) {
            return false;
        }
        if contains_ref(actual) {
            return false;
        }
        if !ty_is_single_slot(actual) {
            return false;
        }
        let Some(ast) = crate::traits::ty_to_ast(actual) else {
            return false;
        };
        self.trait_impls
            .iter()
            .any(|imp| imp.trait_name == tr && imp.target == ast)
    }

    /// v4.0: the trait name when a resolved type is (or contains)
    /// an `impl Trait` type, or `None`.
    fn ty_contains_impl_trait(ty: &Ty) -> Option<String> {
        match ty {
            Ty::ImplTrait(name, _) => Some(name.clone()),
            Ty::Array(inner, _)
            | Ty::Slice(inner)
            | Ty::Vec(inner)
            | Ty::Box(inner)
            | Ty::Range(inner) => Self::ty_contains_impl_trait(inner),
            Ty::Ref { inner, .. } | Ty::RawPtr { inner, .. } => {
                Self::ty_contains_impl_trait(inner)
            }
            Ty::Tuple(elems) | Ty::Named(_, elems) => {
                elems.iter().find_map(Self::ty_contains_impl_trait)
            }
            _ => None,
        }
    }

    /// v4.0: record one return type of a function declared
    /// `-> impl Trait` (§8.5.1). All returns must be one
    /// concrete single-slot type implementing the trait.
    fn note_impl_return(&mut self, t: Ty, tr: &str) -> Result<(), TypeError> {
        if t == Ty::Error || t == Ty::Never {
            return Ok(());
        }
        // v4.0: returning another `impl Trait` value passes its
        // concrete type through (§8.5.1) — when the producer has
        // already been checked. A forward reference cannot be
        // resolved yet, so it is an error naming the ordering.
        if let Ty::ImplTrait(tr2, concrete) = &t {
            if tr2 != tr {
                return self.err(format!(
                    "function `{}` returns `impl {tr}` but `{t}` does not implement `{tr}`",
                    self.disp(&self.cur_fn)
                ));
            }
            return match concrete {
                Some(c) => self.note_impl_return((**c).clone(), tr),
                None => self.err(format!(
                    "function `{}` returns `impl {tr}` but the concrete type of the returned value is not known yet; define the function producing it before this one",
                    self.disp(&self.cur_fn)
                )),
            };
        }
        if !ty_is_single_slot(&t) {
            return self.err(format!(
                "function `{}` returns `impl {tr}` but `{t}` is not a single-slot type",
                self.disp(&self.cur_fn)
            ));
        }
        match &self.impl_concrete_cur {
            Some(prev) => {
                if *prev != t {
                    return self.err(format!(
                        "function `{}` returns `impl {tr}` but its returns have different types: `{prev}` and `{t}`",
                        self.disp(&self.cur_fn)
                    ));
                }
            }
            None => {
                if !self.impl_trait_check(&t, tr) {
                    return self.err(format!(
                        "function `{}` returns `impl {tr}` but `{t}` does not implement `{tr}`",
                        self.disp(&self.cur_fn)
                    ));
                }
                self.impl_concrete_cur = Some(t);
            }
        }
        Ok(())
    }

    /// v4.0: does type `t` implement trait `tr`? A type parameter
    /// implements it when bounded by it; a concrete type when a
    /// recorded impl matches.
    fn impl_trait_check(&self, t: &Ty, tr: &str) -> bool {
        if let Ty::Named(name, args) = t {
            if args.is_empty() && self.type_params.contains(name) {
                return self
                    .type_param_bounds
                    .get(name)
                    .map(|b| b.iter().any(|x| x == tr))
                    .unwrap_or(false);
            }
        }
        let Some(ast) = crate::traits::ty_to_ast(t) else {
            return false;
        };
        self.trait_impls
            .iter()
            .any(|imp| imp.trait_name == tr && imp.target == ast)
    }

    fn register_struct(&mut self, s: &StructItem) -> Result<(), TypeError> {
        self.type_params = self.check_type_params(&s.type_params)?;
        if !s.type_params.is_empty() {
            self.generic_structs
                .insert(s.name.clone(), s.type_params.clone());
        }
        let mut seen: HashSet<&str> = HashSet::new();
        let mut fields = Vec::new();
        for (fname, fty) in &s.fields {
            if !seen.insert(fname.as_str()) {
                return Err(TypeError::new(
                    format!("duplicate field `{fname}` in struct `{}`", s.name),
                    1, 1,
                ));
            }
            let rt = self.resolve_type(fty)?;
            if let Some(it) = Self::ty_contains_impl_trait(&rt) {
                return Err(TypeError::new(
                    format!("`impl {it}` is only allowed as a function return type"),
                    1, 1,
                ));
            }
            if contains_bare_str(&rt) {
                return Err(TypeError::new(
                    format!(
                        "field `{fname}` of struct `{}` has unsized type `{rt}`; use `&str` instead of `str`",
                        s.name
                    ),
                    1, 1,
                ));
            }
            if contains_ref(&rt) {
                return Err(TypeError::new(
                    format!(
                        "struct `{}` cannot hold a reference in field `{fname}` (references in structs are forbidden in v1, SPEC §5.5)",
                        s.name
                    ),
                    1, 1,
                ));
            }
            fields.push((fname.clone(), rt));
        }
        self.structs.insert(s.name.clone(), fields);
        Ok(())
    }

    fn register_enum(&mut self, e: &EnumItem) -> Result<(), TypeError> {
        // Enums are not generic in v1.0: no type parameters in scope.
        self.type_params = HashSet::new();
        self.type_param_bounds = HashMap::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut variants = Vec::new();
        for v in &e.variants {
            if !seen.insert(v.name.as_str()) {
                return Err(TypeError::new(
                    format!("duplicate variant `{}` in enum `{}`", v.name, e.name),
                    1, 1,
                ));
            }
            let mut fields = Vec::new();
            for fty in &v.fields {
                let rt = self.resolve_type(fty)?;
                if let Some(it) = Self::ty_contains_impl_trait(&rt) {
                    return Err(TypeError::new(
                        format!("`impl {it}` is only allowed as a function return type"),
                        1, 1,
                    ));
                }
                if contains_bare_str(&rt) {
                    return Err(TypeError::new(
                        format!(
                            "variant `{}` of enum `{}` has unsized type `{rt}`; use `&str` instead of `str`",
                            v.name, e.name
                        ),
                        1, 1,
                    ));
                }
                if contains_ref(&rt) {
                    return Err(TypeError::new(
                        format!(
                            "enum `{}` cannot hold a reference in variant `{}` (references in enums are forbidden in v1, SPEC §5.5)",
                            e.name, v.name
                        ),
                        1, 1,
                    ));
                }
                fields.push(rt);
            }
            variants.push((v.name.clone(), fields));
        }
        self.enums.insert(e.name.clone(), variants);
        Ok(())
    }

    fn register_fn(&mut self, f: &FnItem) -> Result<(), TypeError> {
        let (tps, bounds) = self.check_fn_type_params(&f.type_params)?;
        self.type_params = tps;
        self.type_param_bounds = bounds;
        let mut params = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for p in &f.params {
            if !seen.insert(p.name.as_str()) {
                return Err(TypeError::new(
                    format!("duplicate parameter `{}` in function `{}`", p.name, f.name),
                    f.line,
                    f.col,
                ));
            }
            let rt = self.resolve_type(&p.ty)?;
            if let Some(it) = Self::ty_contains_impl_trait(&rt) {
                return Err(TypeError::new(
                    format!("`impl {it}` is only allowed as a function return type"),
                    f.line,
                    f.col,
                ));
            }
            if contains_bare_str(&rt) {
                return Err(TypeError::new(
                    format!(
                        "parameter `{}` of function `{}` has unsized type `{rt}`; use `&str` instead of `str`",
                        p.name, f.name
                    ),
                    f.line,
                    f.col,
                ));
            }
            params.push((p.name.clone(), rt));
        }
        let ret = match &f.ret {
            Some(t) => self.resolve_type(t)?,
            None => Ty::Unit,
        };
        // v4.0: an async body (`__async_body_f`) follows the
        // `spawn` rules for its parameters and return type
        // (§1.2), with the §1.4 messages, checked here at
        // declaration time so an uncalled async fn still errors.
        if let Some(async_name) = f.name.strip_prefix("__async_body_") {
            if self.async_fns.contains_key(async_name) {
                for (_, pty) in params.iter() {
                    if contains_ref(pty) {
                        return Err(TypeError::new(
                            format!(
                                "async function `{async_name}` must take single-slot `Send` arguments; type `{pty}` contains a reference"
                            ),
                            f.line, f.col,
                        ));
                    }
                    if !ty_is_send(
                        pty,
                        &self.structs,
                        &self.enums,
                        &self.generic_structs,
                    ) {
                        return Err(TypeError::new(
                            format!(
                                "async function `{async_name}` must take single-slot `Send` arguments; type `{pty}` is not Send"
                            ),
                            f.line, f.col,
                        ));
                    }
                    if !ty_is_single_slot(pty) {
                        return Err(TypeError::new(
                            format!(
                                "async function `{async_name}` must take single-slot `Send` arguments; type `{pty}` cannot be sent to another thread: only single-slot values can cross a thread boundary"
                            ),
                            f.line, f.col,
                        ));
                    }
                }
                if contains_ref(&ret) {
                    return Err(TypeError::new(
                        format!(
                            "async function `{async_name}` cannot return a borrowed value: type `{ret}` contains a reference"
                        ),
                        f.line, f.col,
                    ));
                }
                if !ty_is_send(
                    &ret,
                    &self.structs,
                    &self.enums,
                    &self.generic_structs,
                ) {
                    return Err(TypeError::new(
                        format!(
                            "async function `{async_name}` cannot return type `{ret}`: type `{ret}` is not Send"
                        ),
                        f.line, f.col,
                    ));
                }
                if !ty_is_single_slot(&ret) {
                    return Err(TypeError::new(
                        format!(
                            "async function `{async_name}` cannot return type `{ret}`: type `{ret}` cannot be sent to another thread: only single-slot values can cross a thread boundary"
                        ),
                        f.line, f.col,
                    ));
                }
            }
        }
        if contains_bare_str(&ret) {
            return Err(TypeError::new(
                format!(
                    "function `{}` has unsized return type `{ret}`; use `&str` instead of `str`",
                    f.name
                ),
                f.line,
                f.col,
            ));
        }
        self.fns.insert(
            f.name.clone(),
            FnSig {
                params,
                ret,
                is_unsafe: f.is_unsafe,
                type_params: f.type_params.clone(),
            },
        );
        Ok(())
    }

    fn register_const(&mut self, c: &ConstItem) -> Result<(), TypeError> {
        // Consts are not generic in v1.0: no type parameters in scope.
        self.type_params = HashSet::new();
        self.type_param_bounds = HashMap::new();
        self.cur_line = 1;
        self.cur_ret = Ty::Unit;
        self.scopes.clear();
        let ann = match &c.ty {
            Some(t) => Some(self.resolve_type(t)?),
            None => None,
        };
        let vt = self.infer(&c.value, ann.as_ref())?;
        // v4.8: const initializers are literal-only; a SIMD
        // vector const has no literal form in v4.8.
        if simd_of_ty(&vt).is_some() {
            return Err(TypeError::new(
                format!(
                    "const `{}` of SIMD vector type `{vt}` is not supported in v4.8; construct the vector with `splat`/`new` at the use site",
                    c.name
                ),
                c.line,
                1,
            ));
        }
        if let Some(a) = &ann {
            if !types_match(&vt, a) {
                return Err(TypeError::new(
                    format!(
                        "mismatched types in const `{}`: expected `{a}`, found `{vt}`",
                        c.name
                    ),
                    1, 1,
                ));
            }
            self.consts.insert(c.name.clone(), a.clone());
        } else {
            self.consts.insert(c.name.clone(), vt);
        }
        Ok(())
    }

    // ---------- type resolution ----------

    fn resolve_type(&self, t: &Type) -> Result<Ty, TypeError> {
        match t {
            Type::Unit => Ok(Ty::Unit),
            Type::Ref { mutable, inner } => Ok(Ty::Ref {
                mutable: *mutable,
                inner: Box::new(self.resolve_type(inner)?),
            }),
            Type::RawPtr { mutable, inner } => {
                let inner = self.resolve_type(inner)?;
                // v4.8: a raw pointer to a two-slot vector has no
                // defined load/store width in v4.8 (V4.8.md §0).
                if simd_of_ty(&inner).is_some() {
                    return Err(TypeError::new(
                        format!(
                            "raw pointers to SIMD vector type `{inner}` are not supported in v4.8"
                        ),
                        1, 1,
                    ));
                }
                Ok(Ty::RawPtr {
                    mutable: *mutable,
                    inner: Box::new(inner),
                })
            }
            Type::Array { inner, size } => {
                let inner = self.resolve_type(inner)?;
                // v4.8: array elements are single-slot; a vector
                // element is two slots (V4.8.md §0).
                if simd_of_ty(&inner).is_some() {
                    return Err(TypeError::new(
                        format!(
                            "arrays of SIMD vector type `{inner}` are not supported in v4.8; use a struct with vector fields or load/store a lane slice"
                        ),
                        1, 1,
                    ));
                }
                Ok(Ty::Array(Box::new(inner), *size))
            }
            Type::Slice(inner) => Ok(Ty::Slice(Box::new(self.resolve_type(inner)?))),
            Type::Tuple(tys) => {
                let mut out = Vec::with_capacity(tys.len());
                for ty in tys {
                    out.push(self.resolve_type(ty)?);
                }
                Ok(Ty::Tuple(out))
            }
            // v4.0: `dyn Trait` — the trait must be declared and
            // object-safe (§2.3/§2.4).
            Type::Dyn(name) => {
                // v4.0: `dyn Trait` needs the hosted runtime
                // (the arena allocator + the vtable initializer
                // run at startup), so it is a compile error in
                // freestanding mode — like `async fn` and
                // `Condvar` (§7).
                if self.freestanding {
                    return Err(TypeError::new(
                        format!(
                            "`dyn {name}` is not available in freestanding mode: trait objects need the hosted runtime"
                        ),
                        1, 1,
                    ));
                }
                let Some(methods) = self.traits.get(name) else {
                    return Err(TypeError::new(
                        format!("`dyn {name}` requires trait `{name}` to be declared"),
                        1, 1,
                    ));
                };
                if let Some((m, reason)) =
                    Self::object_safety_violation(methods)
                {
                    return Err(TypeError::new(
                        format!(
                            "trait `{name}` is not object-safe and cannot be used as `dyn {name}`: method `{m}` {reason}"
                        ),
                        1, 1,
                    ));
                }
                Ok(Ty::Dyn(name.clone()))
            }
            // v4.0: `impl Trait` — the trait must be declared.
            // Position rules (return position only, §8.5.1) are
            // enforced by the callers that resolve a type in a
            // non-return position (register_fn params, struct /
            // enum fields, trait method signatures, let
            // annotations).
            Type::ImplTrait(name) => {
                if !self.traits.contains_key(name) {
                    return Err(TypeError::new(
                        format!(
                            "`impl {name}` requires trait `{name}` to be declared"
                        ),
                        1, 1,
                    ));
                }
                Ok(Ty::ImplTrait(name.clone(), None))
            }
            // v4.11: `fn(T, U) -> R` closure/function value type
            // (docs/design/V4.11.md §2.2/§2.3): parameters and
            // return must be single-slot (a type parameter is
            // allowed here and checked at the closure literal).
            Type::Fn { params, ret } => {
                let mut out = Vec::with_capacity(params.len());
                for p in params {
                    let t = self.resolve_type(p)?;
                    if !ty_is_single_slot(&t)
                        && !matches!(&t, Ty::Named(n, a) if a.is_empty() && self.type_params.contains(n))
                    {
                        return Err(TypeError::new(
                            format!(
                                "closure parameter type `{t}` is not supported: closure parameters must be single-slot types (integers, floats, bool, char, String, Vec, Box, &str, dyn, fn, Option/Result); box the value or pass a reference"
                            ),
                            1, 1,
                        ));
                    }
                    out.push(t);
                }
                let r = self.resolve_type(ret)?;
                if !ty_is_single_slot(&r)
                    && !matches!(&r, Ty::Named(n, a) if a.is_empty() && self.type_params.contains(n))
                {
                    return Err(TypeError::new(
                        format!(
                            "closure return type `{r}` is not supported: closure returns must be single-slot types; box the value"
                        ),
                        1, 1,
                    ));
                }
                Ok(Ty::Fn(out, Box::new(r)))
            }
            Type::Named(name, args) => {
                if let Some(it) = IntTy::from_name(name) {
                    if !args.is_empty() {
                        return Err(TypeError::new(
                            format!("type `{name}` does not take generic arguments"),
                            1, 1,
                        ));
                    }
                    return Ok(Ty::Int(it));
                }
                if let Some(ft) = FloatTy::from_name(name) {
                    if !args.is_empty() {
                        return Err(TypeError::new(
                            format!("type `{name}` does not take generic arguments"),
                            1, 1,
                        ));
                    }
                    return Ok(Ty::Float(ft));
                }
                // v4.8: builtin SIMD vector types (V4.8.md §1).
                if simd_lane_ty(name).is_some() {
                    if !args.is_empty() {
                        return Err(TypeError::new(
                            format!("type `{name}` does not take generic arguments"),
                            1, 1,
                        ));
                    }
                    return Ok(Ty::Named(name.clone(), vec![]));
                }
                match name.as_str() {
                    "bool" | "char" | "str" | "String" => {
                        if !args.is_empty() {
                            return Err(TypeError::new(
                                format!("type `{name}` does not take generic arguments"),
                                1, 1,
                            ));
                        }
                        Ok(match name.as_str() {
                            "bool" => Ty::Bool,
                            "char" => Ty::Char,
                            "str" => Ty::Str,
                            _ => Ty::String,
                        })
                    }
                    "Vec" => {
                        if args.len() != 1 {
                            return Err(TypeError::new(
                                format!("type `Vec` takes 1 type argument, got {}", args.len()),
                                1, 1,
                            ));
                        }
                        let inner = self.resolve_type(&args[0])?;
                        if simd_of_ty(&inner).is_some() {
                            return Err(TypeError::new(
                                format!(
                                    "`Vec<{inner}>` is not supported in v4.8: Vec elements are single-slot and a SIMD vector is two slots; store lanes in a `Vec` of the lane type and use `load`/`store`"
                                ),
                                1, 1,
                            ));
                        }
                        Ok(Ty::Vec(Box::new(inner)))
                    }
                    "Box" => {
                        if args.len() != 1 {
                            return Err(TypeError::new(
                                format!("type `Box` takes 1 type argument, got {}", args.len()),
                                1, 1,
                            ));
                        }
                        let inner = self.resolve_type(&args[0])?;
                        if simd_of_ty(&inner).is_some() {
                            return Err(TypeError::new(
                                format!(
                                    "`Box<{inner}>` is not supported in v4.8: Box holds a single-slot value and a SIMD vector is two slots"
                                ),
                                1, 1,
                            ));
                        }
                        Ok(Ty::Box(Box::new(inner)))
                    }
                    "Option" => {
                        if args.len() != 1 {
                            return Err(TypeError::new(
                                format!(
                                    "type `Option` takes 1 type argument, got {}",
                                    args.len()
                                ),
                                1, 1,
                            ));
                        }
                        let inner = self.resolve_type(&args[0])?;
                        if simd_of_ty(&inner).is_some() {
                            return Err(TypeError::new(
                                format!(
                                    "`Option<{inner}>` is not supported in v4.8: Option payloads are single-slot and a SIMD vector is two slots"
                                ),
                                1, 1,
                            ));
                        }
                        Ok(Ty::Named("Option".to_string(), vec![inner]))
                    }
                    "Result" => {
                        if args.len() != 2 {
                            return Err(TypeError::new(
                                format!(
                                    "type `Result` takes 2 type arguments, got {}",
                                    args.len()
                                ),
                                1, 1,
                            ));
                        }
                        let ok = self.resolve_type(&args[0])?;
                        let err = self.resolve_type(&args[1])?;
                        for inner in [&ok, &err] {
                            if simd_of_ty(inner).is_some() {
                                return Err(TypeError::new(
                                    format!(
                                        "`Result` with SIMD vector type `{inner}` is not supported in v4.8: Result payloads are single-slot and a SIMD vector is two slots"
                                    ),
                                    1, 1,
                                ));
                            }
                        }
                        Ok(Ty::Named("Result".to_string(), vec![ok, err]))
                    }
                    // B0c (G-10): `HashMap<String, V>` — a
                    // string-keyed map (see SPEC §8). Keys are
                    // always `String`; values are `i32`/`bool`/
                    // `String` (any integer type, which shares one
                    // slot) or, since v1.1, `f64`/`f32` (also one
                    // slot). Like `Option`/`Result` it is a
                    // `Ty::Named` type, so it is `Move` (not `Copy`)
                    // and flows through generic substitution
                    // unchanged.
                    "HashMap" => {
                        if args.len() != 2 {
                            return Err(TypeError::new(
                                format!(
                                    "type `HashMap` takes 2 type arguments, got {}",
                                    args.len()
                                ),
                                1, 1,
                            ));
                        }
                        let key = self.resolve_type(&args[0])?;
                        if key != Ty::String {
                            return Err(TypeError::new(
                                format!(
                                    "`HashMap` keys must be `String`, found `{key}`"
                                ),
                                1, 1,
                            ));
                        }
                        let value = self.resolve_type(&args[1])?;
                        match &value {
                            // v4.11: closure values are one slot
                            // and drop with the map.
                            Ty::Int(_) | Ty::Bool | Ty::String | Ty::Float(_)
                            | Ty::Fn(_, _) => {
                                Ok(Ty::Named(
                                    "HashMap".to_string(),
                                    vec![Ty::String, value],
                                ))
                            }
                            _ => Err(TypeError::new(
                                format!(
                                    "`HashMap<String, {value}>` values must be an integer, `bool`, `String`, `f64`/`f32` or a `fn` type; use an index into a `Vec` for other value types"
                                ),
                                1, 1,
                            )),
                        }
                    }
                    // v1.2: `Mutex<T>` / `MutexGuard<T>` /
                    // `JoinHandle<T>` (see docs/design/V1.2.md). The protected
                    // value / guard payload must be an integer,
                    // `bool`, `char`, `f32`/`f64` or `String`; a
                    // handle's `T` must be a single-slot type.
                    "Mutex" | "MutexGuard" => {
                        if args.len() != 1 {
                            return Err(TypeError::new(
                                format!(
                                    "type `{name}` takes 1 type argument, got {}",
                                    args.len()
                                ),
                                1, 1,
                            ));
                        }
                        let inner = self.resolve_type(&args[0])?;
                        if !ty_mutex_inner_ok(&inner) {
                            return Err(TypeError::new(
                                format!(
                                    "type `{name}<{inner}>` is not supported in v1.2: a mutex can only protect an integer, `bool`, `char`, `f32`/`f64` or `String` value"
                                ),
                                1, 1,
                            ));
                        }
                        Ok(Ty::Named(name.clone(), vec![inner]))
                    }
                    "JoinHandle" => {
                        if args.len() != 1 {
                            return Err(TypeError::new(
                                format!(
                                    "type `JoinHandle` takes 1 type argument, got {}",
                                    args.len()
                                ),
                                1, 1,
                            ));
                        }
                        let inner = self.resolve_type(&args[0])?;
                        if !ty_is_single_slot(&inner) {
                            return Err(TypeError::new(
                                format!(
                                    "type `JoinHandle<{inner}>` is not supported in v1.2: only single-slot values can cross a thread boundary"
                                ),
                                1, 1,
                            ));
                        }
                        Ok(Ty::Named(name.clone(), vec![inner]))
                    }
                    // v1.3: `Sender<T>` / `Receiver<T>` (see
                    // docs/design/V1.3.md §4.4 site 1). `T` must contain no
                    // reference, be `Send`, and fit in one slot —
                    // checked in that order.
                    "Sender" | "Receiver" => {
                        if args.len() != 1 {
                            return Err(TypeError::new(
                                format!(
                                    "type `{name}` takes 1 type argument, got {}",
                                    args.len()
                                ),
                                1, 1,
                            ));
                        }
                        let inner = self.resolve_type(&args[0])?;
                        if let Some(msg) = channel_payload_error(
                            &inner,
                            &self.structs,
                            &self.enums,
                            &self.generic_structs,
                        ) {
                            return Err(TypeError::new(msg, 1, 1));
                        }
                        Ok(Ty::Named(name.clone(), vec![inner]))
                    }
                    // v3.2: `AtomicBool` / `AtomicI32` /
                    // `AtomicUsize` (docs/design/V3.2.md §1) —
                    // concrete types, no type arguments. The
                    // `std::sync::atomic::` path is accepted in
                    // type position too, and normalises to the
                    // bare name (the socket precedent above).
                    "AtomicBool" | "AtomicI32" | "AtomicUsize"
                    | "std::sync::atomic::AtomicBool"
                    | "std::sync::atomic::AtomicI32"
                    | "std::sync::atomic::AtomicUsize" => {
                        if !args.is_empty() {
                            return Err(TypeError::new(
                                format!(
                                    "type `{name}` does not take generic arguments"
                                ),
                                1, 1,
                            ));
                        }
                        let bare = name
                            .rsplit("::")
                            .next()
                            .unwrap_or(name)
                            .to_string();
                        Ok(Ty::Named(bare, vec![]))
                    }
                    // v4.0: `Condvar` (docs/design/V4.0.md §6) — a
                    // concrete type, no type arguments. The
                    // `std::sync::` path is accepted in type
                    // position too, and normalises to the bare
                    // name (the socket precedent above). `Copy`,
                    // single-slot, `Send`, not `Sync`.
                    "Condvar" | "std::sync::Condvar" => {
                        if !args.is_empty() {
                            return Err(TypeError::new(
                                format!(
                                    "type `{name}` does not take generic arguments"
                                ),
                                1, 1,
                            ));
                        }
                        Ok(Ty::Named("Condvar".to_string(), vec![]))
                    }
                    // `std::net` (docs/design/NET.md §1.1–§1.3): the socket
                    // handles. Bare names (`TcpListener`), like
                    // `Mutex` / `Sender`; the `std::net::` path
                    // is accepted in type position too, and
                    // normalises to the bare name. No type
                    // arguments; `Move`, single-slot, `Send`,
                    // not `Sync`, not `Copy`.
                    "TcpListener" | "TcpStream" | "UdpSocket"
                    | "std::net::TcpListener" | "std::net::TcpStream"
                    | "std::net::UdpSocket" => {
                        if !args.is_empty() {
                            return Err(TypeError::new(
                                format!(
                                    "type `{name}` does not take generic arguments"
                                ),
                                1, 1,
                            ));
                        }
                        let bare = name
                            .rsplit("::")
                            .next()
                            .unwrap_or(name)
                            .to_string();
                        Ok(Ty::Named(bare, vec![]))
                    }
                    _ => {
                        // v4.0: associated-type projections
                        // (`T::Item` / `Concrete::Item`, §3). A
                        // single `A::B` name where `B` has no
                        // further `::` — multi-segment paths
                        // (`pkg::Type`, `std::net::TcpListener`)
                        // fall through to the rules below.
                        if let Some((base, assoc)) = name.split_once("::") {
                            if !assoc.contains("::") && args.is_empty() {
                                if base == "Self" {
                                    return Err(TypeError::new(
                                        format!(
                                            "`Self::{assoc}` is only valid inside a trait or impl"
                                        ),
                                        1, 1,
                                    ));
                                }
                                // `T::Item` where `T` is a type
                                // parameter: opaque, valid only
                                // when a bound declares `Item`.
                                if self.type_params.contains(base) {
                                    let bounds = self
                                        .type_param_bounds
                                        .get(base)
                                        .cloned()
                                        .unwrap_or_default();
                                    for b in &bounds {
                                        if let Some((types, _)) =
                                            self.trait_assoc.get(b)
                                        {
                                            if types.iter().any(|n| n == assoc) {
                                                return Ok(Ty::Named(
                                                    format!("{base}::{assoc}"),
                                                    vec![],
                                                ));
                                            }
                                        }
                                    }
                                    return Err(TypeError::new(
                                        format!(
                                            "`{base}` has no bound declaring associated type `{assoc}`"
                                        ),
                                        1, 1,
                                    ));
                                }
                                // `Concrete::Item`: the impl's
                                // definition, looked up in the
                                // recorded impls.
                                if self.type_names.contains(base) {
                                    let target =
                                        Type::Named(base.to_string(), vec![]);
                                    let mut saw_impl = false;
                                    for imp in &self.trait_impls {
                                        if imp.target != target {
                                            continue;
                                        }
                                        saw_impl = true;
                                        if let Some((_, def)) = imp
                                            .assoc_types
                                            .iter()
                                            .find(|(n, _)| n == assoc)
                                        {
                                            return self.resolve_type(def);
                                        }
                                    }
                                    if saw_impl {
                                        let tr = self
                                            .trait_impls
                                            .iter()
                                            .find(|i| i.target == target)
                                            .map(|i| i.trait_name.clone())
                                            .unwrap_or_default();
                                        return Err(TypeError::new(
                                            format!(
                                                "type `{base}::{assoc}` is not an associated type of trait `{tr}`"
                                            ),
                                            1, 1,
                                        ));
                                    }
                                    return Err(TypeError::new(
                                        format!(
                                            "type `{base}` has no associated type `{assoc}`"
                                        ),
                                        1, 1,
                                    ));
                                }
                            }
                        }
                        // Phase 8: a type parameter in scope (e.g.
                        // `T` in `fn id<T>(x: T) -> T`) resolves to
                        // a placeholder type of the same name.
                        if self.type_params.contains(name) {
                            if !args.is_empty() {
                                return Err(TypeError::new(
                                    format!("type parameter `{name}` does not take generic arguments"),
                                    1, 1,
                                ));
                            }
                            return Ok(Ty::Named(name.clone(), vec![]));
                        }
                        // B0a: a generic struct used with concrete
                        // type arguments is a usable type; the
                        // instantiation is `Ty::Named(name, args)`.
                        // A bare generic struct (no arguments) is an
                        // error: its fields would still mention the
                        // unbound parameters.
                        if let Some(params) = self.generic_structs.get(name).cloned() {
                            if args.is_empty() {
                                return Err(TypeError::new(
                                    format!("generic struct `{name}` requires type arguments, e.g. `{name}<i32>`"),
                                    1, 1,
                                ));
                            }
                            if args.len() != params.len() {
                                return Err(TypeError::new(
                                    format!(
                                        "generic struct `{name}` takes {} type argument(s), got {}",
                                        params.len(),
                                        args.len()
                                    ),
                                    1, 1,
                                ));
                            }
                            let resolved = args
                                .iter()
                                .map(|a| self.resolve_type(a))
                                .collect::<Result<Vec<_>, _>>()?;
                            return Ok(Ty::Named(name.clone(), resolved));
                        }
                        if !args.is_empty() {
                            return Err(TypeError::new(
                                format!("type `{name}` does not take generic arguments"),
                                1, 1,
                            ));
                        }
                        if self.type_names.contains(name) {
                            // Phase 7: a user type from another
                            // module must be `pub` to be named here.
                            self.check_visible(name)?;
                            Ok(Ty::Named(name.clone(), vec![]))
                        } else {
                            // v2.0 (§5.3 rule 2): a qualified type
                            // path naming a non-dependency package.
                            if name.contains("::") {
                                if let Some((first, _)) = name.split_once("::") {
                                    if let Some(e) = self.package_first_seg_error(first) {
                                        return Err(e);
                                    }
                                }
                            }
                            Err(TypeError::new(
                                format!("unknown type `{}`", self.disp(name)),
                                1, 1,
                            ))
                        }
                    }
                }
            }
        }
    }

    // ---------- scopes ----------

    fn declare_var(&mut self, name: String, ty: Ty, mutable: bool, is_param: bool) {
        // Record the declaration's type for the borrow checker (keyed by
        // function + name + scope depth at declaration).
        self.var_types.insert(
            (self.cur_fn.clone(), name.clone(), self.scopes.len()),
            ty.clone(),
        );
        // LSP (§6.4): record the binding for the symbol index.
        self.check_info.locals.push(LocalInfo {
            fn_name: self.cur_fn.clone(),
            fn_line: self.cur_fn_line,
            name: name.clone(),
            ty: ty.to_string(),
            line: self.cur_line,
            mutable,
            is_param,
            depth: self.scopes.len(),
            file: self.cur_file.clone(),
        });
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(
                name,
                VarInfo {
                    ty,
                    mutable,
                    capture: false,
                },
            );
        }
    }

    fn lookup_var(&self, name: &str) -> Option<&VarInfo> {
        self.scopes.iter().rev().find_map(|s| s.get(name))
    }

    // ---------- functions / blocks / statements ----------

    fn check_fn(&mut self, f: &FnItem) -> Result<(), TypeError> {
        self.cur_line = f.line;
        self.cur_fn = f.name.clone();
        self.cur_fn_line = f.line;
        self.set_cur_item(&f.name);
        // Phase 8: the fn's own type parameters are in scope for
        // its body, so `let x: T` / `x as T` resolve to the
        // placeholder type. v1.1: their bounds are in scope too,
        // so trait method calls on a `T` receiver resolve.
        self.type_params = f
            .type_params
            .iter()
            .map(|tp| tp.name.clone())
            .collect();
        self.type_param_bounds = f
            .type_params
            .iter()
            .map(|tp| (tp.name.clone(), tp.bounds.clone()))
            .collect();
        let sig = self
            .fns
            .get(&f.name)
            .cloned()
            .ok_or_else(|| TypeError::new(format!("missing signature for `{}`", f.name), f.line, f.col))?;
        self.cur_ret = sig.ret.clone();
        self.cur_fn_is_unsafe = f.is_unsafe;
        // v4.0: `.await` is only allowed in an async body (the
        // `__async_body_` wrapper of an async fn).
        self.cur_fn_is_async = self
            .async_fns
            .values()
            .any(|a| format!("__async_body_{}", a.name) == f.name);
        // v4.0: collect the concrete return type of an
        // `-> impl Trait` function while checking its body.
        self.impl_concrete_cur = None;
        let impl_trait = match &sig.ret {
            Ty::ImplTrait(name, _) => Some(name.clone()),
            _ => None,
        };
        self.unsafe_depth = if f.is_unsafe { 1 } else { 0 };
        self.volatile_names.clear();
        self.nonvolatile_names.clear();
        self.loop_depth = 0;
        self.scopes = vec![HashMap::new()];
        for (pname, pty) in &sig.params {
            self.declare_var(pname.clone(), pty.clone(), false, true);
        }
        let body_ty = self.check_block(&f.body, Some(&sig.ret))?;
        // v3.1.0 (§4.2 rule 5): a pointer must not be accessed both
        // volatile and non-volatile in one function.
        for name in self.volatile_names.intersection(&self.nonvolatile_names) {
            return Err(TypeError::new(
                format!(
                    "pointer {name} is accessed both volatile and non-volatile in this function; use volatile access consistently for hardware registers"
                ),
                f.line,
                f.col,
            ));
        }
        // v3.1.0 (§2.4): a safe function must not return a borrow
        // derived from a raw pointer; mark it `unsafe fn`.
        if !f.is_unsafe
            && matches!(sig.ret, Ty::Ref { .. })
            && body_contains_raw_reborrow(&f.body)
        {
            return Err(TypeError::new(
                "safe function returns a borrow derived from a raw pointer; mark the function unsafe fn"
                    .to_string(),
                f.line,
                f.col,
            ));
        }
        // v4.0: an `-> impl Trait` function must return one
        // concrete type from every return (§8.5.1); the tail
        // value counts as a return unless the body always
        // returns through `return` statements.
        if let Some(tr) = &impl_trait {
            if body_ty != Ty::Never && body_ty != Ty::Error {
                self.note_impl_return(body_ty.clone(), tr)?;
            }
            match &self.impl_concrete_cur {
                Some(c) => {
                    self.impl_trait_concrete
                        .insert(f.name.clone(), c.clone());
                }
                None => {
                    if !block_always_returns(&f.body) {
                        return Err(TypeError::new(
                            format!(
                                "function `{}` returns `impl {tr}` but never returns a value",
                                self.disp(&f.name)
                            ),
                            f.line,
                            f.col,
                        ));
                    }
                    // The body always returns, but no `return`
                    // recorded a type — unreachable in practice
                    // (`return;` is an error in the Return arm).
                }
            }
            return Ok(());
        }
        if !self.types_match_c(&body_ty, &sig.ret) && !block_always_returns(&f.body) {
            return Err(TypeError::new(
                format!(
                    "function `{}` must return `{}`, but its body has type `{}`",
                    self.disp(&f.name),
                    sig.ret,
                    body_ty
                ),
                f.line,
                f.col,
            ));
        }
        Ok(())
    }

    /// Check a block in a fresh scope. Returns the block's value type:
    /// the type of a trailing expression without `;`, or `()` otherwise.
    /// `expected` is the type a trailing value must adapt to (e.g. the
    /// function's return type, or the outer type of an `if` expression).
    fn check_block(&mut self, stmts: &[Stmt], expected: Option<&Ty>) -> Result<Ty, TypeError> {
        self.scopes.push(HashMap::new());
        let result = self.check_block_stmts(stmts, expected);
        self.scopes.pop();
        result
    }

    fn check_block_stmts(
        &mut self,
        stmts: &[Stmt],
        expected: Option<&Ty>,
    ) -> Result<Ty, TypeError> {
        let mut tail = Ty::Unit;
        let n = stmts.len();
        for (i, stmt) in stmts.iter().enumerate() {
            if let Some(line) = stmt_line(stmt) {
                self.cur_line = line;
            }
            if i + 1 == n {
                if let Stmt::Expr(e, false, _) = stmt {
                    tail = self.infer(e, expected)?;
                    continue;
                }
            }
            self.check_stmt(stmt)?;
        }
        // v1.1 (DOGFOOD item 7): a block that always returns (its
        // last statement is a `return`, or a diverging tail) has
        // type `Never`, so it unifies with any `match` arm or `if`
        // branch type instead of forcing `()`.
        if block_always_returns(stmts) {
            return Ok(Ty::Never);
        }
        Ok(tail)
    }

    fn check_stmt(&mut self, stmt: &Stmt) -> Result<(), TypeError> {
        if let Some(line) = stmt_line(stmt) {
            self.cur_line = line;
        }
        match stmt {
            Stmt::Let {
                name,
                mutable,
                ty,
                value,
                ..
            } => {
                let ann = match ty {
                    Some(t) => Some(self.resolve_type(t)?),
                    None => None,
                };
                // v4.0: `impl Trait` is only a function return
                // type (§8.5.1), never a `let` annotation.
                if let Some(a) = &ann {
                    if let Some(it) = Self::ty_contains_impl_trait(a) {
                        return self.err(format!(
                            "`impl {it}` is only allowed as a function return type"
                        ));
                    }
                }
                if let Some(a) = &ann {
                    if contains_bare_str(a) {
                        return self.err(format!(
                            "type `{a}` is unsized; use `&str` instead of `str`"
                        ));
                    }
                }
                if matches!(value, Some(Expr::Asm { .. })) {
                    return self.err(
                        "`asm!` returns `()`; it cannot be used as a value — values leave through `out` / `inout` operands"
                            .to_string(),
                    );
                }
                let vt = match value {
                    Some(v) => {
                        let t = self.infer(v, ann.as_ref())?;
                        if let Some(a) = &ann {
                            if !self.types_match_c(&t, a) {
                                if let Some(m) = self.dyn_coercion_error(&t, a) {
                                    return self.err(m);
                                }
                                return self.err(format!(
                                    "mismatched types in `let {name}`: expected `{a}`, found `{t}`"
                                ));
                            }
                        }
                        t
                    }
                    None => match &ann {
                        Some(a) => a.clone(),
                        None => {
                            return self.err(format!(
                                "cannot infer the type of `{name}`; add a type annotation or an initializer"
                            ))
                        }
                    },
                };
                // v4.0 (§2.5): the variable takes the ANNOTATION's
                // type, not the value's — a coercion (e.g. `i32`
                // to `dyn Show`) changes the type, and the value
                // must flow as the coerced type afterwards
                // (passing it to a `dyn`-taking function, returning
                // it as `dyn`, ...). Declaring it with the value's
                // type silently kept `let d: dyn Show = 1;` as an
                // `i32`, and a later `dyn` use resolved concretely.
                let vt = match &ann {
                    Some(a) => a.clone(),
                    None => vt,
                };
                // Shadowing is allowed, as in Rust.
                self.declare_var(name.clone(), vt, *mutable, false);
                Ok(())
            }
            // v1.3: `let (a, b) = expr;` — the value must be a
            // tuple of the same arity; each name is declared with
            // its element's type. An annotation must be a tuple
            // type of the same arity.
            Stmt::LetTuple {
                names,
                mutable,
                ty,
                value,
                ..
            } => {
                let ann = match ty {
                    Some(t) => Some(self.resolve_type(t)?),
                    None => None,
                };
                // v4.0: `impl Trait` is only a function return
                // type (§8.5.1), never a `let` annotation.
                if let Some(a) = &ann {
                    if let Some(it) = Self::ty_contains_impl_trait(a) {
                        return self.err(format!(
                            "`impl {it}` is only allowed as a function return type"
                        ));
                    }
                }
                if let Some(a) = &ann {
                    if contains_bare_str(a) {
                        return self.err(format!(
                            "type `{a}` is unsized; use `&str` instead of `str`"
                        ));
                    }
                    if !matches!(a, Ty::Tuple(elems) if elems.len() == names.len()) {
                        return self.err(format!(
                            "mismatched types in `let ({})`: expected a tuple of {} element(s), found `{a}`",
                            names.join(", "),
                            names.len()
                        ));
                    }
                }
                let vt = self.infer(value, ann.as_ref())?;
                if let Some(a) = &ann {
                    if !self.types_match_c(&vt, a) {
                        return self.err(format!(
                            "mismatched types in `let ({})`: expected `{a}`, found `{vt}`",
                            names.join(", ")
                        ));
                    }
                }
                let elems = match (&ann, &vt) {
                    // v4.0 (§2.5): the annotation's elements win,
                    // like the plain `let` — a coerced element
                    // (e.g. `dyn Trait`) must keep the coerced
                    // type, not the value's type.
                    (Some(Ty::Tuple(elems)), _)
                        if elems.len() == names.len() =>
                    {
                        elems.clone()
                    }
                    (_, Ty::Tuple(elems)) if elems.len() == names.len() => {
                        elems.clone()
                    }
                    _ => {
                        return self.err(format!(
                            "mismatched types in `let ({})`: expected a tuple of {} element(s), found `{vt}`",
                            names.join(", "),
                            names.len()
                        ));
                    }
                };
                // Shadowing is allowed, as in Rust.
                for (name, ety) in names.iter().zip(elems.iter()) {
                    self.declare_var(name.clone(), ety.clone(), *mutable, false);
                }
                Ok(())
            }
            Stmt::Return(expr, _) => {
                let ret = self.cur_ret.clone();
                match expr {
                    Some(e) => {
                        // v4.0: a return in an `-> impl Trait`
                        // function records its concrete type
                        // (§8.5.1) instead of matching against
                        // the opaque type.
                        if let Ty::ImplTrait(tr, _) = &ret {
                            let t = self.infer(e, None)?;
                            self.note_impl_return(t, tr)?;
                        } else {
                            let t = self.infer(e, Some(&ret))?;
                            if !self.types_match_c(&t, &ret) {
                                if let Some(m) = self.dyn_coercion_error(&t, &ret) {
                                    return self.err(m);
                                }
                                return self.err(format!(
                                    "return type mismatch: expected `{ret}`, found `{t}`"
                                ));
                            }
                        }
                    }
                    None => {
                        if ret != Ty::Unit {
                            return self.err(format!(
                                "function must return `{ret}`, but `return;` provides no value"
                            ));
                        }
                    }
                }
                Ok(())
            }
            Stmt::Break => {
                if self.loop_depth == 0 {
                    return self.err("`break` outside of a loop".to_string());
                }
                Ok(())
            }
            Stmt::Continue => {
                if self.loop_depth == 0 {
                    return self.err("`continue` outside of a loop".to_string());
                }
                Ok(())
            }
            Stmt::Expr(e, _, _) => {
                self.infer(e, None)?;
                Ok(())
            }
            Stmt::Assign {
                target, op, value, ..
            } => self.check_assign(target, *op, value),
        }
    }

    fn check_assign(
        &mut self,
        target: &Expr,
        op: AssignOp,
        value: &Expr,
    ) -> Result<(), TypeError> {
        // Phase 7: a `String`/`&str` byte cannot be assigned to —
        // strings are immutable (`s[i] = 'x'` is an error, not a
        // silent no-op).
        if let Expr::Index { base, .. } = target {
            let bt = self.infer(base, None)?;
            if matches!(strip_refs(bt), Ty::String | Ty::Str) {
                return self.err(
                    "cannot assign to a byte of a `String`/`&str`; strings are immutable"
                        .to_string(),
                );
            }
        }
        match target {
            Expr::Ident(_)
            | Expr::Field { .. }
            | Expr::Index { .. }
            | Expr::Unary {
                op: UnOp::Deref, ..
            } => {}
            _ => return self.err("invalid assignment target".to_string()),
        }
        self.check_assignable(target)?;
        let tt = self.infer(target, None)?;
        match op {
            AssignOp::Assign => {
                let vt = self.infer(value, Some(&tt))?;
                if !self.types_match_c(&vt, &tt) {
                    return self.err(format!(
                        "mismatched types in assignment: expected `{tt}`, found `{vt}`"
                    ));
                }
                Ok(())
            }
            AssignOp::AddAssign
            | AssignOp::SubAssign
            | AssignOp::MulAssign
            | AssignOp::DivAssign
            | AssignOp::ModAssign => {
                let vt = self.infer(value, Some(&tt))?;
                // `String += &str` / `String += String` are the only
                // non-numeric compound assignments. (The RHS is only
                // read — see borrowck `check_assign` — so `s += t`
                // does not move `t`.)
                let str_ref = Ty::Ref {
                    mutable: false,
                    inner: Box::new(Ty::Str),
                };
                if op == AssignOp::AddAssign
                    && tt == Ty::String
                    && (vt == str_ref || vt == Ty::String)
                {
                    return Ok(());
                }
                // v4.8: `+= -= *= /=` on SIMD vectors (V4.8.md
                // §2); `%=` is not defined, like floats.
                if simd_of_ty(&tt).is_some() {
                    if op == AssignOp::ModAssign {
                        return self.err(format!(
                            "cannot apply `%=` to values of type `{tt}`; `%` is not defined for SIMD vectors"
                        ));
                    }
                    if !types_match(&vt, &tt) {
                        let sym = match op {
                            AssignOp::AddAssign => "+=",
                            AssignOp::SubAssign => "-=",
                            AssignOp::MulAssign => "*=",
                            _ => "/=",
                        };
                        return self.err(format!(
                            "cannot apply `{sym}` to values of types `{tt}` and `{vt}`; SIMD operands must have the same vector type"
                        ));
                    }
                    return Ok(());
                }
                // v1.1 (floats): `%=` is not defined for floats,
                // like `%` (see `infer_binary`).
                if op == AssignOp::ModAssign && matches!(tt, Ty::Float(_)) {
                    return self.err(
                        "cannot apply `%=` to values of type `f64`; `%` is not defined for floats"
                            .to_string(),
                    );
                }
                if !is_numeric(&tt) && tt != Ty::Char || !types_match(&vt, &tt) {
                    let sym = match op {
                        AssignOp::AddAssign => "+=",
                        AssignOp::SubAssign => "-=",
                        AssignOp::MulAssign => "*=",
                        AssignOp::DivAssign => "/=",
                        _ => "%=",
                    };
                    return self.err(format!(
                        "cannot apply `{sym}` to values of types `{tt}` and `{vt}`"
                    ));
                }
                Ok(())
            }
        }
    }

    /// The target of an assignment must be a mutable place.
    fn check_assignable(&mut self, target: &Expr) -> Result<(), TypeError> {
        match target {
            Expr::Ident(name) => match self.lookup_var(name) {
                Some(v) if v.mutable => Ok(()),
                Some(v) if v.capture => self.err(format!(
                    "cannot assign to captured variable `{name}`: captures are read-only inside a closure (clone it into a `let mut` local to mutate a copy)"
                )),
                Some(_) => self.err(format!(
                    "cannot assign to immutable variable `{name}`"
                )),
                None => {
                    if self.consts.contains_key(name) {
                        self.err(format!("cannot assign to constant `{name}`"))
                    } else {
                        Ok(()) // infer() will report the unknown variable
                    }
                }
            },
            Expr::Field { base, .. } => {
                // v1.1: assigning to a field through a `&mut`
                // reference (`self.x = ...` in a `&mut self`
                // method) goes through the reference — the binding
                // itself need not be `mut` — while assigning
                // through a shared `&T` is forbidden (the old code
                // only checked the binding's mutability, so
                // `let mut r = &p; r.x = 2;` wrongly passed).
                let bt = self.infer(base, None)?;
                if matches!(bt, Ty::Ref { mutable: false, .. }) {
                    return self.err(
                        "cannot assign through an immutable reference".to_string(),
                    );
                }
                if matches!(bt, Ty::Ref { mutable: true, .. }) {
                    return Ok(());
                }
                self.check_assignable(base)
            }
            Expr::Index { base, .. } => {
                // Phase 5b: assigning through an immutable reference
                // is forbidden even when the binding itself is `mut`
                // (`let mut s = &v; s[0] = 1;` must not mutate through
                // a shared borrow).
                let bt = self.infer(base, None)?;
                if matches!(bt, Ty::Ref { mutable: false, .. }) {
                    return self.err(
                        "cannot assign through an immutable reference".to_string(),
                    );
                }
                // B0c (G-29): assigning through a `&mut Vec`
                // receiver (`self[i] = x` in a `&mut self` method)
                // goes through the reference — the binding itself
                // need not be `mut`.
                if matches!(bt, Ty::Ref { mutable: true, .. }) {
                    return Ok(());
                }
                self.check_assignable(base)
            }
            Expr::Unary {
                op: UnOp::Deref,
                expr,
            } => {
                let t = self.infer(expr, None)?;
                match t {
                    Ty::Ref {
                        mutable: true, ..
                    }
                    | Ty::Box(_) => Ok(()),
                    Ty::Ref { .. } => {
                        self.err("cannot assign through an immutable reference".to_string())
                    }
                    Ty::Error => Ok(()),
                    _ => Ok(()), // infer(target) will report "cannot dereference"
                }
            }
            _ => Ok(()),
        }
    }

    /// `&mut <place>` requires a mutable place. Used for `&mut` borrows;
    /// aliasing itself is the borrow checker's job (Phase 4).
    fn check_mutable_place(&mut self, e: &Expr) -> Result<(), TypeError> {
        match e {
            Expr::Ident(name) => match self.lookup_var(name) {
                Some(v) if v.mutable => Ok(()),
                // v1.1: reborrowing through a variable that already
                // holds a `&mut T` (`&mut self` inside a `&mut self`
                // method, or `&mut *r` where `r: &mut T`) is a
                // mutable place — the `&mut` already proves exclusive
                // access, so the binding itself need not be `mut`.
                // (Previously this rejected `self.bump()` inside a
                // `&mut self` method with "not declared as mutable".)
                Some(v)
                    if matches!(v.ty, Ty::Ref { mutable: true, .. }) =>
                {
                    Ok(())
                }
                Some(v) if v.capture => self.err(format!(
                    "cannot borrow captured variable `{name}` as mutable: captures are read-only inside a closure (clone it into a `let mut` local to mutate a copy)"
                )),
                Some(_) => self.err(format!(
                    "cannot borrow `{name}` as mutable because it is not declared as mutable"
                )),
                None => {
                    if self.consts.contains_key(name) {
                        self.err(format!("cannot borrow constant `{name}` as mutable"))
                    } else {
                        Ok(()) // infer() will report the unknown variable
                    }
                }
            },
            Expr::Field { base, .. } | Expr::Index { base, .. } => {
                self.check_mutable_place(base)
            }
            Expr::Unary {
                op: UnOp::Deref,
                expr,
            } => {
                let t = self.infer(expr, None)?;
                match t {
                    Ty::Ref {
                        mutable: true, ..
                    }
                    | Ty::Box(_) => Ok(()),
                    Ty::Ref { .. } => self.err(
                        "cannot borrow as mutable through an immutable reference".to_string(),
                    ),
                    Ty::Error => Ok(()),
                    _ => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }
}


/// v4.11: does `ty` mention any of `names` as a bare type
/// (a type parameter of the enclosing generic item)?
fn ty_mentions_names(ty: &Ty, names: &HashSet<String>) -> bool {
    match ty {
        Ty::Named(name, args) => {
            (args.is_empty() && names.contains(name))
                || args.iter().any(|a| ty_mentions_names(a, names))
        }
        Ty::Array(inner, _)
        | Ty::Slice(inner)
        | Ty::Vec(inner)
        | Ty::Box(inner)
        | Ty::Range(inner) => ty_mentions_names(inner, names),
        Ty::Ref { inner, .. } | Ty::RawPtr { inner, .. } => {
            ty_mentions_names(inner, names)
        }
        Ty::Tuple(elems) => elems.iter().any(|e| ty_mentions_names(e, names)),
        Ty::Fn(params, ret) => {
            params.iter().any(|p| ty_mentions_names(p, names))
                || ty_mentions_names(ret, names)
        }
        Ty::ImplTrait(_, concrete) => concrete
            .as_ref()
            .is_some_and(|c| ty_mentions_names(c, names)),
        _ => false,
    }
}

/// v4.11: render a resolved type back as an AST type, for the
/// closure record (`ClosureInfo`) that travels to IR lowering.
/// `None` for types with no AST form (`!`, error recovery,
/// ranges, `impl Trait`).
fn ty_to_ast_full(ty: &Ty) -> Option<Type> {
    match ty {
        Ty::Int(t) => Some(Type::Named(t.name().to_string(), vec![])),
        Ty::Float(t) => Some(Type::Named(t.name().to_string(), vec![])),
        Ty::Bool => Some(Type::Named("bool".to_string(), vec![])),
        Ty::Char => Some(Type::Named("char".to_string(), vec![])),
        Ty::Unit => Some(Type::Unit),
        Ty::Str => Some(Type::Named("str".to_string(), vec![])),
        Ty::String => Some(Type::Named("String".to_string(), vec![])),
        Ty::Array(inner, n) => Some(Type::Array {
            inner: Box::new(ty_to_ast_full(inner)?),
            size: *n,
        }),
        Ty::Slice(inner) => Some(Type::Slice(Box::new(ty_to_ast_full(inner)?))),
        Ty::Vec(inner) => Some(Type::Named(
            "Vec".to_string(),
            vec![ty_to_ast_full(inner)?],
        )),
        Ty::Box(inner) => Some(Type::Named(
            "Box".to_string(),
            vec![ty_to_ast_full(inner)?],
        )),
        Ty::Ref { mutable, inner } => Some(Type::Ref {
            mutable: *mutable,
            inner: Box::new(ty_to_ast_full(inner)?),
        }),
        Ty::RawPtr { mutable, inner } => Some(Type::RawPtr {
            mutable: *mutable,
            inner: Box::new(ty_to_ast_full(inner)?),
        }),
        Ty::Tuple(elems) => {
            let mut out = Vec::with_capacity(elems.len());
            for e in elems {
                out.push(ty_to_ast_full(e)?);
            }
            Some(Type::Tuple(out))
        }
        Ty::Named(name, args) => {
            let mut out = Vec::with_capacity(args.len());
            for a in args {
                out.push(ty_to_ast_full(a)?);
            }
            Some(Type::Named(name.clone(), out))
        }
        Ty::Dyn(name) => Some(Type::Dyn(name.clone())),
        Ty::Fn(params, ret) => {
            let mut out = Vec::with_capacity(params.len());
            for p in params {
                out.push(ty_to_ast_full(p)?);
            }
            Some(Type::Fn {
                params: out,
                ret: Box::new(ty_to_ast_full(ret)?),
            })
        }
        Ty::Range(_) | Ty::Never | Ty::Error | Ty::ImplTrait(_, _) => None,
    }
}

/// v4.11: does this block contain a `return <expr>` belonging
/// to the block itself (not to a nested closure)?
fn block_has_return_value(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|s| match s {
        Stmt::Return(Some(_), _) => true,
        Stmt::Expr(e, _, _) => expr_has_return_value(e),
        Stmt::Let { value, .. } => {
            value.as_ref().is_some_and(expr_has_return_value)
        }
        Stmt::LetTuple { value, .. } => expr_has_return_value(value),
        Stmt::Assign { target, value, .. } => {
            expr_has_return_value(target) || expr_has_return_value(value)
        }
        _ => false,
    })
}

fn expr_has_return_value(e: &Expr) -> bool {
    match e {
        // A nested closure's returns are its own.
        Expr::Closure { .. } => false,
        Expr::Block(stmts) | Expr::UnsafeBlock(stmts) | Expr::Loop(stmts) => {
            block_has_return_value(stmts)
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_has_return_value(cond)
                || block_has_return_value(then_branch)
                || else_branch
                    .as_ref()
                    .is_some_and(|eb| expr_has_return_value(eb))
        }
        Expr::While { cond, body } => {
            expr_has_return_value(cond) || block_has_return_value(body)
        }
        Expr::For { iter, body, .. } => {
            expr_has_return_value(iter) || block_has_return_value(body)
        }
        Expr::Match { scrutinee, arms } => {
            expr_has_return_value(scrutinee)
                || arms.iter().any(|a| expr_has_return_value(&a.body))
        }
        Expr::Binary { left, right, .. } => {
            expr_has_return_value(left) || expr_has_return_value(right)
        }
        Expr::Unary { expr, .. }
        | Expr::Cast { expr, .. }
        | Expr::Try(expr)
        | Expr::Await(expr)
        | Expr::Field { base: expr, .. }
        | Expr::RawAddr { place: expr, .. } => expr_has_return_value(expr),
        Expr::Call { callee, args } => {
            expr_has_return_value(callee)
                || args.iter().any(expr_has_return_value)
        }
        Expr::Index { base, index } => {
            expr_has_return_value(base) || expr_has_return_value(index)
        }
        Expr::Struct { fields, .. } => {
            fields.iter().any(|(_, fe)| expr_has_return_value(fe))
        }
        Expr::Array(elems) | Expr::Tuple(elems) => {
            elems.iter().any(expr_has_return_value)
        }
        Expr::Range { start, end, .. } => {
            expr_has_return_value(start) || expr_has_return_value(end)
        }
        _ => false,
    }
}

/// v4.11: free variables of a closure body, in first-use order
/// (docs/design/V4.11.md §2.1). `bound` is the stack of inner
/// binding scopes (closure params first); a name used while
/// bound is not free. The caller keeps only names that resolve
/// to enclosing locals — function/const/variant names are free
/// here but are not captures. Sequential scoping: a `let` binds
/// after its value, a `for`/pattern binding covers its body/arm.
fn free_vars_stmts(
    stmts: &[Stmt],
    bound: &mut Vec<HashSet<String>>,
    out: &mut Vec<String>,
) {
    bound.push(HashSet::new());
    for stmt in stmts {
        match stmt {
            Stmt::Let { name, value, .. } => {
                if let Some(v) = value {
                    free_vars_expr(v, bound, out);
                }
                if let Some(scope) = bound.last_mut() {
                    scope.insert(name.clone());
                }
            }
            Stmt::LetTuple { names, value, .. } => {
                free_vars_expr(value, bound, out);
                if let Some(scope) = bound.last_mut() {
                    for n in names {
                        scope.insert(n.clone());
                    }
                }
            }
            Stmt::Return(e, _) => {
                if let Some(e) = e {
                    free_vars_expr(e, bound, out);
                }
            }
            Stmt::Expr(e, _, _) => free_vars_expr(e, bound, out),
            Stmt::Assign { target, value, .. } => {
                free_vars_expr(target, bound, out);
                free_vars_expr(value, bound, out);
            }
            Stmt::Break | Stmt::Continue => {}
        }
    }
    bound.pop();
}

fn pattern_bindings(p: &Pattern, out: &mut Vec<String>) {
    match p {
        Pattern::Ident(name) => out.push(name.clone()),
        Pattern::Tuple(elems) => {
            for e in elems {
                pattern_bindings(e, out);
            }
        }
        Pattern::EnumVariant { args, .. } => {
            for a in args {
                pattern_bindings(a, out);
            }
        }
        _ => {}
    }
}

fn free_vars_expr(e: &Expr, bound: &mut Vec<HashSet<String>>, out: &mut Vec<String>) {
    match e {
        Expr::Ident(name) => {
            if name.contains("::") || name.ends_with('!') {
                return;
            }
            if bound.iter().any(|s| s.contains(name)) {
                return;
            }
            if !out.contains(name) {
                out.push(name.clone());
            }
        }
        Expr::Binary { left, right, .. } => {
            free_vars_expr(left, bound, out);
            free_vars_expr(right, bound, out);
        }
        Expr::Unary { expr, .. }
        | Expr::Cast { expr, .. }
        | Expr::Try(expr)
        | Expr::Await(expr)
        | Expr::Field { base: expr, .. }
        | Expr::RawAddr { place: expr, .. } => free_vars_expr(expr, bound, out),
        Expr::Call { callee, args } => {
            free_vars_expr(callee, bound, out);
            for a in args {
                free_vars_expr(a, bound, out);
            }
        }
        Expr::Index { base, index } => {
            free_vars_expr(base, bound, out);
            free_vars_expr(index, bound, out);
        }
        Expr::Struct { fields, .. } => {
            for (_, fe) in fields {
                free_vars_expr(fe, bound, out);
            }
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            free_vars_expr(cond, bound, out);
            free_vars_stmts(then_branch, bound, out);
            if let Some(eb) = else_branch {
                free_vars_expr(eb, bound, out);
            }
        }
        Expr::Block(stmts) | Expr::UnsafeBlock(stmts) | Expr::Loop(stmts) => {
            free_vars_stmts(stmts, bound, out)
        }
        Expr::While { cond, body } => {
            free_vars_expr(cond, bound, out);
            free_vars_stmts(body, bound, out);
        }
        Expr::For { var, iter, body } => {
            free_vars_expr(iter, bound, out);
            bound.push(HashSet::from([var.clone()]));
            free_vars_stmts(body, bound, out);
            bound.pop();
        }
        Expr::Match { scrutinee, arms } => {
            free_vars_expr(scrutinee, bound, out);
            for arm in arms {
                let mut names = Vec::new();
                pattern_bindings(&arm.pattern, &mut names);
                bound.push(names.into_iter().collect());
                free_vars_expr(&arm.body, bound, out);
                bound.pop();
            }
        }
        Expr::Array(elems) | Expr::Tuple(elems) => {
            for el in elems {
                free_vars_expr(el, bound, out);
            }
        }
        Expr::Range { start, end, .. } => {
            free_vars_expr(start, bound, out);
            free_vars_expr(end, bound, out);
        }
        Expr::Asm { operands, .. } => {
            for op in operands {
                match op {
                    AsmOperand::In { expr, .. } => free_vars_expr(expr, bound, out),
                    AsmOperand::Out { place, .. }
                    | AsmOperand::InOut { place, .. } => {
                        free_vars_expr(place, bound, out)
                    }
                    AsmOperand::Const(e) => free_vars_expr(e, bound, out),
                }
            }
        }
        Expr::Closure { params, body, .. } => {
            bound.push(params.iter().map(|p| p.name.clone()).collect());
            free_vars_expr(body, bound, out);
            bound.pop();
        }
        _ => {}
    }
}

impl Checker {
    // ---------- expressions ----------

    /// Infer an expression's type. `expected` lets integer/float literals
    /// adapt (`let x: i64 = 5;`, `fib(n - 1)` where `n: i32`), mirroring
    /// Rust's literal coercion; anything else must match exactly.
    fn infer(&mut self, e: &Expr, expected: Option<&Ty>) -> Result<Ty, TypeError> {
        match e {
            Expr::Int(s) => self.int_literal(s, expected),
            Expr::Float(s) => self.float_literal(s, expected),
            // A string literal is `&str`, as in Rust.
            Expr::Str(_) => Ok(Ty::Ref {
                mutable: false,
                inner: Box::new(Ty::Str),
            }),
            Expr::Char(_) => Ok(Ty::Char),
            Expr::Bool(_) => Ok(Ty::Bool),
            Expr::Ident(name) => self.infer_ident(name, expected),
            // v4.0: `expr.await` — only inside an `async fn`
            // (§1.4); the operand must be a `Future<T>`.
            Expr::Await(inner) => {
                if !self.cur_fn_is_async {
                    return self.err(
                        "`await` outside an `async fn` is not allowed; use `std::future::block_on(fut)` in sync code"
                            .to_string(),
                    );
                }
                let t = self.infer(inner, None)?;
                match t {
                    Ty::Named(n, a) if n == "Future" && a.len() == 1 => {
                        Ok(a[0].clone())
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "`await` expects a `Future<T>`, found `{t}`"
                    )),
                }
            }
            Expr::Closure {
                id,
                params,
                ret,
                body,
                line,
            } => {
                let (ep, er) = match expected {
                    Some(Ty::Fn(ps, r)) => (Some(ps.clone()), Some((**r).clone())),
                    _ => (None, None),
                };
                self.infer_closure(
                    *id,
                    params,
                    ret.as_ref(),
                    body,
                    ep.as_deref(),
                    er.as_ref(),
                    *line,
                )
            }
            Expr::Tuple(elems) => {
                if elems.is_empty() {
                    return Ok(Ty::Unit);
                }
                let mut tys = Vec::with_capacity(elems.len());
                for (i, elem) in elems.iter().enumerate() {
                    let exp = match expected {
                        Some(Ty::Tuple(ts)) => ts.get(i),
                        _ => None,
                    };
                    tys.push(self.infer(elem, exp)?);
                }
                Ok(Ty::Tuple(tys))
            }
            Expr::Array(elems) => {
                let elem_expected = match expected {
                    Some(Ty::Array(t, _)) | Some(Ty::Slice(t)) | Some(Ty::Vec(t)) => {
                        Some((**t).clone())
                    }
                    _ => None,
                };
                if elems.is_empty() {
                    return match elem_expected {
                        Some(t) => Ok(Ty::Array(Box::new(t), Some(0))),
                        None => self.err(
                            "cannot infer the element type of empty array `[]`; add a type annotation"
                                .to_string(),
                        ),
                    };
                }
                let first = self.infer(&elems[0], elem_expected.as_ref())?;
                for elem in &elems[1..] {
                    let t = self.infer(elem, Some(&first))?;
                    if !types_match(&t, &first) {
                        return self.err(format!(
                            "array elements must all have the same type: expected `{first}`, found `{t}`"
                        ));
                    }
                }
                Ok(Ty::Array(Box::new(first), Some(elems.len())))
            }
            Expr::Unary { op, expr } => match op {
                UnOp::Neg => {
                    let exp = match expected {
                        Some(t) if is_numeric(t) => Some(t),
                        _ => None,
                    };
                    let t = self.infer(expr, exp)?;
                    // v4.8: `-v` negates every lane (V4.8.md §2).
                    if !is_numeric(&t) && simd_of_ty(&t).is_none() && t != Ty::Error {
                        return self.err(format!("cannot negate a value of type `{t}`"));
                    }
                    Ok(t)
                }
                UnOp::Not => {
                    let t = self.infer(expr, None)?;
                    if t == Ty::Bool || is_int(&t) || t == Ty::Error {
                        Ok(t)
                    } else if simd_of_ty(&t).is_some() {
                        self.err(format!(
                            "`!` is not defined for SIMD vector type `{t}`; use `^` with an all-ones mask or `select`"
                        ))
                    } else {
                        self.err(format!("cannot apply `!` to a value of type `{t}`"))
                    }
                }
                UnOp::Deref => {
                    let t = self.infer(expr, None)?;
                    match t {
                        Ty::Ref { inner, .. } | Ty::Box(inner) => Ok(*inner),
                        Ty::RawPtr { inner, .. } => {
                            if self.unsafe_depth == 0 {
                                return self.err(
                                    "dereferencing a raw pointer requires an unsafe block"
                                        .to_string(),
                                );
                            }
                            self.record_nonvolatile(expr);
                            if !is_copy(&inner) {
                                return self.err(
                                    "cannot move out of a raw pointer; use p.read() for Copy types or copy the value out field by field"
                                        .to_string(),
                                );
                            }
                            Ok(*inner)
                        }
                        // v1.2: `*guard` is the mutex's protected
                        // value (stored at box offset 8; see `ir`).
                        Ty::Named(n, a)
                            if n == "MutexGuard" && a.len() == 1 =>
                        {
                            Ok(a[0].clone())
                        }
                        Ty::Error => Ok(Ty::Error),
                        _ => self.err(format!(
                            "cannot dereference a value of type `{t}`; only references and `Box<T>` can be dereferenced"
                        )),
                    }
                }
                UnOp::Ref => {
                    let inner_exp = match expected {
                        Some(Ty::Ref { inner, .. }) => Some(inner.as_ref()),
                        _ => None,
                    };
                    let t = self.infer(expr, inner_exp)?;
                    // v4.0: borrowing a whole `dyn` value is a
                    // compile error (§2.5) — a trait object is
                    // already a heap box; its `&self` methods
                    // take the box, not a borrow of it.
                    if let Ty::Dyn(name) = &t {
                        return self.err(format!(
                            "cannot take a reference to a value of type `dyn {name}`; `dyn Trait` values are already heap boxes"
                        ));
                    }
                    // Phase 7: `&String` coerces to `&str` (like
                    // Rust's `Deref` coercion): a `String` value is
                    // already a pointer to length-prefixed data, so
                    // it *is* a `&str`. This is what lets
                    // `read_to_string(&args[1])` typecheck. It does
                    // NOT apply when the context expects `&String`
                    // (e.g. a function returning `&String`).
                    if t == Ty::String {
                        let wants_string = matches!(
                            expected,
                            Some(Ty::Ref { inner, .. }) if **inner == Ty::String
                        );
                        if !wants_string {
                            return Ok(Ty::Ref {
                                mutable: false,
                                inner: Box::new(Ty::Str),
                            });
                        }
                    }
                    // v1.1: reborrowing a reference (`&r` where
                    // `r: &T`, or `&self` where `self: &mut T` —
                    // the autoref of a method call on an
                    // already-borrowed receiver) is the reference
                    // itself, not `&&T`.
                    if let Ty::Ref { inner, .. } = t {
                        return Ok(Ty::Ref {
                            mutable: false,
                            inner,
                        });
                    }
                    // Phase 5b: `&v` / `&arr` borrow the whole
                    // Vec/array as a slice `&[T]` (that is also what
                    // lowering produces); reborrowing a slice (`&s`)
                    // is the slice itself.
                    //
                    // B0c (G-29): when the context expects a `&Vec<T>`
                    // — the receiver type of a `&self` method on a
                    // `Vec` (see `expand.rs`) — `&v` is that
                    // `&Vec<T>` instead of a slice, so the method
                    // call typechecks. Lowering then produces a
                    // pointer to the Vec's slot (see `ir::lower_ref`).
                    match t {
                        Ty::Vec(elem) if matches!(
                            expected,
                            Some(Ty::Ref { mutable: false, inner })
                                if **inner == Ty::Vec(elem.clone())
                        ) => Ok(Ty::Ref {
                            mutable: false,
                            inner: Box::new(Ty::Vec(elem)),
                        }),
                        Ty::Vec(elem) | Ty::Array(elem, _) => Ok(Ty::Ref {
                            mutable: false,
                            inner: Box::new(Ty::Slice(elem)),
                        }),
                        _ => Ok(Ty::Ref {
                            mutable: false,
                            inner: Box::new(t),
                        }),
                    }
                }
                UnOp::RefMut => {
                    self.check_mutable_place(expr)?;
                    let inner_exp = match expected {
                        Some(Ty::Ref { inner, .. }) => Some(inner.as_ref()),
                        _ => None,
                    };
                    let t = self.infer(expr, inner_exp)?;
                    // v1.1: reborrowing (`&mut r` where `r: &mut T`
                    // — the autoref of a `&mut self` method call on
                    // an already mutably-borrowed receiver) is the
                    // reference itself, not `&mut &mut T`.
                    // Borrowing a shared `&T` as mutable is an
                    // error (this also closes the `&mut <expr>`
                    // hole: `check_mutable_place` returns Ok for
                    // non-place expressions, so an expression
                    // returning `&T` reached here before).
                    match &t {
                        Ty::Ref {
                            mutable: true,
                            inner,
                        } => {
                            return Ok(Ty::Ref {
                                mutable: true,
                                inner: inner.clone(),
                            });
                        }
                        Ty::Ref {
                            mutable: false, ..
                        } => {
                            return self.err(
                                "cannot borrow as mutable through an immutable reference"
                                    .to_string(),
                            );
                        }
                        _ => {}
                    }
                    // B0c (G-29): when the context expects a
                    // `&mut Vec<T>` — the receiver type of a `&mut
                    // self` method on a `Vec` — `&mut v` is that
                    // `&mut Vec<T>` instead of a `&mut [T]`.
                    if let Ty::Vec(elem) = &t {
                        if matches!(
                            expected,
                            Some(Ty::Ref { mutable: true, inner })
                                if **inner == Ty::Vec(elem.clone())
                        ) {
                            return Ok(Ty::Ref {
                                mutable: true,
                                inner: Box::new(t),
                            });
                        }
                    }
                    // Phase 5b: as for `&`, a `&mut` borrow of a Vec
                    // or array is a `&mut [T]` (lowering rejects it
                    // with a clear error; there is no `&mut Vec<T>`).
                    let t = match t {
                        Ty::Vec(elem) | Ty::Array(elem, _) => Ty::Slice(elem),
                        _ => t,
                    };
                    Ok(Ty::Ref {
                        mutable: true,
                        inner: Box::new(t),
                    })
                }
            },
            Expr::Binary { op, left, right } => self.infer_binary(*op, left, right),
            Expr::Call { callee, args } => self.infer_call(callee, args, expected),
            Expr::Index { base, index } => {
                let bt = self.infer(base, None)?;
                let bt = strip_refs(bt);
                match bt {
                    // Phase 7: indexing a `String`/`&str` by byte
                    // gives the byte as a `char` (bounds-checked at
                    // runtime, panic 101). For ASCII text this is
                    // the character; a UTF-8 multi-byte character
                    // yields its individual bytes, not a `char` —
                    // see SPEC §7.
                    Ty::String | Ty::Str => {
                        // v4.10: `s[a..b]` / `&s[a..b]` is an owned
                        // `String` copy of the byte range (a `&str`
                        // cannot view a substring — see V4.10.md §4).
                        if matches!(index.as_ref(), Expr::Range { .. }) {
                            let _ = self.infer(index, None)?;
                            return Ok(Ty::String);
                        }
                        let it = self.infer(index, None)?;
                        if !is_int(&it) && it != Ty::Error {
                            return self.err(format!(
                                "string index must be an integer, found `{it}`"
                            ));
                        }
                        Ok(Ty::Char)
                    }
                    Ty::Array(elem, _) | Ty::Slice(elem) | Ty::Vec(elem) => {
                        if matches!(index.as_ref(), Expr::Range { .. }) {
                            // Phase 5b: `v[a..b]` is a slice of the
                            // elements — only usable under `&`, as
                            // `&v[a..b]` (lowering rejects the bare form).
                            let _ = self.infer(index, None)?;
                            return Ok(Ty::Slice(elem));
                        }
                        let it = self.infer(index, None)?;
                        if !is_int(&it) && it != Ty::Error {
                            return self.err(format!(
                                "array index must be an integer, found `{it}`"
                            ));
                        }
                        Ok(*elem)
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!("cannot index a value of type `{bt}`")),
                }
            }
            Expr::Struct { name, fields } => {
                // Phase 7: a struct from another module must be
                // `pub` to be constructed here.
                self.check_visible(name)?;
                let def = self.structs.get(name).cloned();
                match def {
                    Some(def_fields) => {
                        // B0a: a generic struct literal is
                        // instantiated either from the expected type
                        // (`let p: Pair<i32> = Pair { ... }`) or by
                        // unifying its declared field types against
                        // the inferred field-expression types.
                        let params: Vec<String> = self
                            .generic_structs
                            .get(name)
                            .cloned()
                            .unwrap_or_default();
                        let mut bindings: HashMap<String, Ty> = HashMap::new();
                        if !params.is_empty() {
                            if let Some(Ty::Named(n, a)) = expected {
                                if n == name && a.len() == params.len() {
                                    for (p, t) in params.iter().zip(a.iter()) {
                                        bindings.insert(p.clone(), t.clone());
                                    }
                                }
                            }
                            if bindings.is_empty() {
                                for (fname, fexpr) in fields {
                                    if let Some((_, fty)) = def_fields
                                        .iter()
                                        .find(|(n, _)| n == fname)
                                    {
                                        let t = self.infer(fexpr, None)?;
                                        unify_ty_param(fty, &t, &params, &mut bindings)
                                            .map_err(|e| {
                                                TypeError::new(e, self.cur_line, 1)
                                            })?;
                                    }
                                }
                                for p in &params {
                                    if !bindings.contains_key(p) {
                                        return self.err(format!(
                                            "cannot infer type argument `{p}` for struct `{name}`; annotate the type, e.g. `let x: {name}<i32> = ...`"
                                        ));
                                    }
                                }
                            }
                        }
                        let inst: Vec<Ty> = params
                            .iter()
                            .map(|p| bindings[p].clone())
                            .collect();
                        let def_fields: Vec<(String, Ty)> = def_fields
                            .iter()
                            .map(|(n, t)| (n.clone(), subst_ty(t, &bindings)))
                            .collect();
                        let mut seen: HashSet<&str> = HashSet::new();
                        for (fname, fexpr) in fields {
                            if !seen.insert(fname.as_str()) {
                                return self.err(format!(
                                    "duplicate field `{fname}` in struct literal `{name}`"
                                ));
                            }
                            match def_fields.iter().find(|(n, _)| n == fname) {
                                Some((_, fty)) => {
                                    let t = self.infer(fexpr, Some(fty))?;
                                    if !self.types_match_c(&t, fty) {
                                        return self.err(format!(
                                            "field `{fname}` of struct `{name}` has wrong type: expected `{fty}`, found `{t}`"
                                        ));
                                    }
                                }
                                None => {
                                    return self.err(format!(
                                        "struct `{name}` has no field `{fname}`"
                                    ))
                                }
                            }
                        }
                        for (dfname, _) in &def_fields {
                            if !seen.contains(dfname.as_str()) {
                                return self.err(format!(
                                    "struct literal `{name}` is missing field `{dfname}`"
                                ));
                            }
                        }
                        Ok(Ty::Named(name.clone(), inst))
                    }
                    None => {
                        if self.enums.contains_key(name) {
                            self.err(format!(
                                "`{name}` is an enum, not a struct; construct variants like `{name}::Variant(...)`"
                            ))
                        } else {
                            self.err(format!("unknown struct `{name}`"))
                        }
                    }
                }
            }
            Expr::Field { base, name } => {
                let bt = self.infer(base, None)?;
                let bt = strip_refs(bt);
                match bt {
                    Ty::Error => Ok(Ty::Error),
                    Ty::Named(ref sname, ref args) => {
                        if let Some(fields) = self.structs.get(sname.as_str()).cloned() {
                            match fields.iter().find(|(n, _)| n == name) {
                                Some((_, fty)) => {
                                    // B0a: a generic struct's field
                                    // types mention its parameters;
                                    // substitute the concrete
                                    // arguments (e.g. `Pair<i32>`
                                    // has field `a: i32`).
                                    if args.is_empty() {
                                        Ok(fty.clone())
                                    } else if let Some(params) =
                                        self.generic_structs.get(sname)
                                    {
                                        if args.len() != params.len() {
                                            return self.err(format!(
                                                "generic struct `{sname}` takes {} type argument(s), got {}",
                                                params.len(),
                                                args.len()
                                            ));
                                        }
                                        let bindings: HashMap<String, Ty> = params
                                            .iter()
                                            .cloned()
                                            .zip(args.iter().cloned())
                                            .collect();
                                        Ok(subst_ty(fty, &bindings))
                                    } else {
                                        Ok(fty.clone())
                                    }
                                }
                                None => self.err(format!(
                                    "struct `{sname}` has no field `{name}`"
                                )),
                            }
                        } else if self.enums.contains_key(sname.as_str()) {
                            self.err(format!("enum `{sname}` has no field `{name}`"))
                        } else {
                            self.err(format!("type `{bt}` has no field `{name}`"))
                        }
                    }
                    Ty::Tuple(elems) => match name.parse::<usize>() {
                        Ok(idx) => match elems.get(idx) {
                            Some(t) => Ok(t.clone()),
                            None => self.err(format!(
                                "tuple of {} element(s) has no field `.{name}`",
                                elems.len()
                            )),
                        },
                        Err(_) => self.err(format!(
                            "tuple field `{name}` is not a valid index; use `.0`, `.1`, ..."
                        )),
                    },
                    _ => self.err(format!("type `{bt}` has no field `{name}`")),
                }
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let ct = self.infer(cond, Some(&Ty::Bool))?;
                if ct != Ty::Bool && ct != Ty::Error && ct != Ty::Never {
                    return self.err(format!(
                        "`if` condition must be `bool`, found `{ct}`"
                    ));
                }
                let then_ty = self.check_block(then_branch, expected)?;
                match else_branch {
                    Some(else_e) => {
                        // v1.1: a diverging then-branch does not
                        // constrain the else branch — `Never` is
                        // not an expected type (passing it would
                        // make a bare `if` without `else`, or a
                        // `match`, in the else branch fail with
                        // "`if` without `else` has type `()`, but
                        // expected `!`"; this broke the clean
                        // bootstrap, whose `else if` chains start
                        // with a `return`).
                        let else_exp = if then_ty == Ty::Never {
                            None
                        } else {
                            Some(&then_ty)
                        };
                        let et = self.infer(else_e, else_exp)?;
                        if !types_match(&et, &then_ty) {
                            return self.err(format!(
                                "`if` and `else` branches have different types: `{then_ty}` vs `{et}`"
                            ));
                        }
                        // v1.1 (DOGFOOD item 7): a diverging branch
                        // has type `Never`; the `if` takes the other
                        // branch's type.
                        Ok(if then_ty == Ty::Never { et } else { then_ty })
                    }
                    None => {
                        if let Some(exp) = expected {
                            if *exp != Ty::Unit && *exp != Ty::Error {
                                return self.err(format!(
                                    "`if` without `else` has type `()`, but expected `{exp}`"
                                ));
                            }
                        }
                        Ok(Ty::Unit)
                    }
                }
            }
            Expr::Block(stmts) => self.check_block(stmts, expected),
            Expr::UnsafeBlock(stmts) => {
                self.unsafe_depth += 1;
                let r = self.check_block(stmts, expected);
                self.unsafe_depth -= 1;
                r
            }
            Expr::RawAddr { mutable, place } => {
                if self.unsafe_depth == 0 {
                    return self.err(
                        "forming a raw pointer with `&raw` requires an unsafe block"
                            .to_string(),
                    );
                }
                if !matches!(
                    place.as_ref(),
                    Expr::Ident(_)
                        | Expr::Field { .. }
                        | Expr::Index { .. }
                        | Expr::Unary {
                            op: UnOp::Deref,
                            ..
                        }
                ) {
                    return self.err(
                        "cannot take `&raw` of a temporary; `&raw` needs a place with a stable address"
                            .to_string(),
                    );
                }
                let t = self.infer(place, None)?;
                Ok(Ty::RawPtr {
                    mutable: *mutable,
                    inner: Box::new(t),
                })
            }
            Expr::Asm {
                template,
                operands,
                options,
                line,
                ..
            } => self.check_asm(template, operands, options, *line),
            Expr::Loop(body) => {
                self.loop_depth += 1;
                let _ = self.check_block(body, None)?;
                self.loop_depth -= 1;
                Ok(Ty::Unit)
            }
            Expr::While { cond, body } => {
                let ct = self.infer(cond, Some(&Ty::Bool))?;
                if ct != Ty::Bool && ct != Ty::Error && ct != Ty::Never {
                    return self.err(format!(
                        "`while` condition must be `bool`, found `{ct}`"
                    ));
                }
                self.loop_depth += 1;
                let _ = self.check_block(body, None)?;
                self.loop_depth -= 1;
                Ok(Ty::Unit)
            }
            Expr::For { var, iter, body } => {
                let it = self.infer(iter, None)?;
                let elem = match &it {
                    Ty::Range(t) => (**t).clone(),
                    Ty::Array(t, _) | Ty::Slice(t) | Ty::Vec(t) => (**t).clone(),
                    Ty::Ref { inner, .. } => match inner.as_ref() {
                        Ty::Array(t, _) | Ty::Slice(t) | Ty::Vec(t) => (**t).clone(),
                        _ => {
                            return self.err(format!(
                                "cannot iterate over `{it}`; only ranges, arrays, slices and `Vec<T>` are iterable"
                            ))
                        }
                    },
                    Ty::Error => Ty::Error,
                    _ => {
                        return self.err(format!(
                            "cannot iterate over `{it}`; only ranges, arrays, slices and `Vec<T>` are iterable"
                        ))
                    }
                };
                self.scopes.push(HashMap::new());
                self.declare_var(var.clone(), elem, false, false);
                self.loop_depth += 1;
                let _ = self.check_block(body, None)?;
                self.loop_depth -= 1;
                self.scopes.pop();
                Ok(Ty::Unit)
            }
            Expr::Match { scrutinee, arms } => {
                let st = self.infer(scrutinee, None)?;
                if arms.is_empty() {
                    return self.err("`match` must have at least one arm".to_string());
                }
                let mut result_ty: Option<Ty> = None;
                for arm in arms {
                    self.scopes.push(HashMap::new());
                    self.bind_pattern(&arm.pattern, &st)?;
                    // `Never` is not an expected type (see
                    // the `if` arm above): skip it, so a diverging
                    // outer context cannot leak into an arm.
                    let arm_exp = result_ty
                        .as_ref()
                        .or(expected)
                        .filter(|t| **t != Ty::Never);
                    let at = self.infer(&arm.body, arm_exp)?;
                    self.scopes.pop();
                    match &result_ty {
                        // v1.1 (DOGFOOD item 7): a diverging arm
                        // (`return ...`) has type `Never` and does
                        // not set the match's type — the value comes
                        // from the other arms.
                        None => {
                            if at != Ty::Never {
                                result_ty = Some(at);
                            }
                        }
                        Some(rt) => {
                            if !types_match(&at, rt) {
                                return self.err(format!(
                                    "`match` arms have different types: `{rt}` vs `{at}`"
                                ));
                            }
                        }
                    }
                }
                // Phase 7: a `match` must be exhaustive (see
                // `check_exhaustive`).
                self.check_exhaustive(&st, arms)?;
                Ok(result_ty.unwrap_or(Ty::Never))
            }
            Expr::Range {
                start,
                end,
                inclusive: _,
            } => {
                let st = self.infer(start, None)?;
                let et = self.infer(end, Some(&st))?;
                if !types_match(&et, &st) {
                    return self.err(format!(
                        "range bounds have different types: `{st}` vs `{et}`"
                    ));
                }
                if !is_int(&st) && st != Ty::Error {
                    return self.err(format!("range bounds must be integers, found `{st}`"));
                }
                Ok(Ty::Range(Box::new(st)))
            }
            Expr::Cast { expr, ty } => {
                let from = self.infer(expr, None)?;
                let to = self.resolve_type(ty)?;
                if matches!(from, Ty::Ref { .. })
                    && matches!(to, Ty::RawPtr { .. })
                {
                    return self.err(
                        "cannot cast `&T` to a raw pointer; use `&raw const x`".to_string(),
                    );
                }
                let ok = match (&from, &to) {
                    _ if from == Ty::Error || to == Ty::Error => true,
                    (a, b) if is_numeric(a) && is_numeric(b) => true,
                    (Ty::Char, b) if is_int(b) => true,
                    (a, Ty::Char) if is_int(a) => true,
                    (Ty::Bool, b) if is_int(b) => true,
                    // v3.1.0: pointer <-> integer round trips.
                    (Ty::RawPtr { .. }, b) if is_int(b) => true,
                    (a, Ty::RawPtr { .. }) if is_int(a) => true,
                    (
                        Ty::RawPtr { inner: a, .. },
                        Ty::RawPtr { inner: b, .. },
                    ) if a == b => true,
                    _ => false,
                };
                if !ok {
                    return self.err(format!("cannot cast `{from}` as `{to}`"));
                }
                Ok(to)
            }
            Expr::Try(expr) => {
                let t = self.infer(expr, None)?;
                // Phase 7: `?` unwraps `Option<T>`/`Result<T, E>`,
                // and the enclosing function must return a
                // compatible type — `Option<_>` for `?` on
                // `Option`, `Result<_, E>` with the *same* error
                // type for `?` on `Result`. In particular `?` in a
                // function returning `()` is an error (SPEC §6's
                // example now puts the `?` in a helper returning
                // `Result`; `main` itself handles the `Result`
                // with `match`).
                let unwrapped = match t {
                    Ty::Named(ref name, ref args)
                        if name == "Option" && args.len() == 1 =>
                    {
                        args[0].clone()
                    }
                    Ty::Named(ref name, ref args)
                        if name == "Result" && args.len() == 2 =>
                    {
                        args[0].clone()
                    }
                    Ty::Error => return Ok(Ty::Error),
                    _ => {
                        return self.err(format!(
                            "cannot use `?` on a value of type `{t}`; expected `Option<T>` or `Result<T, E>`"
                        ))
                    }
                };
                match (&t, &self.cur_ret) {
                    (Ty::Named(n, _), Ty::Named(rn, _))
                        if n == "Option" && rn == "Option" =>
                    {
                        Ok(unwrapped)
                    }
                    (Ty::Named(n, a), Ty::Named(rn, ra))
                        if n == "Result" && rn == "Result" && a.len() == 2 && ra.len() == 2 =>
                    {
                        if a[1] == ra[1] {
                            Ok(unwrapped)
                        } else {
                            self.err(format!(
                                "cannot use `?` on `Result<T, {}>` in a function returning `Result<U, {}>`; the error types must match",
                                a[1], ra[1]
                            ))
                        }
                    }
                    (Ty::Named(n, _), _) if n == "Option" => self.err(format!(
                        "cannot use `?` on `Option<T>` in a function returning `{}`; `?` needs the enclosing function to return `Option<_>`",
                        self.cur_ret
                    )),
                    (Ty::Named(n, _), _) if n == "Result" => self.err(format!(
                        "cannot use `?` on `Result<T, E>` in a function returning `{}`; `?` needs the enclosing function to return `Result<_, E>` with the same error type",
                        self.cur_ret
                    )),
                    _ => Ok(unwrapped),
                }
            }
        }
    }

    fn int_literal(&self, s: &str, expected: Option<&Ty>) -> Result<Ty, TypeError> {
        let (digits, suffix) = split_suffix(s);
        if let Some(suf) = suffix {
            let ty = IntTy::from_name(suf).ok_or_else(|| {
                TypeError::new(format!("unknown integer suffix `{suf}` in `{s}`"), self.cur_line, 1)
            })?;
            check_int_range(digits, &ty, self.cur_line)?;
            return Ok(Ty::Int(ty));
        }
        if let Some(Ty::Int(t)) = expected {
            check_int_range(digits, t, self.cur_line)?;
            return Ok(Ty::Int(*t));
        }
        // v1.1 (DOGFOOD item 3): an integer literal where a `char`
        // is expected is a `char` literal (`'a' + 1`, `let c: char
        // = 65;`) — it must be a valid Unicode scalar value.
        if let Some(Ty::Char) = expected {
            let cleaned: String = digits.chars().filter(|c| *c != '_').collect();
            let v: u64 = cleaned.parse().map_err(|_| {
                TypeError::new(
                    format!("integer literal `{s}` is not a valid `char`"),
                    self.cur_line,
                    1,
                )
            })?;
            if v > 0x10FFFF || (0xD800..=0xDFFF).contains(&v) {
                return Err(TypeError::new(
                    format!("integer literal `{s}` is not a valid `char`"),
                    self.cur_line,
                    1,
                ));
            }
            return Ok(Ty::Char);
        }
        check_int_range(digits, &IntTy::I32, self.cur_line)?;
        Ok(Ty::Int(IntTy::I32))
    }

    fn float_literal(&self, s: &str, expected: Option<&Ty>) -> Result<Ty, TypeError> {
        let (_, suffix) = split_suffix(s);
        if let Some(suf) = suffix {
            let ty = FloatTy::from_name(suf).ok_or_else(|| {
                TypeError::new(format!("unknown float suffix `{suf}` in `{s}`"), self.cur_line, 1)
            })?;
            return Ok(Ty::Float(ty));
        }
        if let Some(Ty::Float(t)) = expected {
            return Ok(Ty::Float(*t));
        }
        Ok(Ty::Float(FloatTy::F64))
    }

    fn infer_ident(&mut self, name: &str, expected: Option<&Ty>) -> Result<Ty, TypeError> {
        if let Some(v) = self.lookup_var(name) {
            return Ok(v.ty.clone());
        }
        if let Some(t) = self.consts.get(name) {
            // Phase 7: a const from another module must be `pub`.
            self.check_visible(name)?;
            return Ok(t.clone());
        }
        if name == "None" {
            return match expected {
                Some(Ty::Named(n, _)) if n == "Option" => Ok(expected.unwrap().clone()),
                Some(Ty::Error) => Ok(Ty::Error),
                _ => self.err(
                    "cannot infer the type of `None`; add a type annotation (expected `Option<T>`)"
                        .to_string(),
                ),
            };
        }
        // v4.11: a bare function name coerces to a `fn` type
        // where one is expected (docs/design/V4.11.md §2.2).
        if let Some(sig) = self.fns.get(name).cloned() {
            let sig_fn = Ty::Fn(
                sig.params.iter().map(|(_, t)| t.clone()).collect(),
                Box::new(sig.ret.clone()),
            );
            match expected {
                Some(Ty::Fn(_, _)) => {
                    if !sig.type_params.is_empty() {
                        return self.err(format!(
                            "generic function `{name}` cannot be used as a `fn` value; wrap it in a closure"
                        ));
                    }
                    if self.async_fns.contains_key(name) {
                        return self.err(format!(
                            "async function `{name}` cannot be used as a `fn` value"
                        ));
                    }
                    if sig.is_unsafe {
                        return self.err(format!(
                            "unsafe function `{name}` cannot be used as a `fn` value; wrap it in a closure with an `unsafe` block"
                        ));
                    }
                    self.check_visible(name)?;
                    if !types_match(&sig_fn, expected.unwrap()) {
                        return self.err(format!(
                            "function `{name}` has type `{sig_fn}` but the expected type is `{}`",
                            expected.unwrap()
                        ));
                    }
                    return Ok(sig_fn);
                }
                _ => {
                    return self.err(format!(
                        "`{name}` is a function of type `{sig_fn}`; give it a `fn` type to use it as a value, e.g. `let f: {sig_fn} = {name};`"
                    ));
                }
            }
        }
        if matches!(name, "Some" | "Ok" | "Err") {
            return self.err(format!(
                "enum variant `{name}` takes arguments; call it like `{name}(...)`"
            ));
        }
        if name.contains("::") {
            // A zero-field enum variant used as a value, e.g. `Color::Red`.
            if let Ok((enum_name, fields)) = self.resolve_variant(name) {
                if fields.is_empty() {
                    return Ok(Ty::Named(enum_name, vec![]));
                }
                return self.err(format!(
                    "enum variant `{name}` takes {} argument(s); call it like `{name}(...)`",
                    fields.len()
                ));
            }
            return self.err(format!("unknown value `{name}`"));
        }
        self.err(format!("unknown variable `{name}`"))
    }

    fn infer_binary(
        &mut self,
        op: BinOp,
        left: &Expr,
        right: &Expr,
    ) -> Result<Ty, TypeError> {
        use BinOp::*;
        // v4.8 (docs/design/V4.8.md §2/§3): SIMD vector operators.
        // Peek at the left type first only when it could be a
        // vector: inferring it here and again in the arms below
        // would double-record LSP info, so this branch handles
        // every operator for a vector left operand itself.
        let lt0 = {
            let lt = self.infer(left, None)?;
            if let Some((vname, _, _)) = simd_of_ty(&lt) {
                let vname = vname.to_string();
                match op {
                    Add | Sub | Mul | Div | BitAnd | BitOr | BitXor => {
                        let rt = self.infer(right, Some(&lt))?;
                        if !types_match(&lt, &rt) {
                            let sym = match op {
                                Add => "+",
                                Sub => "-",
                                Mul => "*",
                                Div => "/",
                                BitAnd => "&",
                                BitOr => "|",
                                _ => "^",
                            };
                            return self.err(format!(
                                "cannot apply `{sym}` to values of types `{lt}` and `{rt}`; SIMD operands must have the same vector type (broadcast a scalar with `{vname}::splat(x)`)"
                            ));
                        }
                        return Ok(lt);
                    }
                    Eq | NotEq | Lt | LtEq | Gt | GtEq => {
                        let _ = self.infer(right, Some(&lt))?;
                        let sym = match op {
                            Eq => "==",
                            NotEq => "!=",
                            Lt => "<",
                            LtEq => "<=",
                            Gt => ">",
                            _ => ">=",
                        };
                        let method = match op {
                            Eq => "cmp_eq",
                            NotEq => "cmp_ne",
                            Lt => "cmp_lt",
                            LtEq => "cmp_le",
                            Gt => "cmp_gt",
                            _ => "cmp_ge",
                        };
                        return self.err(format!(
                            "`{sym}` is not defined for SIMD vector type `{lt}`; use `a.{method}(b)` for a lane-wise mask, then `.any()` / `.all()`"
                        ));
                    }
                    _ => {
                        let _ = self.infer(right, None)?;
                        let sym = match op {
                            Mod => "%",
                            Shl => "<<",
                            Shr => ">>",
                            And => "&&",
                            _ => "||",
                        };
                        return self.err(format!(
                            "cannot apply `{sym}` to values of type `{lt}`; SIMD vectors support `+ - * / & | ^` and the `cmp_*` methods"
                        ));
                    }
                }
            }
            // Not a vector: fall through to the scalar arms,
            // reusing this single inference of the left operand
            // (inferring it again per arm would be exponential
            // on left-nested expressions).
            lt
        };
        match op {
            And | Or => {
                let lt = lt0.clone();
                let rt = self.infer(right, Some(&Ty::Bool))?;
                if (lt != Ty::Bool && lt != Ty::Error && lt != Ty::Never)
                    || (rt != Ty::Bool && rt != Ty::Error && rt != Ty::Never)
                {
                    let sym = if op == And { "&&" } else { "||" };
                    return self.err(format!(
                        "`{sym}` requires `bool` operands, found `{lt}` and `{rt}`"
                    ));
                }
                Ok(Ty::Bool)
            }
            Eq | NotEq => {
                let lt = lt0.clone();
                let rt = self.infer(right, Some(&lt))?;
                // B0b: `String` and `&str` compare by contents in
                // either order (previously `String == &str` and
                // `String != &str` were both rejected even though
                // `String == String` worked).
                let str_ref = Ty::Ref {
                    mutable: false,
                    inner: Box::new(Ty::Str),
                };
                let str_pair = (lt == Ty::String && rt == str_ref)
                    || (lt == str_ref && rt == Ty::String);
                if !types_match(&lt, &rt) && !str_pair {
                    let sym = if op == Eq { "==" } else { "!=" };
                    return self.err(format!(
                        "cannot compare `{lt}` with `{rt}` using `{sym}`"
                    ));
                }
                Ok(Ty::Bool)
            }
            Lt | LtEq | Gt | GtEq => {
                let lt = lt0.clone();
                let rt = self.infer(right, Some(&lt))?;
                // v1.1 (DOGFOOD item 2): `String`/`&str` order
                // lexicographically (byte-wise), in either
                // combination — like `==`/`!=` already do (B0b).
                let str_ref = Ty::Ref {
                    mutable: false,
                    inner: Box::new(Ty::Str),
                };
                let str_pair = (lt == Ty::String && rt == str_ref)
                    || (lt == str_ref && rt == Ty::String);
                if !types_match(&lt, &rt) && !str_pair {
                    let sym = match op {
                        Lt => "<",
                        LtEq => "<=",
                        Gt => ">",
                        _ => ">=",
                    };
                    return self.err(format!(
                        "cannot compare `{lt}` with `{rt}` using `{sym}`"
                    ));
                }
                if !is_numeric(&lt)
                    && lt != Ty::Char
                    && lt != Ty::String
                    && lt != str_ref
                    && lt != Ty::Error
                {
                    return self.err(format!(
                        "cannot order values of type `{lt}`; only numbers, `char` and strings can be compared with `<`, `<=`, `>`, `>=`"
                    ));
                }
                Ok(Ty::Bool)
            }
            Add | Sub | Mul | Div | Mod => {
                let lt = lt0.clone();
                // B0b: `+` concatenates strings: `String`/`&str` in
                // any combination, borrowing both operands, and
                // returns a fresh `String`. Only `+` is a string
                // operation; `-`/`*`/`/`/`%` on strings are errors.
                if op == Add {
                    let str_ref = Ty::Ref {
                        mutable: false,
                        inner: Box::new(Ty::Str),
                    };
                    let is_str = |t: &Ty| *t == Ty::String || *t == str_ref;
                    if is_str(&lt) {
                        let rt = self.infer(right, None)?;
                        if is_str(&rt) {
                            return Ok(Ty::String);
                        }
                        return self.err(format!(
                            "cannot apply `+` to values of types `{lt}` and `{rt}`"
                        ));
                    }
                }
                let rt = self.infer(right, Some(&lt))?;
                if !types_match(&lt, &rt) {
                    let sym = match op {
                        Add => "+",
                        Sub => "-",
                        Mul => "*",
                        Div => "/",
                        _ => "%",
                    };
                    return self.err(format!(
                        "cannot apply `{sym}` to values of types `{lt}` and `{rt}`"
                    ));
                }
                // v1.1 (DOGFOOD item 3): `char` arithmetic — `c -
                // '0'`, `'a' + 1` — is integer arithmetic on code
                // points, and the result is a `char`.
                if lt == Ty::Char {
                    return Ok(Ty::Char);
                }
                // v1.1 (floats): `%` is not defined for floats
                // (no `fmod` yet); `+ - * /` work on f32/f64.
                if op == Mod && matches!(lt, Ty::Float(_)) {
                    return self.err(
                        "cannot apply `%` to values of type `f64`; `%` is not defined for floats"
                            .to_string(),
                    );
                }
                if !is_numeric(&lt) && lt != Ty::Error {
                    let sym = match op {
                        Add => "+",
                        Sub => "-",
                        Mul => "*",
                        Div => "/",
                        _ => "%",
                    };
                    return self.err(format!(
                        "cannot apply `{sym}` to values of type `{lt}`; only numbers support arithmetic"
                    ));
                }
                Ok(lt)
            }
            BitAnd | BitOr | BitXor => {
                let lt = lt0.clone();
                let rt = self.infer(right, Some(&lt))?;
                if !types_match(&lt, &rt) || (!is_int(&lt) && lt != Ty::Error) {
                    let sym = match op {
                        BitAnd => "&",
                        BitOr => "|",
                        _ => "^",
                    };
                    return self.err(format!(
                        "cannot apply `{sym}` to values of types `{lt}` and `{rt}`; only integers support bitwise operators"
                    ));
                }
                Ok(lt)
            }
            Shl | Shr => {
                let lt = lt0.clone();
                let rt = self.infer(right, None)?;
                if !is_int(&lt) || !is_int(&rt) {
                    if lt != Ty::Error && rt != Ty::Error {
                        let sym = if op == Shl { "<<" } else { ">>" };
                        return self.err(format!(
                            "cannot apply `{sym}` to values of types `{lt}` and `{rt}`; both sides must be integers"
                        ));
                    }
                }
                Ok(lt)
            }
        }
    }
}

impl Checker {
    // ---------- calls / macros / enum constructors ----------

    /// Unify a generic function's parameter type with an argument's
    /// actual type (Phase 8): bind each type parameter in `params`
    /// to the corresponding part of `actual`, or report a type
    /// mismatch when the shapes disagree.
    /// v4.0 (§3): after inferring a generic call's type parameters,
/// record the associated-type projections they imply, so a return
/// type mentioning `T::Item` substitutes to the concrete
/// definition. For each inferred `T = Concrete`, each bound trait
/// of `T` that has an impl for `Concrete` contributes a
/// `"T::Assoc" -> def` entry (the same key shape the IR's
/// monomorphization uses — `subst_ty` picks it up by the full
/// `"T::Item"` name). When `Concrete` is itself a type parameter
/// (`U`), the projection stays opaque, renamed to `U::Assoc`.
fn add_assoc_subst(
    &mut self,
    subst: &mut HashMap<String, Ty>,
    type_params: &[TypeParam],
) -> Result<(), TypeError> {
    for tp in type_params {
        let Some(concrete) = subst.get(&tp.name).cloned() else {
            continue;
        };
        if let Ty::Named(cname, cargs) = &concrete {
            if cargs.is_empty() && self.type_params.contains(cname) {
                for bound in &tp.bounds {
                    if let Some((assocs, _)) = self.trait_assoc.get(bound) {
                        for assoc in assocs {
                            subst.insert(
                                format!("{}::{assoc}", tp.name),
                                Ty::Named(format!("{cname}::{assoc}"), vec![]),
                            );
                        }
                    }
                }
                continue;
            }
        }
        let Some(recv_ast) = crate::traits::ty_to_ast(&concrete) else {
            continue;
        };
        for bound in &tp.bounds {
            let Some(imp) = self.trait_impls.iter().find(|i| {
                i.trait_name == *bound && i.target == recv_ast
            }) else {
                continue;
            };
            for (assoc, def) in &imp.assoc_types {
                let def_ty = self.resolve_type(def)?;
                subst.insert(format!("{}::{assoc}", tp.name), def_ty);
            }
        }
    }
    Ok(())
}

fn unify_param(
        &self,
        param: &Ty,
        actual: &Ty,
        type_params: &[TypeParam],
        subst: &mut HashMap<String, Ty>,
    ) -> Result<(), TypeError> {
        // A bare type parameter binds to the whole actual type.
        if let Ty::Named(name, args) = param {
            if args.is_empty() && type_params.iter().any(|t| t.name == *name) {
                if let Some(bound) = subst.get(name) {
                    if !types_match(bound, actual) {
                        return Err(TypeError::new(
                            format!(
                                "type parameter `{name}` has conflicting types `{bound}` and `{actual}`"
                            ),
                            self.cur_line,
                            1,
                        ));
                    }
                } else {
                    subst.insert(name.clone(), actual.clone());
                }
                return Ok(());
            }
        }
        // Recurse structurally through matching constructors.
        let pairs: Option<Vec<(&Ty, &Ty)>> = match (param, actual) {
            (Ty::Vec(p), Ty::Vec(a))
            | (Ty::Box(p), Ty::Box(a))
            | (Ty::Slice(p), Ty::Slice(a))
            | (Ty::Array(p, _), Ty::Array(a, _))
            | (Ty::Range(p), Ty::Range(a)) => Some(vec![(p, a)]),
            (
                Ty::Ref {
                    inner: p, ..
                },
                Ty::Ref {
                    inner: a, ..
                },
            ) => Some(vec![(p, a)]),
            (Ty::Named(pn, pargs), Ty::Named(an, aargs))
                if pn == an && pargs.len() == aargs.len() =>
            {
                Some(pargs.iter().zip(aargs.iter()).collect())
            }
            (Ty::Tuple(pe), Ty::Tuple(ae)) if pe.len() == ae.len() => {
                Some(pe.iter().zip(ae.iter()).collect())
            }
            // v4.11: `fn(P...) -> R` unifies component-wise, so
            // `apply<T>(f: fn(T) -> T, x: T)` binds `T` from a
            // closure value's signature.
            (Ty::Fn(pp, pr), Ty::Fn(ap, ar)) if pp.len() == ap.len() => {
                let mut pairs: Vec<(&Ty, &Ty)> =
                    pp.iter().zip(ap.iter()).collect();
                pairs.push((pr, ar));
                Some(pairs)
            }
            _ => None,
        };
        if let Some(pairs) = pairs {
            for (p, a) in pairs {
                self.unify_param(p, a, type_params, subst)?;
            }
            return Ok(());
        }
        if !self.types_match_c(param, actual) {
            return Err(TypeError::new(
                format!("argument has wrong type: expected `{param}`, found `{actual}`"),
                self.cur_line,
                1,
            ));
        }
        Ok(())
    }

    /// v4.0: attach the known concrete type to an `impl Trait`
    /// return type, when the producing function has already been
    /// checked (§8.5). The caller then sees the opaque type with
    /// its concrete type available for `Send` checks and for
    /// trait-method resolution. Returns the type unchanged when
    /// it is not an `impl Trait` return, or when the producer
    /// has not been checked yet.
    fn attach_impl_concrete(&self, name: &str, ret: Ty) -> Ty {
        match ret {
            Ty::ImplTrait(tr, _) => {
                let concrete = self
                    .impl_trait_concrete
                    .get(name)
                    .cloned()
                    .map(Box::new);
                Ty::ImplTrait(tr, concrete)
            }
            _ => ret,
        }
    }

    /// Resolve a trait method call `recv.method(args)` (v1.1).
    /// Returns `Ok(Some(ret))` when a trait provides the method for
    /// the receiver's type, `Ok(None)` when no trait does (the
    /// caller then reports its usual "no method" error), and `Err`
    /// on an ambiguous method or a mismatched call. The receiver
    /// may be a concrete value (resolved through `trait_impls`) or
    /// a type parameter in scope (resolved through its bounds).
    /// The receiver is auto-borrowed for `&self` / `&mut self`
    /// methods, like the expansion pass does for inherent methods.
    fn try_trait_call(
        &mut self,
        base: &Expr,
        name: &str,
        args: &[Expr],
    ) -> Result<Option<Ty>, TypeError> {
        let bt = self.infer(base, None)?;
        if bt == Ty::Error {
            return Ok(Some(Ty::Error));
        }
        // The receiver type, with any reference stripped; `is_ref`
        // / `is_mut_ref` record how it was borrowed, for the self
        // kind check below.
        let (recv_ty, is_ref, is_mut_ref) = match &bt {
            Ty::Ref { mutable, inner } => ((**inner).clone(), true, *mutable),
            _ => (bt.clone(), false, false),
        };
        // v4.0: a `dyn Trait` / `impl Trait` receiver resolves
        // through the trait declaration (§2.3/§8.5): there is no
        // concrete impl to look up, so the method is taken from
        // the trait and its signature is used as declared (object
        // safety guarantees a `dyn` method never mentions `Self`
        // except as the receiver; an `impl Trait` value uses its
        // known concrete type for `Self` when available).
        if let Ty::Dyn(tr) = &recv_ty {
            let Some(methods) = self.traits.get(tr) else {
                return Ok(None);
            };
            let Some(method) = methods.iter().find(|m| m.name == name).cloned()
            else {
                return self.err(format!(
                    "method `{name}` is not a method of trait `{tr}`"
                ));
            };
            let dummy = Type::Named("i32".to_string(), vec![]);
            let ret = self.check_trait_call_sig(
                base, name, args, tr, &method, &dummy, is_ref, is_mut_ref,
            )?;
            return Ok(Some(ret));
        }
        if let Ty::ImplTrait(tr, concrete) = &recv_ty {
            let Some(methods) = self.traits.get(tr) else {
                return Ok(None);
            };
            let Some(method) = methods.iter().find(|m| m.name == name).cloned()
            else {
                return self.err(format!(
                    "method `{name}` is not a method of trait `{tr}`"
                ));
            };
            let recv_ast = concrete
                .as_ref()
                .and_then(|c| crate::traits::ty_to_ast(c))
                .unwrap_or_else(|| Type::Named("i32".to_string(), vec![]));
            let ret = self.check_trait_call_sig(
                base, name, args, tr, &method, &recv_ast, is_ref, is_mut_ref,
            )?;
            return Ok(Some(ret));
        }
        let Some(recv_ast) = crate::traits::ty_to_ast(&recv_ty) else {
            return Ok(None);
        };
        // A type-parameter receiver resolves through its bounds; a
        // concrete receiver through the recorded impls.
        let resolved = match &recv_ty {
            Ty::Named(t, a)
                if a.is_empty() && self.type_params.contains(t) =>
            {
                let bounds = self
                    .type_param_bounds
                    .get(t)
                    .cloned()
                    .unwrap_or_default();
                crate::traits::resolve_trait_method_for_param(
                    &self.traits, name, &bounds,
                )
                .map_err(|m| TypeError::new(m, self.cur_line, 1))?
            }
            _ => crate::traits::resolve_trait_method(
                &self.traits,
                &self.trait_impls,
                name,
                &recv_ast,
            )
            .map_err(|m| TypeError::new(m, self.cur_line, 1))?,
        };
        let Some((trait_name, method)) = resolved else {
            return Ok(None);
        };
        let ret = self.check_trait_call_sig(
            base, name, args, &trait_name, &method, &recv_ast, is_ref, is_mut_ref,
        )?;
        Ok(Some(ret))
    }

    /// Check a trait method call once the method is resolved:
    /// the receiver must fit the method's self kind, the
    /// arguments must match the signature (with `Self` replaced
    /// by `recv_ast`), and a generic method's type parameters
    /// are inferred from the arguments (§5). Returns the return
    /// type.
    fn check_trait_call_sig(
        &mut self,
        base: &Expr,
        name: &str,
        args: &[Expr],
        trait_name: &str,
        method: &TraitMethod,
        recv_ast: &Type,
        is_ref: bool,
        is_mut_ref: bool,
    ) -> Result<Ty, TypeError> {
        let Some(kind) = crate::traits::trait_self_kind(method) else {
            return self.err(format!(
                "internal error: trait method `{name}` of trait `{trait_name}` has no `self` parameter"
            ));
        };
        // The receiver must fit the method's self kind: by value
        // moves it (a reference cannot be moved out of), `&self`
        // borrows it (a `&mut` reborrows as shared), `&mut self`
        // mutably borrows it (the receiver must be a mutable
        // place, or an existing `&mut` reborrow).
        match kind {
            SelfKind::ByValue => {
                if is_ref {
                    return self.err(format!(
                        "method `{name}` takes `self` by value, but the receiver is a reference; dereference it first"
                    ));
                }
            }
            SelfKind::Ref => {}
            SelfKind::RefMut => {
                if is_ref && !is_mut_ref {
                    return self.err(
                        "cannot borrow as mutable through an immutable reference"
                            .to_string(),
                    );
                }
                if !is_ref {
                    self.check_mutable_place(base)?;
                }
            }
        }
        // The method's signature, with `Self` replaced by the
        // receiver type (or the type parameter, for a bound call).
        let (params, ret) = crate::traits::subst_trait_sig(method, recv_ast);
        // v4.0 (§3): the signature may mention `Self::Item`.
        // `subst_trait_sig` only replaces a bare `Self`, so a
        // projection survives it and `resolve_type` would reject
        // it as outside a trait/impl. For a concrete receiver,
        // substitute the impl's associated-type definition; for
        // a type-parameter receiver, rewrite it to `T::Item`
        // (opaque — the bound declares it). A `dyn` receiver
        // cannot reach here with an associated type (object
        // safety, §2.3 rule 4), and no impl means no substitution.
        let (params, ret) = match recv_ast {
            Type::Named(recv_name, recv_args)
                if recv_args.is_empty()
                    && self.type_params.contains(recv_name) =>
            {
                (
                    params
                        .iter()
                        .map(|p| crate::ast::subst_self_assoc_base(p, recv_name))
                        .collect(),
                    ret.as_ref()
                        .map(|r| crate::ast::subst_self_assoc_base(r, recv_name)),
                )
            }
            _ => {
                if let Some(imp) = self.trait_impls.iter().find(|i| {
                    i.trait_name == trait_name && i.target == *recv_ast
                }) {
                    let defs = &imp.assoc_types;
                    (
                        params
                            .iter()
                            .map(|p| crate::ast::subst_self_assoc_ty(p, defs))
                            .collect(),
                        ret.as_ref()
                            .map(|r| crate::ast::subst_self_assoc_ty(r, defs)),
                    )
                } else {
                    (params, ret)
                }
            }
        };
        if args.len() + 1 != params.len() {
            return self.err(format!(
                "method `{name}` takes {} argument(s), got {}",
                params.len() - 1,
                args.len()
            ));
        }
        // v4.0 (§5): a generic trait method's own type
        // parameters are in scope while its signature is
        // resolved (a parameter may mention one, e.g. `x: T`)
        // and while its arguments are inferred; the caller's
        // own type parameters stay in scope too (the receiver
        // may mention them). Restored before returning.
        let saved_tps = self.type_params.clone();
        let saved_bounds = self.type_param_bounds.clone();
        for tp in &method.type_params {
            self.type_params.insert(tp.name.clone());
            self.type_param_bounds
                .insert(tp.name.clone(), tp.bounds.clone());
        }
        let mut param_tys: Vec<Ty> = Vec::with_capacity(params.len());
        for p in &params {
            param_tys.push(self.resolve_type(p)?);
        }
        let ret_ty = match &ret {
            Some(t) => self.resolve_type(t)?,
            None => Ty::Unit,
        };
        // A generic method in the trait impl (its own type
        // parameters pass through to the generated free fn) infers
        // them from the non-receiver arguments, like a generic
        // free function.
        let mangled = trait_method_fn_name(trait_name, recv_ast, name);
        // v3.1.0 (§2.4): an `unsafe fn` trait method needs `unsafe`
        // at the call site, like any other unsafe function.
        if let Some(sig) = self.fns.get(&mangled) {
            if sig.is_unsafe && self.unsafe_depth == 0 {
                return self.err(format!(
                    "call to unsafe function '{name}' requires an unsafe block"
                ));
            }
        }
        if let Some(sig) = self.fns.get(&mangled).cloned() {
            if !sig.type_params.is_empty() {
                let mut subst: HashMap<String, Ty> = HashMap::new();
                for (arg, pty) in args.iter().zip(param_tys.iter().skip(1)) {
                    let at = self.infer(arg, Some(pty))?;
                    self.unify_param(pty, &at, &sig.type_params, &mut subst)?;
                }
                for tp in &sig.type_params {
                    if !subst.contains_key(&tp.name) {
                        return self.err(format!(
                            "cannot infer type parameter `{}` for method `{name}`; every type parameter must appear in a parameter type (v1.1 has no turbofish syntax)",
                            tp.name
                        ));
                    }
                }
                // v4.0 (§3): a return type mentioning `T::Item`
                // substitutes to the inferred concrete type's
                // associated-type definition.
                self.add_assoc_subst(&mut subst, &sig.type_params)?;
                self.type_params = saved_tps;
                self.type_param_bounds = saved_bounds;
                return Ok(subst_ty(&ret_ty, &subst));
            }
        }
        for (arg, pty) in args.iter().zip(param_tys.iter().skip(1)) {
            let at = self.infer(arg, Some(pty))?;
            if !self.types_match_c(&at, pty) {
                return self.err(format!(
                    "argument to method `{name}` has wrong type: expected `{pty}`, found `{at}`"
                ));
            }
        }
        self.type_params = saved_tps;
        self.type_param_bounds = saved_bounds;
        Ok(ret_ty)
    }

    /// `std::net` (docs/design/NET.md §1.1): `TcpListener::bind(addr)` /
    /// `TcpStream::connect(addr)` / `UdpSocket::bind(addr)` — one
    /// `&str` address argument, returning
    /// `Result<Handle, String>`. `name` is the bare handle name
    /// for the return type and the error text.
    fn infer_net_bind(
        &mut self,
        args: &[Expr],
        name: &str,
    ) -> Result<Ty, TypeError> {
        if args.len() != 1 {
            return self.err(format!(
                "`std::net::{name}::{} takes 1 argument, got {}",
                if name == "TcpStream" { "connect" } else { "bind" },
                args.len()
            ));
        }
        let str_ref = Ty::Ref {
            mutable: false,
            inner: Box::new(Ty::Str),
        };
        let at = self.infer(&args[0], Some(&str_ref))?;
        if !types_match(&at, &str_ref) {
            return self.err(format!(
                "`std::net::{name}::{} expects `&str`, found `{at}`",
                if name == "TcpStream" { "connect" } else { "bind" },
            ));
        }
        Ok(Ty::Named(
            "Result".to_string(),
            vec![Ty::Named(name.to_string(), vec![]), Ty::String],
        ))
    }

    /// v3.1.0 (§4.2 rule 5): record a non-volatile access to a
    /// raw pointer held in a local, by its name.
    fn record_nonvolatile(&mut self, e: &Expr) {
        if let Expr::Ident(name) = e {
            self.nonvolatile_names.insert(name.clone());
        }
    }

    /// v3.1.0 (§4.2 rule 5): record a volatile access to a raw
    /// pointer held in a local, by its name.
    fn record_volatile(&mut self, e: &Expr) {
        if let Expr::Ident(name) = e {
            self.volatile_names.insert(name.clone());
        }
    }

    /// v3.1.0: require `unsafe` for an operation, with the
    /// operation's name in the message.
    fn require_unsafe(&self, what: &str) -> Result<(), TypeError> {
        if self.unsafe_depth == 0 {
            return self.err(format!("{what} requires an unsafe block"));
        }
        Ok(())
    }

    /// v3.1.0 (§5): check one `asm!` macro call. Returns `()`.
    fn check_asm(
        &mut self,
        template: &str,
        operands: &[AsmOperand],
        options: &[String],
        _line: usize,
    ) -> Result<Ty, TypeError> {
        self.require_unsafe("inline asm")?;
        for opt in options {
            if !matches!(
                opt.as_str(),
                "nostack" | "nomem" | "preserves_flags" | "readonly"
            ) {
                return self.err(format!(
                    "unknown asm! option '{opt}' (valid options: nostack, nomem, preserves_flags, readonly)"
                ));
            }
        }
        // Placeholder validation: `{{` / `}}` are escapes, `{n}`
        // must name an existing operand, `{}` is an error.
        let bytes = template.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'{' => {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                        i += 2;
                        continue;
                    }
                    let mut j = i + 1;
                    let mut num = String::new();
                    while j < bytes.len() && bytes[j].is_ascii_digit() {
                        num.push(bytes[j] as char);
                        j += 1;
                    }
                    if num.is_empty() || j >= bytes.len() || bytes[j] != b'}' {
                        return self.err(
                            "asm! placeholders must be numbered, e.g. {0}".to_string(),
                        );
                    }
                    let idx: usize = num.parse().unwrap_or(usize::MAX);
                    if idx >= operands.len() {
                        return self.err(format!(
                            "asm! template refers to operand {{{idx}}} but there are only {} operand(s)",
                            operands.len()
                        ));
                    }
                    i = j + 1;
                }
                b'}' => {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'}' {
                        i += 2;
                        continue;
                    }
                    return self.err(
                        "unmatched `}` in asm! template; write `}}` for a literal `}`"
                            .to_string(),
                    );
                }
                _ => i += 1,
            }
        }
        // Named-register validation: no `rsp`/`rip`, no duplicates.
        let mut named: Vec<&str> = Vec::new();
        for op in operands {
            let reg = match op {
                AsmOperand::In { reg, .. }
                | AsmOperand::Out { reg, .. }
                | AsmOperand::InOut { reg, .. } => reg.as_deref(),
                AsmOperand::Const(_) => None,
            };
            if let Some(r) = reg {
                if r == "rsp" || r == "rip" {
                    return self.err(
                        "asm! may not use rsp or rip as an operand register".to_string(),
                    );
                }
                if named.contains(&r) {
                    return self.err(format!(
                        "asm! uses register '{r}' for two operands in one asm! block"
                    ));
                }
                named.push(r);
            }
        }
        // Operand types.
        for op in operands {
            match op {
                AsmOperand::In { expr, .. } => {
                    let t = self.infer(expr, None)?;
                    if !matches!(
                        t,
                        Ty::Int(_)
                            | Ty::Bool
                            | Ty::Char
                            | Ty::RawPtr { .. }
                            | Ty::Ref { .. }
                            | Ty::Error
                    ) {
                        return self.err(format!(
                            "asm! operand has unsupported type `{t}`; only integers, bool, char, raw pointers and references may be passed to asm!"
                        ));
                    }
                }
                AsmOperand::Out { place, .. } | AsmOperand::InOut { place, .. } => {
                    let t = self.infer(place, None)?;
                    if !matches!(
                        t,
                        Ty::Int(_)
                            | Ty::Bool
                            | Ty::Char
                            | Ty::RawPtr { .. }
                            | Ty::Error
                    ) {
                        return self.err(format!(
                            "asm! operand has unsupported type `{t}`; only integers, bool, char and raw pointers may be passed out of asm!"
                        ));
                    }
                }
                AsmOperand::Const(e) => {
                    if self.const_int_value(e).is_none() {
                        return self.err(
                            "asm! const operand must be a compile-time integer constant"
                                .to_string(),
                        );
                    }
                }
            }
        }
        Ok(Ty::Unit)
    }

    /// v3.1.0 (§5): evaluate an `asm!` `const(...)` operand, when it
    /// is a compile-time integer constant (literal, `const` item,
    /// or constant-foldable integer expression).
    fn const_int_value(&self, e: &Expr) -> Option<i64> {
        match e {
            Expr::Int(s) => {
                let (digits, _) = split_suffix(s);
                let cleaned: String = digits.chars().filter(|c| *c != '_').collect();
                cleaned.parse::<i64>().ok()
            }
            Expr::Ident(name) => {
                if self.consts.contains_key(name) {
                    Some(0) // value unknown here; presence is enough
                } else {
                    None
                }
            }
            Expr::Unary {
                op: UnOp::Neg,
                expr,
            } => self.const_int_value(expr).map(|v| v.wrapping_neg()),
            Expr::Binary { op, left, right } => {
                let l = self.const_int_value(left)?;
                let r = self.const_int_value(right)?;
                match op {
                    BinOp::Add => Some(l.wrapping_add(r)),
                    BinOp::Sub => Some(l.wrapping_sub(r)),
                    BinOp::Mul => Some(l.wrapping_mul(r)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// v3.1.0 (§2.3, §4): methods on a raw-pointer receiver.
    fn infer_raw_ptr_method(
        &mut self,
        base: &Expr,
        name: &str,
        mutable: &bool,
        inner: &Ty,
        args: &[Expr],
    ) -> Result<Ty, TypeError> {
        let ptr_ty = Ty::RawPtr {
            mutable: *mutable,
            inner: Box::new(inner.clone()),
        };
        match name {
            "is_null" => {
                if !args.is_empty() {
                    return self.err(format!(
                        "`is_null` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                Ok(Ty::Bool)
            }
            "offset" | "add" | "sub" => {
                self.require_unsafe("raw-pointer arithmetic")?;
                if args.len() != 1 {
                    return self.err(format!(
                        "`{name}` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let at = self.infer(&args[0], None)?;
                if !is_int(&at) && at != Ty::Error {
                    return self.err(format!(
                        "`{name}` expects an integer argument, found `{at}`"
                    ));
                }
                self.record_nonvolatile(base);
                Ok(ptr_ty)
            }
            "read" => {
                self.require_unsafe("dereferencing a raw pointer")?;
                if !args.is_empty() {
                    return self.err(format!(
                        "`read` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                self.record_nonvolatile(base);
                Ok(inner.clone())
            }
            "write" => {
                self.require_unsafe("dereferencing a raw pointer")?;
                if !*mutable {
                    return self.err(
                        "cannot write through a `*const T`; use a `*mut T`".to_string(),
                    );
                }
                if args.len() != 1 {
                    return self.err(format!(
                        "`write` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let at = self.infer(&args[0], Some(inner))?;
                if !types_match_or_coerce(&at, inner) {
                    return self.err(format!(
                        "`write` expects `{inner}`, found `{at}`"
                    ));
                }
                self.record_nonvolatile(base);
                Ok(Ty::Unit)
            }
            "read_volatile" => {
                self.require_unsafe("volatile access")?;
                if !args.is_empty() {
                    return self.err(format!(
                        "`read_volatile` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                if !is_volatile_scalar(inner) {
                    return self.err(format!(
                        "volatile access requires an integer, bool or char type, not {inner}"
                    ));
                }
                self.record_volatile(base);
                Ok(inner.clone())
            }
            "write_volatile" => {
                self.require_unsafe("volatile access")?;
                if !*mutable {
                    return self.err(
                        "cannot write through a `*const T`; use a `*mut T`".to_string(),
                    );
                }
                if args.len() != 1 {
                    return self.err(format!(
                        "`write_volatile` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                if !is_volatile_scalar(inner) {
                    return self.err(format!(
                        "volatile access requires an integer, bool or char type, not {inner}"
                    ));
                }
                let at = self.infer(&args[0], Some(inner))?;
                if !types_match_or_coerce(&at, inner) {
                    return self.err(format!(
                        "`write_volatile` expects `{inner}`, found `{at}`"
                    ));
                }
                self.record_volatile(base);
                Ok(Ty::Unit)
            }
            _ => unreachable!(),
        }
    }


    /// v4.8 (docs/design/V4.8.md §4/§5): check a `load`/`store`
    /// data argument: `&[lane]` / `&Vec<lane>` for load,
    /// `&mut [lane]` / `&mut Vec<lane>` for store.
    fn check_simd_data_arg(
        &mut self,
        arg: &Expr,
        lane: &Ty,
        mutable: bool,
        what: &str,
    ) -> Result<(), TypeError> {
        let at = self.infer(arg, None)?;
        let ok = match &at {
            Ty::Ref { mutable: m, inner } => {
                (!mutable || *m)
                    && match inner.as_ref() {
                        Ty::Slice(e) | Ty::Vec(e) => **e == *lane,
                        _ => false,
                    }
            }
            _ => false,
        };
        if !ok {
            let want = if mutable {
                format!("`&mut [{lane}]` or `&mut Vec<{lane}>`")
            } else {
                format!("`&[{lane}]` or `&Vec<{lane}>`")
            };
            return self.err(format!(
                "`{what}` expects {want} as its data argument, found `{at}`"
            ));
        }
        Ok(())
    }

    /// v4.8: `f32x4::splat(x)` / `::new(lanes...)` /
    /// `::load(data, offset)` (V4.8.md §4/§5). Returns `Ok(None)`
    /// when `name` is not a SIMD associated function.
    fn infer_simd_assoc(
        &mut self,
        name: &str,
        args: &[Expr],
    ) -> Result<Option<Ty>, TypeError> {
        let Some((vname, method)) = name.split_once("::") else {
            return Ok(None);
        };
        let Some((lanes, lane)) = simd_lane_ty(vname) else {
            return Ok(None);
        };
        if method.contains("::") {
            return Ok(None);
        }
        let vty = Ty::Named(vname.to_string(), vec![]);
        match method {
            "splat" => {
                if args.len() != 1 {
                    return self.err(format!(
                        "`{name}` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let at = self.infer(&args[0], Some(&lane))?;
                if !types_match(&at, &lane) {
                    return self.err(format!(
                        "`{name}` expects a `{lane}` lane value, found `{at}`"
                    ));
                }
                Ok(Some(vty))
            }
            "new" => {
                if args.len() != lanes {
                    return self.err(format!(
                        "`{name}` takes {lanes} lane arguments, got {}",
                        args.len()
                    ));
                }
                for a in args {
                    let at = self.infer(a, Some(&lane))?;
                    if !types_match(&at, &lane) {
                        return self.err(format!(
                            "`{name}` expects `{lane}` lane values, found `{at}`"
                        ));
                    }
                }
                Ok(Some(vty))
            }
            "load" => {
                if args.len() != 2 {
                    return self.err(format!(
                        "`{name}` takes 2 arguments (data, offset), got {}",
                        args.len()
                    ));
                }
                self.check_simd_data_arg(&args[0], &lane, false, name)?;
                let ot = self.infer(&args[1], Some(&Ty::Int(IntTy::I32)))?;
                if !is_int(&ot) {
                    return self.err(format!(
                        "`{name}` expects an integer element offset, found `{ot}`"
                    ));
                }
                Ok(Some(vty))
            }
            _ => self.err(format!(
                "type `{vname}` has no associated function `{method}`; SIMD vectors provide `splat`, `new` and `load`"
            )),
        }
    }

    /// v4.8: vector methods (V4.8.md §3/§4/§5). Called only when
    /// the receiver type is a SIMD vector; returns `Ok(None)` for
    /// a method name that is not a vector method (the caller then
    /// reports the usual no-method error).
    fn infer_simd_method(
        &mut self,
        vty: &Ty,
        name: &str,
        args: &[Expr],
    ) -> Result<Option<Ty>, TypeError> {
        let Some((vname, _lanes, lane)) = simd_of_ty(vty) else {
            return Ok(None);
        };
        let vname = vname.to_string();
        match name {
            "extract" => {
                if args.len() != 1 {
                    return self.err(format!(
                        "`extract` takes 1 argument (lane index), got {}",
                        args.len()
                    ));
                }
                let it = self.infer(&args[0], Some(&Ty::Int(IntTy::I32)))?;
                if !is_int(&it) {
                    return self.err(format!(
                        "`extract` expects an integer lane index, found `{it}`"
                    ));
                }
                Ok(Some(lane))
            }
            "insert" => {
                if args.len() != 2 {
                    return self.err(format!(
                        "`insert` takes 2 arguments (lane index, value), got {}",
                        args.len()
                    ));
                }
                let it = self.infer(&args[0], Some(&Ty::Int(IntTy::I32)))?;
                if !is_int(&it) {
                    return self.err(format!(
                        "`insert` expects an integer lane index, found `{it}`"
                    ));
                }
                let at = self.infer(&args[1], Some(&lane))?;
                if !types_match(&at, &lane) {
                    return self.err(format!(
                        "`insert` on `{vname}` expects a `{lane}` lane value, found `{at}`"
                    ));
                }
                Ok(Some(vty.clone()))
            }
            "reduce_add" => {
                if !args.is_empty() {
                    return self.err(format!(
                        "`reduce_add` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                Ok(Some(lane))
            }
            "any" | "all" => {
                if !args.is_empty() {
                    return self.err(format!(
                        "`{name}` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                Ok(Some(Ty::Bool))
            }
            "cmp_eq" | "cmp_ne" | "cmp_lt" | "cmp_le" | "cmp_gt" | "cmp_ge" => {
                if args.len() != 1 {
                    return self.err(format!(
                        "`{name}` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let at = self.infer(&args[0], Some(vty))?;
                if !types_match(&at, vty) {
                    return self.err(format!(
                        "`{name}` on `{vname}` expects a `{vname}` argument, found `{at}`"
                    ));
                }
                Ok(Some(vty.clone()))
            }
            "select" => {
                if args.len() != 2 {
                    return self.err(format!(
                        "`select` takes 2 arguments (then, else), got {}",
                        args.len()
                    ));
                }
                for a in args {
                    let at = self.infer(a, Some(vty))?;
                    if !types_match(&at, vty) {
                        return self.err(format!(
                            "`select` on `{vname}` expects `{vname}` arguments, found `{at}`"
                        ));
                    }
                }
                Ok(Some(vty.clone()))
            }
            "store" => {
                if args.len() != 2 {
                    return self.err(format!(
                        "`store` takes 2 arguments (data, offset), got {}",
                        args.len()
                    ));
                }
                self.check_simd_data_arg(&args[0], &lane, true, "store")?;
                let ot = self.infer(&args[1], Some(&Ty::Int(IntTy::I32)))?;
                if !is_int(&ot) {
                    return self.err(format!(
                        "`store` expects an integer element offset, found `{ot}`"
                    ));
                }
                Ok(Some(Ty::Unit))
            }
            _ => Ok(None),
        }
    }

    // ---------- v4.11: closures ----------

    /// Infer a closure literal (docs/design/V4.11.md §2):
    /// parameter types from annotations or the expected
    /// signature, captures by value from the enclosing locals,
    /// body checked as its own function-like unit. Records the
    /// resolved `ClosureInfo` for the borrow checker and IR.
    /// `expected_params`/`expected_ret` come from the use site
    /// (a `fn` type, or the adapter element context where the
    /// return type may still be unknown, e.g. `map`).
    fn infer_closure(
        &mut self,
        id: usize,
        params: &[ClosureParam],
        ret_ann: Option<&Type>,
        body: &Expr,
        expected_params: Option<&[Ty]>,
        expected_ret: Option<&Ty>,
        line: usize,
    ) -> Result<Ty, TypeError> {
        if id == 0 {
            return self.err_at(
                "internal error: closure literal reached the type checker without an expansion id"
                    .to_string(),
                line,
            );
        }
        if let Some(ep) = expected_params {
            if ep.len() != params.len() {
                return self.err_at(
                    format!(
                        "closure takes {} parameter(s) but the expected function type takes {}",
                        params.len(),
                        ep.len()
                    ),
                    line,
                );
            }
        }
        let mut seen_params: HashSet<&str> = HashSet::new();
        for p in params {
            if p.name != "_" && !seen_params.insert(p.name.as_str()) {
                return self.err_at(
                    format!("duplicate closure parameter `{}`", p.name),
                    line,
                );
            }
        }
        let mut param_tys: Vec<Ty> = Vec::with_capacity(params.len());
        for (i, p) in params.iter().enumerate() {
            let ann = match &p.ty {
                Some(t) => Some(self.resolve_type(t)?),
                None => None,
            };
            let exp = expected_params.and_then(|ep| ep.get(i));
            let ty = match (ann, exp) {
                (Some(a), Some(e)) => {
                    if !types_match(&a, e) {
                        return self.err_at(
                            format!(
                                "closure parameter `{}` is annotated `{a}` but the expected function type takes `{e}`",
                                p.name
                            ),
                            line,
                        );
                    }
                    a
                }
                (Some(a), None) => a,
                (None, Some(e)) => e.clone(),
                (None, None) => {
                    return self.err_at(
                        format!(
                            "cannot infer the type of closure parameter `{}`; annotate it, e.g. `|{}: i64| ...`, or give the closure a `fn` type",
                            p.name, p.name
                        ),
                        line,
                    );
                }
            };
            self.check_closure_slot_ty(&ty, "parameter", line)?;
            param_tys.push(ty);
        }
        let ret_ann_ty = match ret_ann {
            Some(t) => Some(self.resolve_type(t)?),
            None => None,
        };
        if let (Some(a), Some(e)) = (&ret_ann_ty, expected_ret) {
            if !types_match(a, e) {
                return self.err_at(
                    format!(
                        "closure return type is annotated `{a}` but the expected function type returns `{e}`"
                    ),
                    line,
                );
            }
        }
        let known_ret: Option<Ty> = ret_ann_ty.clone().or_else(|| expected_ret.cloned());
        if let Some(r) = &known_ret {
            self.check_closure_slot_ty(r, "return", line)?;
        }
        // Captures: free variables of the body that resolve to
        // enclosing locals (params shadow). A free name that is
        // not a local is a function/const/variant reference, not
        // a capture.
        let mut bound: Vec<HashSet<String>> = vec![params
            .iter()
            .map(|p| p.name.clone())
            .collect()];
        let mut free: Vec<String> = Vec::new();
        free_vars_expr(body, &mut bound, &mut free);
        let mut captures: Vec<(String, Ty)> = Vec::new();
        for name in &free {
            let Some(v) = self.lookup_var(name).cloned() else {
                continue;
            };
            if matches!(v.ty, Ty::Ref { .. } | Ty::Slice(_) | Ty::RawPtr { .. }) {
                return self.err_at(
                    format!(
                        "cannot capture borrowed variable `{name}` of type `{}`: closures capture by value; capture the owned value instead",
                        v.ty
                    ),
                    line,
                );
            }
            if v.capture && !is_copy(&v.ty) {
                return self.err_at(
                    format!(
                        "cannot capture `{name}` by value in a nested closure: it is already a capture of the enclosing closure; clone it into a local first (`let {name}2 = {name}.clone();`)"
                    ),
                    line,
                );
            }
            self.check_closure_slot_ty(&v.ty, "capture", line)
                .map_err(|mut e| {
                    e.message = format!(
                        "cannot capture `{name}` of type `{}`: {}",
                        v.ty, e.message
                    );
                    e
                })?;
            captures.push((name.clone(), v.ty.clone()));
        }
        if known_ret.is_none() {
            if let Expr::Block(stmts) = body {
                if block_has_return_value(stmts) {
                    return self.err_at(
                        "cannot infer the closure return type from `return` statements; annotate it, e.g. `|x| -> i64 { ... }`, or give the closure a `fn` type"
                            .to_string(),
                        line,
                    );
                }
            }
        }
        // Check the body as its own unit: only params + captures
        // are in scope, `return`/`break`/`?` belong to the
        // closure, and no enclosing unsafe/async context leaks in.
        let saved_scopes = std::mem::replace(&mut self.scopes, vec![HashMap::new()]);
        let saved_ret = std::mem::replace(
            &mut self.cur_ret,
            known_ret.clone().unwrap_or(Ty::Unit),
        );
        let saved_loop = std::mem::replace(&mut self.loop_depth, 0);
        let closure_fn_name = format!("{}#closure{id}", self.cur_fn);
        let saved_fn = std::mem::replace(&mut self.cur_fn, closure_fn_name);
        let saved_async = std::mem::replace(&mut self.cur_fn_is_async, false);
        let saved_unsafe = std::mem::replace(&mut self.unsafe_depth, 0);
        let saved_impl = std::mem::replace(&mut self.impl_concrete_cur, None);
        let saved_volatile = std::mem::take(&mut self.volatile_names);
        let saved_nonvolatile = std::mem::take(&mut self.nonvolatile_names);
        for (p, ty) in params.iter().zip(param_tys.iter()) {
            self.declare_var(p.name.clone(), ty.clone(), p.mutable, true);
        }
        for (name, ty) in &captures {
            self.declare_var(name.clone(), ty.clone(), false, false);
            if let Some(scope) = self.scopes.last_mut() {
                if let Some(v) = scope.get_mut(name) {
                    v.capture = true;
                }
            }
        }
        let body_result = match body {
            Expr::Block(stmts) => self.check_block(stmts, known_ret.as_ref()),
            expr => self.infer(expr, known_ret.as_ref()),
        };
        self.scopes = saved_scopes;
        self.cur_ret = saved_ret;
        self.loop_depth = saved_loop;
        self.cur_fn = saved_fn;
        self.cur_fn_is_async = saved_async;
        self.unsafe_depth = saved_unsafe;
        self.impl_concrete_cur = saved_impl;
        self.volatile_names = saved_volatile;
        self.nonvolatile_names = saved_nonvolatile;
        let body_ty = body_result?;
        let ret_ty = match &known_ret {
            Some(r) => {
                if !self.types_match_c(&body_ty, r)
                    && body_ty != Ty::Never
                    && body_ty != Ty::Error
                {
                    // A block body that always returns through
                    // `return` statements has type Never (handled
                    // above); anything else must match.
                    let always = match body {
                        Expr::Block(stmts) => block_always_returns(stmts),
                        _ => false,
                    };
                    if !always {
                        return self.err_at(
                            format!(
                                "closure body has type `{body_ty}` but the closure must return `{r}`"
                            ),
                            line,
                        );
                    }
                }
                r.clone()
            }
            None => body_ty,
        };
        self.check_closure_slot_ty(&ret_ty, "return", line)?;
        // Record for borrowck/IR (dedup by id: an expression may
        // be inferred twice on some paths).
        let mut ast_params: Vec<(String, Type, bool)> = Vec::new();
        for (p, ty) in params.iter().zip(param_tys.iter()) {
            let Some(at) = ty_to_ast_full(ty) else {
                return self.err_at(
                    format!("internal error: closure parameter type `{ty}` has no AST form"),
                    line,
                );
            };
            ast_params.push((p.name.clone(), at, p.mutable));
        }
        let Some(ast_ret) = ty_to_ast_full(&ret_ty) else {
            return self.err_at(
                format!("internal error: closure return type `{ret_ty}` has no AST form"),
                line,
            );
        };
        let mut ast_captures: Vec<(String, Type)> = Vec::new();
        for (name, ty) in &captures {
            let Some(at) = ty_to_ast_full(ty) else {
                return self.err_at(
                    format!("internal error: capture type `{ty}` has no AST form"),
                    line,
                );
            };
            ast_captures.push((name.clone(), at));
        }
        let info = ClosureInfo {
            id,
            params: ast_params,
            ret: ast_ret,
            captures: ast_captures,
            body: body.clone(),
            line,
        };
        if let Some(existing) = self.closures.iter_mut().find(|c| c.id == id) {
            *existing = info;
        } else {
            self.closures.push(info);
        }
        Ok(Ty::Fn(param_tys, Box::new(ret_ty)))
    }

    /// v4.11: a closure parameter/return/capture type must be
    /// single-slot and must not mention an enclosing type
    /// parameter (docs/design/V4.11.md §2.3/§4).
    fn check_closure_slot_ty(
        &self,
        ty: &Ty,
        what: &str,
        line: usize,
    ) -> Result<(), TypeError> {
        if ty_mentions_names(ty, &self.type_params) {
            return self.err_at(
                format!(
                    "closure {what} type `{ty}` mentions a type parameter: closures inside generic functions must have concrete parameter, return and capture types in v4.11"
                ),
                line,
            );
        }
        if !ty_is_single_slot(ty) {
            return self.err_at(
                format!(
                    "closure {what} type `{ty}` is not supported: closure parameters, returns and captures must be single-slot types (integers, floats, bool, char, String, Vec, Box, &str, dyn, fn, Option/Result); box the value or capture a field"
                ),
                line,
            );
        }
        Ok(())
    }

    /// v4.11: resolve an adapter/`sort_by` callable argument —
    /// a bare fn name, a closure literal, or a `fn`-typed value —
    /// to its (parameter types, return type). `expected_params`
    /// / `expected_ret` are the context signature (return may be
    /// unknown for `map`). Bare fn names keep their v4.7/v4.10
    /// diagnostics via the caller's validation of the returned
    /// signature; `bare` in the result carries the name for
    /// those messages.
    fn infer_callable(
        &mut self,
        arg: &Expr,
        expected_params: &[Ty],
        expected_ret: Option<&Ty>,
        ctx: &str,
    ) -> Result<(Vec<Ty>, Ty, Option<String>), TypeError> {
        if let Expr::Ident(name) = arg {
            if self.lookup_var(name).is_none() {
                if let Some(sig) = self.fns.get(name).cloned() {
                    if !sig.type_params.is_empty() {
                        return self.err(format!(
                            "`{ctx}()` function `{name}` is generic; generic adapter functions are not supported"
                        ));
                    }
                    if self.async_fns.contains_key(name) {
                        return self.err(format!(
                            "`{ctx}()` function `{name}` is async; pass a plain function or a closure"
                        ));
                    }
                    let params: Vec<Ty> =
                        sig.params.iter().map(|(_, t)| t.clone()).collect();
                    return Ok((params, sig.ret.clone(), Some(name.clone())));
                }
                return self.err(format!("`{ctx}()` function `{name}` not found"));
            }
        }
        let expected_fn = Ty::Fn(
            expected_params.to_vec(),
            Box::new(expected_ret.cloned().unwrap_or(Ty::Unit)),
        );
        let at = match arg {
            Expr::Closure {
                id,
                params,
                ret,
                body,
                line,
            } => self.infer_closure(
                *id,
                params,
                ret.as_ref(),
                body,
                Some(expected_params),
                expected_ret,
                *line,
            )?,
            _ => self.infer(arg, Some(&expected_fn))?,
        };
        match at {
            Ty::Fn(params, ret) => Ok((params, *ret, None)),
            Ty::Error => Ok((expected_params.to_vec(), Ty::Error, None)),
            other => self.err(format!(
                "`{ctx}()` expects a function name, a closure, or a `fn` value, found `{other}`"
            )),
        }
    }

    /// v4.11: check a call through a `fn`-typed value.
    fn check_fn_value_call(
        &mut self,
        params: &[Ty],
        ret: &Ty,
        args: &[Expr],
    ) -> Result<Ty, TypeError> {
        if args.len() != params.len() {
            return self.err(format!(
                "closure takes {} argument(s), got {} (expected type `{}`)",
                params.len(),
                args.len(),
                Ty::Fn(params.to_vec(), Box::new(ret.clone()))
            ));
        }
        for (i, (a, p)) in args.iter().zip(params.iter()).enumerate() {
            let at = self.infer(a, Some(p))?;
            if !self.types_match_c(&at, p) {
                if let Some(m) = self.dyn_coercion_error(&at, p) {
                    return self.err(m);
                }
                return self.err(format!(
                    "argument {} to closure has wrong type: expected `{p}`, found `{at}`",
                    i + 1
                ));
            }
        }
        Ok(ret.clone())
    }

    fn infer_call(
        &mut self,
        callee: &Expr,
        args: &[Expr],
        expected: Option<&Ty>,
    ) -> Result<Ty, TypeError> {
        // LSP (§6.4): record the receiver type of a method call,
        // so completion after `.` can offer that type's methods.
        // The receiver is inferred once here; the arms below
        // infer it again for their own checks. When the receiver
        // type is unknown (error path), nothing is recorded and
        // completion offers no methods there.
        if let Expr::Field { base, name } = callee {
            if let Ok(bt) = self.infer(base, None) {
                self.check_info.method_calls.push(MethodCallInfo {
                    fn_name: self.cur_fn.clone(),
                    method: name.clone(),
                    receiver_ty: bt.to_string(),
                    line: self.cur_line,
                    file: self.cur_file.clone(),
                });
            }
        }
        // v4.11: a call through a `fn`-typed value — a closure
        // variable/parameter, a struct field holding a closure,
        // an indexed closure, or an immediately-called closure
        // literal (docs/design/V4.11.md §2.2).
        match callee {
            Expr::Ident(name) => {
                if let Some(v) = self.lookup_var(name).cloned() {
                    if let Ty::Fn(params, ret) = v.ty {
                        return self.check_fn_value_call(&params, &ret, args);
                    }
                }
            }
            Expr::Closure {
                id,
                params,
                ret,
                body,
                line,
            } => {
                // Infer parameter types from the arguments when
                // they are not annotated: infer each argument
                // against its annotation (if any) first.
                let mut arg_tys: Vec<Ty> = Vec::with_capacity(args.len());
                for (i, a) in args.iter().enumerate() {
                    let ann = match params.get(i).and_then(|p| p.ty.as_ref()) {
                        Some(t) => Some(self.resolve_type(t)?),
                        None => None,
                    };
                    arg_tys.push(self.infer(a, ann.as_ref())?);
                }
                let ct = self.infer_closure(
                    *id,
                    params,
                    ret.as_ref(),
                    body,
                    Some(&arg_tys),
                    expected,
                    *line,
                )?;
                if let Ty::Fn(cparams, cret) = ct {
                    if args.len() != cparams.len() {
                        return self.err(format!(
                            "closure takes {} argument(s), got {}",
                            cparams.len(),
                            args.len()
                        ));
                    }
                    for (i, (at, pt)) in
                        arg_tys.iter().zip(cparams.iter()).enumerate()
                    {
                        if !self.types_match_c(at, pt) {
                            return self.err(format!(
                                "argument {} to closure has wrong type: expected `{pt}`, found `{at}`",
                                i + 1
                            ));
                        }
                    }
                    return Ok(*cret);
                }
                return Ok(Ty::Error);
            }
            Expr::Field { base, name } => {
                // A struct field holding a closure: `s.f(args)`.
                // (Inherent methods were rewritten by expand;
                // builtin/trait methods fall through below.)
                if let Ok(bt) = self.infer(base, None) {
                    let stripped = strip_refs(bt);
                    if let Ty::Named(sname, sargs) = &stripped {
                        if let Some(fields) = self.structs.get(sname).cloned() {
                            if let Some((_, fty)) =
                                fields.iter().find(|(n, _)| n == name)
                            {
                                let fty = if sargs.is_empty() {
                                    fty.clone()
                                } else if let Some(gparams) =
                                    self.generic_structs.get(sname)
                                {
                                    let bindings: HashMap<String, Ty> =
                                        gparams
                                            .iter()
                                            .cloned()
                                            .zip(sargs.iter().cloned())
                                            .collect();
                                    subst_ty(fty, &bindings)
                                } else {
                                    fty.clone()
                                };
                                if let Ty::Fn(params, ret) = fty {
                                    return self.check_fn_value_call(
                                        &params, &ret, args,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            Expr::Index { .. }
            | Expr::Call { .. }
            | Expr::Block(_)
            // v4.11: `(*b)(args)` — a boxed closure.
            | Expr::Unary {
                op: UnOp::Deref,
                ..
            } => {
                if let Ok(ct) = self.infer(callee, None) {
                    if let Ty::Fn(params, ret) = ct {
                        return self.check_fn_value_call(&params, &ret, args);
                    }
                }
            }
            _ => {}
        }
        // v3.1.0 (§1.4): hosted-only items are compile errors in
        // freestanding mode.
        if self.freestanding {
            if let Expr::Ident(name) = callee {
                let fs_err: Option<String> = match name.as_str() {
                    "std::env::args" => Some(
                        "std::env::args is not available in freestanding mode: no argv exists; use ferra_boot_info() for the Multiboot2 info pointer (docs/design/V3.1.md §6.2)"
                            .to_string(),
                    ),
                    // v4.2: `std::time::unix_now` needs the hosted
                    // clock (`clock_gettime`); no clock exists yet
                    // in freestanding mode.
                    n if n.starts_with("std::time::") => Some(
                        "std::time is not available in freestanding mode: no clock exists yet"
                            .to_string(),
                    ),
                    "std::thread::spawn" => Some(
                        "std::thread / Mutex is not available in freestanding mode: no scheduler exists yet (FerOS F2)"
                            .to_string(),
                    ),
                    "std::thread::sleep" | "std::thread::yield_now"
                    | "std::thread::scope" => Some(
                        "std::thread is not available in freestanding mode: no scheduler exists yet (FerOS F2)"
                            .to_string(),
                    ),
                    // v4.0: `std::future` needs the hosted runtime
                    // (threads + the allocator, §1.2).
                    "std::future::block_on" | "std::future::sleep" => Some(
                        "async functions are not available in freestanding mode: the executor needs the hosted runtime"
                            .to_string(),
                    ),
                    // v4.0: `Condvar` needs the hosted runtime (§6.4).
                    n if n.starts_with("std::sync::Condvar") || n.starts_with("Condvar::") => Some(
                        "`std::sync::Condvar` is not available in freestanding mode: condition variables need the hosted runtime"
                            .to_string(),
                    ),
                    "std::sync::mpsc::channel"
                    | "std::sync::mpsc::unbounded_channel"
                    | "std::sync::mpsc::select" => Some(
                        "std::sync::mpsc is not available in freestanding mode: channels need threads (FerOS F2)"
                            .to_string(),
                    ),
                    n if n.starts_with("std::sync::atomic::") => Some(
                        "std::sync::atomic is not available in freestanding mode: no scheduler exists yet (FerOS F2)"
                            .to_string(),
                    ),
                    n if n.starts_with("std::fs::") => Some(
                        "std::fs is not available in freestanding mode: no filesystem exists yet (FerOS F4)"
                            .to_string(),
                    ),
                    n if n.starts_with("std::net::") => Some(
                        "std::net is not available in freestanding mode: no network stack exists yet (FerOS F6)"
                            .to_string(),
                    ),
                    n if n.starts_with("std::process::") => Some(
                        "std::process is not available in freestanding mode: no processes exist yet (FerOS user processes)"
                            .to_string(),
                    ),
                    n if n.starts_with("std::io::")
                        || n.starts_with("__ferra_buf_")
                        || n == "__ferra_io_read_all"
                        || n == "__ferra_io_open" =>
                    {
                        Some(
                            "std::io fd APIs are not available in freestanding mode: no file descriptors exist yet"
                                .to_string(),
                        )
                    }
                    n if n.starts_with("Mutex::") => Some(
                        "std::thread / Mutex is not available in freestanding mode: no scheduler exists yet (FerOS F2)"
                            .to_string(),
                    ),
                    _ => None,
                };
                if let Some(msg) = fs_err {
                    return self.err(msg);
                }
            }
        }
        if let Expr::Ident(name) = callee {
            // v4.8: SIMD associated functions `f32x4::splat` etc.
            if let Some(ty) = self.infer_simd_assoc(name, args)? {
                return Ok(ty);
            }
            match name.as_str() {
                // v1.1 (DOGFOOD item 5): `eprintln!` / `eprint!`
                // print to stderr, like `println!` / `print!` do to
                // stdout — error paths in CLI tools.
                "println!" | "print!" | "eprintln!" | "eprint!" => {
                    if self.freestanding {
                        return self.err(format!(
                            "{name} is not available in freestanding mode: no stdout exists; write to the serial port or VGA buffer with volatile raw pointers (docs/design/V3.1.md §1.7)"
                        ));
                    }
                    if let Some(first) = args.first() {
                        if !matches!(first, Expr::Str(_)) {
                            return self.err(format!(
                                "first argument to `{name}` must be a string literal"
                            ));
                        }
                    }
                    for a in args {
                        self.infer(a, None)?;
                    }
                    return Ok(Ty::Unit);
                }
                "panic!" => {
                    for a in args {
                        self.infer(a, None)?;
                    }
                    return Ok(Ty::Never);
                }
                // v4.5 (docs/design/V4.5.md §5): `assert!(cond)`
                // / `assert!(cond, "fmt", args...)`.
                "assert!" => {
                    if args.is_empty() {
                        return self.err(
                            "`assert!` takes at least 1 argument, got 0".to_string(),
                        );
                    }
                    let ct = self.infer(&args[0], Some(&Ty::Bool))?;
                    if ct != Ty::Bool && ct != Ty::Error && ct != Ty::Never {
                        return self.err(format!(
                            "`assert!` condition must be `bool`, found `{ct}`"
                        ));
                    }
                    if args.len() >= 2 {
                        if !matches!(args[1], Expr::Str(_)) {
                            return self.err(
                                "second argument to `assert!` must be a string literal message"
                                    .to_string(),
                            );
                        }
                        for a in &args[1..] {
                            self.infer(a, None)?;
                        }
                    }
                    return Ok(Ty::Unit);
                }
                // v4.5 (§5.2): `assert_eq!(left, right)` /
                // `assert_eq!(left, right, "fmt", args...)`.
                // Comparability is exactly the `==` rule.
                "assert_eq!" => {
                    if args.len() < 2 {
                        return self.err(format!(
                            "`assert_eq!` takes at least 2 arguments, got {}",
                            args.len()
                        ));
                    }
                    self.infer_binary(BinOp::Eq, &args[0], &args[1])?;
                    if args.len() >= 3 {
                        if !matches!(args[2], Expr::Str(_)) {
                            return self.err(
                                "third argument to `assert_eq!` must be a string literal message"
                                    .to_string(),
                            );
                        }
                        for a in &args[2..] {
                            self.infer(a, None)?;
                        }
                    }
                    return Ok(Ty::Unit);
                }
                // v4.5 (§7): `std::process::run_capture(path,
                // arg, capture) -> i32`, Linux x86-64 only
                // (other targets rejected at build time).
                "std::process::run_capture" => {
                    if args.len() != 3 {
                        return self.err(format!(
                            "`std::process::run_capture` takes 3 arguments, got {}",
                            args.len()
                        ));
                    }
                    let str_ref = Ty::Ref {
                        mutable: false,
                        inner: Box::new(Ty::Str),
                    };
                    for a in args {
                        let at = self.infer(a, Some(&str_ref))?;
                        if !types_match(&at, &str_ref) && at != Ty::String {
                            return self.err(format!(
                                "`std::process::run_capture` expects `&str` arguments, found `{at}`"
                            ));
                        }
                    }
                    return Ok(Ty::Int(IntTy::I32));
                }
                // v4.7: std::process spawn/wait/spawn_pipe/id/exit
                // (Linux x86-64 only; gated at build time).
                "std::process::spawn" | "std::process::spawn_pipe" => {
                    if args.len() != 2 {
                        return self.err(format!(
                            "`{name}` takes 2 arguments, got {}",
                            args.len()
                        ));
                    }
                    let str_ref = Ty::Ref {
                        mutable: false,
                        inner: Box::new(Ty::Str),
                    };
                    for a in args {
                        let at = self.infer(a, Some(&str_ref))?;
                        if !types_match(&at, &str_ref) && at != Ty::String {
                            return self.err(format!(
                                "`{name}` expects `&str` arguments, found `{at}`"
                            ));
                        }
                    }
                    if name == "std::process::spawn" {
                        return Ok(Ty::Named(
                            "Result".to_string(),
                            vec![Ty::Int(IntTy::I64), Ty::String],
                        ));
                    }
                    return Ok(Ty::Named(
                        "Result".to_string(),
                        vec![
                            Ty::Tuple(vec![
                                Ty::Int(IntTy::I64),
                                Ty::Int(IntTy::I32),
                            ]),
                            Ty::String,
                        ],
                    ));
                }
                "std::process::wait" => {
                    if args.len() != 1 {
                        return self.err(format!(
                            "`std::process::wait` takes 1 argument, got {}",
                            args.len()
                        ));
                    }
                    let at = self.infer(&args[0], Some(&Ty::Int(IntTy::I64)))?;
                    if at != Ty::Int(IntTy::I64) {
                        return self.err(format!(
                            "`std::process::wait` expects `i64`, found `{at}`"
                        ));
                    }
                    return Ok(Ty::Named(
                        "Result".to_string(),
                        vec![Ty::Int(IntTy::I32), Ty::String],
                    ));
                }
                "std::process::id" => {
                    if !args.is_empty() {
                        return self.err(format!(
                            "`std::process::id` takes 0 arguments, got {}",
                            args.len()
                        ));
                    }
                    return Ok(Ty::Int(IntTy::I64));
                }
                "std::process::exit" => {
                    if args.len() != 1 {
                        return self.err(format!(
                            "`std::process::exit` takes 1 argument, got {}",
                            args.len()
                        ));
                    }
                    let at = self.infer(&args[0], Some(&Ty::Int(IntTy::I32)))?;
                    if at != Ty::Int(IntTy::I32) {
                        return self.err(format!(
                            "`std::process::exit` expects `i32`, found `{at}`"
                        ));
                    }
                    return Ok(Ty::Int(IntTy::I32));
                }
                // B0b: `format!("...", args)` builds a `String`
                // from a format string plus `{}` arguments
                // (integers, `bool`, `String`/`&str`, and `char`
                // literals — see SPEC §8 and `ir::lower_format`).
                // The placeholder count is checked in codegen, like
                // `println!`.
                "format!" => {
                    if let Some(first) = args.first() {
                        if !matches!(first, Expr::Str(_)) {
                            return self.err(format!(
                                "first argument to `{name}` must be a string literal"
                            ));
                        }
                    }
                    for a in args {
                        self.infer(a, None)?;
                    }
                    return Ok(Ty::String);
                }
                "vec!" => return self.infer_vec_macro(args, expected),
                "String::from" => {
                    if args.len() != 1 {
                        return self.err(format!(
                            "`String::from` takes 1 argument, got {}",
                            args.len()
                        ));
                    }
                    let str_ref = Ty::Ref {
                        mutable: false,
                        inner: Box::new(Ty::Str),
                    };
                    let at = self.infer(&args[0], Some(&str_ref))?;
                    if !types_match(&at, &str_ref) {
                        return self.err(format!(
                            "`String::from` expects `&str`, found `{at}`"
                        ));
                    }
                    return Ok(Ty::String);
                }
                // v4.10: `String::new()` / `String::with_capacity(n)`.
                "String::new" => {
                    if !args.is_empty() {
                        return self.err(format!(
                            "`String::new` takes 0 arguments, got {}",
                            args.len()
                        ));
                    }
                    return Ok(Ty::String);
                }
                "String::with_capacity" => {
                    if args.len() != 1 {
                        return self.err(format!(
                            "`String::with_capacity` takes 1 argument, got {}",
                            args.len()
                        ));
                    }
                    let at = self.infer(&args[0], Some(&Ty::Int(IntTy::I32)))?;
                    if !is_int(&at) {
                        return self.err(format!(
                            "`String::with_capacity` expects `i32`, found `{at}`"
                        ));
                    }
                    return Ok(Ty::String);
                }
                // `std::net` (docs/design/NET.md §1.7): `String::from_utf8`
                // moves a `Vec<u8>` in (any `Vec` of integers, like
                // `std::fs::write_bytes` — each element's low byte
                // is the UTF-8 byte) and returns the `String`
                // reusing the validated bytes, or
                // `Err("invalid utf-8")`.
                "String::from_utf8" => {
                    if args.len() != 1 {
                        return self.err(format!(
                            "`String::from_utf8` takes 1 argument, got {}",
                            args.len()
                        ));
                    }
                    let at = self.infer(&args[0], None)?;
                    let is_bytes = match &at {
                        Ty::Vec(t) => is_int(t),
                        _ => false,
                    };
                    if !is_bytes {
                        return self.err(format!(
                            "`String::from_utf8` expects `Vec<u8>`, found `{at}`"
                        ));
                    }
                    return Ok(Ty::Named(
                        "Result".to_string(),
                        vec![Ty::String, Ty::String],
                    ));
                }
                // `std::net` (docs/design/NET.md §1.1): the socket associated
                // functions. Each takes one `&str` address
                // (`"a.b.c.d:port"`, or `"localhost:port"`) and
                // returns a `Result` with the fixed §1.4 messages.
                "std::net::TcpListener::bind" => {
                    return self.infer_net_bind(args, "TcpListener");
                }
                "std::net::TcpStream::connect" => {
                    return self.infer_net_bind(args, "TcpStream");
                }
                "std::net::UdpSocket::bind" => {
                    return self.infer_net_bind(args, "UdpSocket");
                }
                // Phase 5a: `Box::new(v)` moves `v` into a heap box.
                // Only `Box<i32>`/`Box<bool>` (and the other plain
                // integers) lower to codegen so far; anything else is
                // rejected there with a clear error.
                // v3.1.0 (§6.2): `ferra_boot_info() -> usize` —
                // freestanding only.
                "ferra_boot_info" => {
                    if !self.freestanding {
                        return self.err(
                            "ferra_boot_info is only available in freestanding mode"
                                .to_string(),
                        );
                    }
                    if !args.is_empty() {
                        return self.err(format!(
                            "`ferra_boot_info` takes 0 arguments, got {}",
                            args.len()
                        ));
                    }
                    return Ok(Ty::Int(IntTy::Usize));
                }
                // v3.1.0 (§2.5): `Box::from_raw(p: *mut T) -> Box<T>`,
                // unsafe only.
                "Box::from_raw" => {
                    self.require_unsafe("Box::from_raw")?;
                    if args.len() != 1 {
                        return self.err(format!(
                            "`Box::from_raw` takes 1 argument, got {}",
                            args.len()
                        ));
                    }
                    let at = self.infer(&args[0], None)?;
                    return match at {
                        Ty::RawPtr {
                            mutable: true,
                            inner,
                        } => Ok(Ty::Box(inner)),
                        Ty::RawPtr { .. } => self.err(
                            "`Box::from_raw` expects a `*mut T`, not a `*const T`"
                                .to_string(),
                        ),
                        Ty::Error => Ok(Ty::Error),
                        _ => self.err(format!(
                            "`Box::from_raw` expects a `*mut T`, found `{at}`"
                        )),
                    };
                }
                "Box::new" => {
                    if args.len() != 1 {
                        return self.err(format!(
                            "`Box::new` takes 1 argument, got {}",
                            args.len()
                        ));
                    }
                    let inner_expected = match expected {
                        Some(Ty::Box(t)) => Some((**t).clone()),
                        _ => None,
                    };
                    let at = self.infer(&args[0], inner_expected.as_ref())?;
                    return Ok(Ty::Box(Box::new(at)));
                }
                // v1.2: `Mutex::new(v)` moves `v` into a mutex
                // box. The protected type comes from the expected
                // type (a `let` annotation, a parameter or a return
                // type), like `Box::new`; with no annotation it is
                // inferred from `v`. Only integers, `bool`, `char`,
                // `f32`/`f64` and `String` can be protected.
                "Mutex::new" => {
                    if args.len() != 1 {
                        return self.err(format!(
                            "`Mutex::new` takes 1 argument, got {}",
                            args.len()
                        ));
                    }
                    let inner_expected = match expected {
                        Some(Ty::Named(n, a))
                            if n == "Mutex" && a.len() == 1 =>
                        {
                            Some(a[0].clone())
                        }
                        _ => None,
                    };
                    let at = self.infer(&args[0], inner_expected.as_ref())?;
                    if !ty_mutex_inner_ok(&at) {
                        return self.err(format!(
                            "type `Mutex<{at}>` is not supported in v1.2: a mutex can only protect an integer, `bool`, `char`, `f32`/`f64` or `String` value"
                        ));
                    }
                    return Ok(Ty::Named("Mutex".to_string(), vec![at]));
                }
                // v4.0: `std::sync::Condvar::new()` / `Condvar::new()`
                // allocates a condition-variable box (§6.1). A
                // `Condvar` is a `Copy` handle like `Mutex`.
                "std::sync::Condvar::new" | "Condvar::new" => {
                    if !args.is_empty() {
                        return self.err(format!(
                            "`std::sync::Condvar::new` takes 0 arguments, got {}",
                            args.len()
                        ));
                    }
                    return Ok(Ty::Named("Condvar".to_string(), vec![]));
                }
                // v4.0: `std::future::block_on(fut: Future<T>) -> T`
                // — the sync entry point (§1.1). It consumes the
                // future, like `.await`.
                "std::future::block_on" => {
                    if args.len() != 1 {
                        return self.err(format!(
                            "`std::future::block_on` takes 1 argument, got {}",
                            args.len()
                        ));
                    }
                    let at = self.infer(&args[0], None)?;
                    return match at {
                        Ty::Named(n, a) if n == "Future" && a.len() == 1 => {
                            Ok(a[0].clone())
                        }
                        Ty::Error => Ok(Ty::Error),
                        _ => self.err(format!(
                            "`std::future::block_on` expects a `Future<T>`, found `{at}`"
                        )),
                    };
                }
                // v4.0: `std::future::sleep(ms: i32) -> Future<()>`
                // — a future that completes after at least `ms`
                // milliseconds (§1.1). IR lowers it as an async
                // call to a synthesized body that calls
                // `std::thread::sleep` (§8.1); it is NOT a Ferra
                // prelude function, so programs that never sleep
                // never carry a sleep call (the macOS ARM64
                // emitter rejects `sleep` outright).
                "std::future::sleep" => {
                    if args.len() != 1 {
                        return self.err(format!(
                            "`std::future::sleep` takes 1 argument, got {}",
                            args.len()
                        ));
                    }
                    let at = self.infer(&args[0], Some(&Ty::Int(IntTy::I32)))?;
                    if !matches!(at, Ty::Int(_)) {
                        return self.err(format!(
                            "argument to `std::future::sleep` has wrong type: expected `i32`, found `{at}`"
                        ));
                    }
                    return Ok(Ty::Named(
                        "Future".to_string(),
                        vec![Ty::Unit],
                    ));
                }
                // Phase 5b: `Vec::new()` allocates an empty Vec. The
                // element type comes from the expected type (a `let`
                // annotation, a parameter or a return type); with no
                // annotation it defaults to `i32`, like an integer
                // literal defaults to `i32` — so `let mut v =
                // Vec::new(); v.push(1);` just works, and `Vec<bool>`
                // needs an annotation.
                "Vec::new" => {
                    if !args.is_empty() {
                        return self.err(format!(
                            "`Vec::new` takes 0 arguments, got {}",
                            args.len()
                        ));
                    }
                    return Ok(match expected {
                        Some(t @ Ty::Vec(_)) => t.clone(),
                        _ => Ty::Vec(Box::new(Ty::Int(IntTy::I32))),
                    });
                }
                // B0c (G-10): `HashMap::new()` allocates an empty
                // map. The value type comes from the expected type
                // (a `let` annotation, a parameter or a return
                // type); with no annotation it defaults to
                // `HashMap<String, i32>`.
                "HashMap::new" => {
                    if !args.is_empty() {
                        return self.err(format!(
                            "`HashMap::new` takes 0 arguments, got {}",
                            args.len()
                        ));
                    }
                    return Ok(match expected {
                        Some(t @ Ty::Named(n, _)) if n == "HashMap" => t.clone(),
                        _ => Ty::Named(
                            "HashMap".to_string(),
                            vec![Ty::String, Ty::Int(IntTy::I32)],
                        ),
                    });
                }
                _ => {}
            }
            if name.ends_with('!') {
                return self.err(format!("unknown macro `{name}`"));
            }
            // Phase 7: minimal stdlib (SPEC §8), implemented as
            // compiler builtins, not Ferra source.
            // `std::env::args()` -> the OS command-line arguments
            // (program name first) as `Vec<String>`.
            if name == "std::env::args" {
                if !args.is_empty() {
                    return self.err(format!(
                        "`std::env::args` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                return Ok(Ty::Vec(Box::new(Ty::String)));
            }
            // `std::fs::read_to_string(path: &str)` -> the file's
            // contents as `String`, or `Err` with a message.
            if name == "std::fs::read_to_string" {
                if args.len() != 1 {
                    return self.err(format!(
                        "`std::fs::read_to_string` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let str_ref = Ty::Ref {
                    mutable: false,
                    inner: Box::new(Ty::Str),
                };
                let at = self.infer(&args[0], Some(&str_ref))?;
                if !types_match(&at, &str_ref) {
                    return self.err(format!(
                        "`std::fs::read_to_string` expects `&str`, found `{at}`"
                    ));
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::String, Ty::String],
                ));
            }
            // v4.2: `std::fs::read_bytes(path: &str)` -> the
            // file's contents as `Vec<u8>` (binary-safe), or
            // `Err` with a message (same errors as
            // `read_to_string`).
            if name == "std::fs::read_bytes" {
                if args.len() != 1 {
                    return self.err(format!(
                        "`std::fs::read_bytes` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let str_ref = Ty::Ref {
                    mutable: false,
                    inner: Box::new(Ty::Str),
                };
                let at = self.infer(&args[0], Some(&str_ref))?;
                if !types_match(&at, &str_ref) {
                    return self.err(format!(
                        "`std::fs::read_bytes` expects `&str`, found `{at}`"
                    ));
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::Vec(Box::new(Ty::Int(IntTy::U8))), Ty::String],
                ));
            }
            // v4.2: `std::fs::read_up_to(path: &str, n: i32)` ->
            // at most `n` bytes of the file as `Vec<u8>`, or
            // `Err` (same errors as `read_to_string`). Unlike
            // `read_bytes` it stops after `n` bytes (or at EOF),
            // so it can read a prefix of an unbounded file such
            // as `/dev/urandom` (docs/design/V4.2.md §4.7:
            // `crypto::random_bytes` uses this).
            if name == "std::fs::read_up_to" {
                if args.len() != 2 {
                    return self.err(format!(
                        "`std::fs::read_up_to` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let str_ref = Ty::Ref {
                    mutable: false,
                    inner: Box::new(Ty::Str),
                };
                let at = self.infer(&args[0], Some(&str_ref))?;
                if !types_match(&at, &str_ref) {
                    return self.err(format!(
                        "`std::fs::read_up_to` expects `&str`, found `{at}`"
                    ));
                }
                let nt = self.infer(&args[1], Some(&Ty::Int(IntTy::I32)))?;
                if !types_match(&nt, &Ty::Int(IntTy::I32)) {
                    return self.err(format!(
                        "`std::fs::read_up_to` expects `i32`, found `{nt}`"
                    ));
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::Vec(Box::new(Ty::Int(IntTy::U8))), Ty::String],
                ));
            }
            // v4.2: `std::time::unix_now()` -> seconds since the
            // Unix epoch as `i64`. Linux and macOS x86-64 only
            // (the Windows / macOS ARM64 gate is in main.rs;
            // freestanding is rejected below).
            if name == "std::time::unix_now" {
                if !args.is_empty() {
                    return self.err(format!(
                        "`std::time::unix_now` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                return Ok(Ty::Int(IntTy::I64));
            }
            // v4.6 (docs/design/V4.6.md §1): the rest of
            // `std::time`. `unix_now_parts` returns the wall
            // clock as `(epoch seconds, nanoseconds)` from one
            // read; `unix_now_millis` epoch milliseconds;
            // `monotonic_nanos` a monotonic instant value
            // (`i64` nanoseconds, unspecified origin — duration
            // arithmetic is subtraction); `elapsed_nanos` /
            // `elapsed_millis` measure from such an instant.
            // Same target gate as `unix_now` (Linux + macOS
            // x86-64; main.rs rejects Windows / macOS ARM64,
            // freestanding is rejected above).
            if name == "std::time::unix_now_parts" {
                if !args.is_empty() {
                    return self.err(format!(
                        "`std::time::unix_now_parts` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                return Ok(Ty::Tuple(vec![
                    Ty::Int(IntTy::I64),
                    Ty::Int(IntTy::I32),
                ]));
            }
            if name == "std::time::unix_now_millis"
                || name == "std::time::monotonic_nanos"
            {
                if !args.is_empty() {
                    return self.err(format!(
                        "`{name}` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                return Ok(Ty::Int(IntTy::I64));
            }
            if name == "std::time::elapsed_nanos"
                || name == "std::time::elapsed_millis"
            {
                if args.len() != 1 {
                    return self.err(format!(
                        "`{name}` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let at = self.infer(&args[0], Some(&Ty::Int(IntTy::I64)))?;
                if !types_match(&at, &Ty::Int(IntTy::I64)) {
                    return self.err(format!(
                        "`{name}` expects `i64`, found `{at}`"
                    ));
                }
                return Ok(Ty::Int(IntTy::I64));
            }
            // v4.6 (docs/design/V4.6.md §2): `std::fs::append`
            // / `append_bytes` — the `write` / `write_bytes`
            // shapes with append semantics (create if missing,
            // never truncate, write at end of file).
            if name == "std::fs::append" {
                if args.len() != 2 {
                    return self.err(format!(
                        "`std::fs::append` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let str_ref = Ty::Ref {
                    mutable: false,
                    inner: Box::new(Ty::Str),
                };
                let pt = self.infer(&args[0], Some(&str_ref))?;
                if !types_match(&pt, &str_ref) {
                    return self.err(format!(
                        "`std::fs::append` expects `&str` as its first argument, found `{pt}`"
                    ));
                }
                let ct = self.infer(&args[1], None)?;
                if ct != Ty::String && ct != str_ref {
                    return self.err(format!(
                        "`std::fs::append` expects `&str` or `String` as its second argument, found `{ct}`"
                    ));
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::Unit, Ty::String],
                ));
            }
            if name == "std::fs::append_bytes" {
                if args.len() != 2 {
                    return self.err(format!(
                        "`std::fs::append_bytes` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let str_ref = Ty::Ref {
                    mutable: false,
                    inner: Box::new(Ty::Str),
                };
                let pt = self.infer(&args[0], Some(&str_ref))?;
                if !types_match(&pt, &str_ref) {
                    return self.err(format!(
                        "`std::fs::append_bytes` expects `&str` as its first argument, found `{pt}`"
                    ));
                }
                let bt = self.infer(&args[1], None)?;
                let is_bytes = match strip_refs(bt.clone()) {
                    Ty::Vec(t) | Ty::Slice(t) => is_int(&t),
                    _ => false,
                };
                if !is_bytes {
                    return self.err(format!(
                        "`std::fs::append_bytes` expects `Vec<u8>` or `&[u8]` as its second argument, found `{bt}`"
                    ));
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::Unit, Ty::String],
                ));
            }
            // B0b: `std::fs::write(path: &str, content: &str)` /
            // `std::fs::write(path, content: String)` writes a whole
            // file (created or truncated), returning `Ok(())` or
            // `Err` with a message. The content is only borrowed.
            if name == "std::fs::write" {
                if args.len() != 2 {
                    return self.err(format!(
                        "`std::fs::write` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let str_ref = Ty::Ref {
                    mutable: false,
                    inner: Box::new(Ty::Str),
                };
                let pt = self.infer(&args[0], Some(&str_ref))?;
                if !types_match(&pt, &str_ref) {
                    return self.err(format!(
                        "`std::fs::write` expects `&str` as its first argument, found `{pt}`"
                    ));
                }
                let ct = self.infer(&args[1], None)?;
                if ct != Ty::String && ct != str_ref {
                    return self.err(format!(
                        "`std::fs::write` expects `&str` or `String` as its second argument, found `{ct}`"
                    ));
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::Unit, Ty::String],
                ));
            }
            // B0b: `std::fs::write_bytes(path: &str, bytes)` writes
            // raw bytes, where `bytes` is a `Vec<u8>` (or any
            // `Vec` of integers — each element's low byte is
            // written) or a `&[u8]` slice (`&v` on a `Vec<u8>`).
            // This is the form the compiler itself uses to write
            // ELF output. Returns `Ok(())` or `Err` with a message.
            if name == "std::fs::write_bytes" {
                if args.len() != 2 {
                    return self.err(format!(
                        "`std::fs::write_bytes` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let str_ref = Ty::Ref {
                    mutable: false,
                    inner: Box::new(Ty::Str),
                };
                let pt = self.infer(&args[0], Some(&str_ref))?;
                if !types_match(&pt, &str_ref) {
                    return self.err(format!(
                        "`std::fs::write_bytes` expects `&str` as its first argument, found `{pt}`"
                    ));
                }
                let bt = self.infer(&args[1], None)?;
                // `&v` on a `Vec<u8>` is `&[u8]` — a reference
                // around the slice — so strip references first.
                let is_bytes = match strip_refs(bt.clone()) {
                    Ty::Vec(t) | Ty::Slice(t) => is_int(&t),
                    _ => false,
                };
                if !is_bytes {
                    return self.err(format!(
                        "`std::fs::write_bytes` expects `Vec<u8>` or `&[u8]` as its second argument, found `{bt}`"
                    ));
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::Unit, Ty::String],
                ));
            }
            // B0b: `std::fs::set_executable(path: &str)` marks a
            // file executable (mode 0o755), returning `Ok(())` or
            // `Err` with a message. A compiler writes its output
            // with `write_bytes` and then calls this.
            if name == "std::fs::set_executable" {
                if args.len() != 1 {
                    return self.err(format!(
                        "`std::fs::set_executable` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let str_ref = Ty::Ref {
                    mutable: false,
                    inner: Box::new(Ty::Str),
                };
                let at = self.infer(&args[0], Some(&str_ref))?;
                if !types_match(&at, &str_ref) {
                    return self.err(format!(
                        "`std::fs::set_executable` expects `&str`, found `{at}`"
                    ));
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::Unit, Ty::String],
                ));
            }
            // v2.0 port (P0): `std::fs::create_dir_all(path: &str)`
            // creates a directory and all missing parents (mode
            // 0o755), returning `Ok(())` or `Err` with a message.
            // An already-existing directory is `Ok`, like Rust's
            // `fs::create_dir_all`. Needed by the Ferra-written
            // compiler's project mode (`ferra new`, `target/`).
            if name == "std::fs::create_dir_all" {
                if args.len() != 1 {
                    return self.err(format!(
                        "`std::fs::create_dir_all` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let str_ref = Ty::Ref {
                    mutable: false,
                    inner: Box::new(Ty::Str),
                };
                let at = self.infer(&args[0], Some(&str_ref))?;
                if !types_match(&at, &str_ref) {
                    return self.err(format!(
                        "`std::fs::create_dir_all` expects `&str`, found `{at}`"
                    ));
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::Unit, Ty::String],
                ));
            }
            // v3.4 (docs/design/V3.4.md §7): `std::fs::remove_file(path: &str)`
            // removes a file, returning `Ok(())` or `Err` with a
            // message (`"file not found"` when the path does not
            // exist). Needed by the Ferra-written compiler's
            // `ferra clean` (it has no other way to delete a file).
            if name == "std::fs::remove_file" || name == "std::fs::remove_dir" {
                if args.len() != 1 {
                    return self.err(format!(
                        "`{name}` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let str_ref = Ty::Ref {
                    mutable: false,
                    inner: Box::new(Ty::Str),
                };
                let at = self.infer(&args[0], Some(&str_ref))?;
                if !types_match(&at, &str_ref) {
                    return self.err(format!(
                        "`{name}` expects `&str`, found `{at}`"
                    ));
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::Unit, Ty::String],
                ));
            }
            // v2.0 port (P0): `std::fs::read_dir(path: &str)` lists
            // a directory's entry names (not full paths, in
            // filesystem order, `.` and `..` excluded) as
            // `Vec<String>`, or `Err` with a message. The caller
            // sorts when it needs a stable order (workspace glob
            // expansion does). Needed by the Ferra-written
            // compiler's resolver.
            if name == "std::fs::read_dir" {
                if args.len() != 1 {
                    return self.err(format!(
                        "`std::fs::read_dir` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let str_ref = Ty::Ref {
                    mutable: false,
                    inner: Box::new(Ty::Str),
                };
                let at = self.infer(&args[0], Some(&str_ref))?;
                if !types_match(&at, &str_ref) {
                    return self.err(format!(
                        "`std::fs::read_dir` expects `&str`, found `{at}`"
                    ));
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::Vec(Box::new(Ty::String)), Ty::String],
                ));
            }
            // v2.0 port (P0): `std::env::current_dir()` returns
            // the process working directory as `String`, or `Err`
            // with a message. Needed by the Ferra-written
            // compiler's manifest walk-up.
            if name == "std::env::current_dir" {
                if !args.is_empty() {
                    return self.err(format!(
                        "`std::env::current_dir` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::String, Ty::String],
                ));
            }
            // LSP port (P0): `std::io::read_stdin_line()` reads
            // one line from stdin (fd 0), blocking until a `\n`
            // arrives. Returns `Ok(line)` with the line without
            // its trailing `\n` (and without a trailing `\r`,
            // since LSP headers end `\r\n`); a final line with
            // no trailing newline is also `Ok`. EOF before any
            // byte is `Err("eof")`; a read failure is
            // `Err("cannot read stdin")`. The bytes are NOT
            // UTF-8-validated here — the LSP layer validates
            // them in Ferra before parsing (the runtime stores
            // strings as byte buffers, so validation in Ferra
            // is exact and testable). Windows/macOS return
            // `Err("cannot read stdin")` (P0 precedent).
            if name == "std::io::read_stdin_line" {
                if !args.is_empty() {
                    return self.err(format!(
                        "`std::io::read_stdin_line` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::String, Ty::String],
                ));
            }
            // LSP port (P0): `std::io::read_stdin_bytes(n: i32)`
            // reads exactly `n` bytes from stdin (fd 0),
            // looping over short reads. Returns `Ok(s)` with
            // `s.len() == n`; EOF before `n` bytes is
            // `Err("eof")`; a negative `n` is
            // `Err("invalid read size")`; a read failure is
            // `Err("cannot read stdin")`. `n == 0` is `Ok("")`.
            // UTF-8 validation is the caller's job, as above.
            if name == "std::io::read_stdin_bytes" {
                if args.len() != 1 {
                    return self.err(format!(
                        "`std::io::read_stdin_bytes` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let expected = Ty::Int(IntTy::I32);
                let at = self.infer(&args[0], Some(&expected))?;
                if at != expected {
                    return self.err(format!(
                        "`std::io::read_stdin_bytes` expects `i32`, found `{at}`"
                    ));
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::String, Ty::String],
                ));
            }
            // v4.7: std::io fd APIs (Linux + macOS x86-64;
            // gated at build time elsewhere).
            if name == "std::io::read_fd" {
                if args.len() != 2 {
                    return self.err(format!(
                        "`std::io::read_fd` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                for a in args {
                    let at = self.infer(a, Some(&Ty::Int(IntTy::I32)))?;
                    if at != Ty::Int(IntTy::I32) {
                        return self.err(format!(
                            "`std::io::read_fd` expects `i32` arguments, found `{at}`"
                        ));
                    }
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::String, Ty::String],
                ));
            }
            if name == "std::io::write_fd" {
                if args.len() != 2 {
                    return self.err(format!(
                        "`std::io::write_fd` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let at = self.infer(&args[0], Some(&Ty::Int(IntTy::I32)))?;
                if at != Ty::Int(IntTy::I32) {
                    return self.err(format!(
                        "`std::io::write_fd` expects `i32` fd, found `{at}`"
                    ));
                }
                let str_ref = Ty::Ref {
                    mutable: false,
                    inner: Box::new(Ty::Str),
                };
                let at = self.infer(&args[1], Some(&str_ref))?;
                if !types_match(&at, &str_ref) && at != Ty::String {
                    return self.err(format!(
                        "`std::io::write_fd` expects `&str`, found `{at}`"
                    ));
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::Unit, Ty::String],
                ));
            }
            if name == "std::io::close_fd" {
                if args.len() != 1 {
                    return self.err(format!(
                        "`std::io::close_fd` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let at = self.infer(&args[0], Some(&Ty::Int(IntTy::I32)))?;
                if at != Ty::Int(IntTy::I32) {
                    return self.err(format!(
                        "`std::io::close_fd` expects `i32`, found `{at}`"
                    ));
                }
                return Ok(Ty::Named(
                    "Result".to_string(),
                    vec![Ty::Unit, Ty::String],
                ));
            }
            if name == "__ferra_io_open" {
                if args.len() != 2 {
                    return self.err(
                        "`__ferra_io_open` takes 2 arguments".to_string(),
                    );
                }
                let str_ref = Ty::Ref {
                    mutable: false,
                    inner: Box::new(Ty::Str),
                };
                let at = self.infer(&args[0], Some(&str_ref))?;
                if !types_match(&at, &str_ref) && at != Ty::String {
                    return self.err(format!(
                        "`__ferra_io_open` expects `&str`, found `{at}`"
                    ));
                }
                let at = self.infer(&args[1], Some(&Ty::Int(IntTy::I32)))?;
                if at != Ty::Int(IntTy::I32) {
                    return self.err(format!(
                        "`__ferra_io_open` expects `i32` mode, found `{at}`"
                    ));
                }
                return Ok(Ty::Int(IntTy::I64));
            }
            // v1.3: `std::sync::mpsc::channel(cap)` creates a
            // bounded channel, returning the `(Sender<T>,
            // Receiver<T>)` tuple (see docs/design/V1.3.md §1–§2). `T` comes
            // from the expected type (a `let` annotation, a
            // parameter or a return type) and defaults to `i32`
            // when unconstrained, like `Vec::new` / `Mutex::new`;
            // it is validated in the §4.4 order (reference →
            // `Send` → single-slot).
            if name == "std::sync::mpsc::channel" {
                if args.len() != 1 {
                    return self.err(format!(
                        "`std::sync::mpsc::channel` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let inner_expected = match expected {
                    Some(Ty::Tuple(elems)) if elems.len() == 2 => {
                        match &elems[0] {
                            Ty::Named(n, a)
                                if n == "Sender" && a.len() == 1 =>
                            {
                                Some(a[0].clone())
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                };
                let cap_ty =
                    self.infer(&args[0], Some(&Ty::Int(IntTy::I32)))?;
                if !types_match_or_coerce(&cap_ty, &Ty::Int(IntTy::I32)) {
                    return self.err(format!(
                        "argument to `std::sync::mpsc::channel` has wrong type: expected `i32`, found `{cap_ty}`"
                    ));
                }
                let inner = inner_expected
                    .unwrap_or_else(|| Ty::Int(IntTy::I32));
                if let Some(msg) = channel_payload_error(
                    &inner,
                    &self.structs,
                    &self.enums,
                    &self.generic_structs,
                ) {
                    return self.err(msg);
                }
                return Ok(Ty::Tuple(vec![
                    Ty::Named("Sender".to_string(), vec![inner.clone()]),
                    Ty::Named("Receiver".to_string(), vec![inner]),
                ]));
            }
            // v1.2: `std::thread::spawn(f, arg)` spawns a thread
            // running the free function `f` (a bare function name,
            // not a value — Ferra has no closures or function
            // pointers) with the owned argument `arg`, returning a
            // `JoinHandle<T>` where `T` is `f`'s return type. The
            // argument must be `Send` and contain no reference at
            // any depth; both the argument and the return type must
            // fit in one 64-bit slot (see docs/design/V1.2.md §1–§2).
            if name == "std::thread::spawn" {
                if args.len() != 2 {
                    return self.err(format!(
                        "`std::thread::spawn` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let fname = match &args[0] {
                    Expr::Ident(n) => n.clone(),
                    _ => {
                        return self.err(
                            "`std::thread::spawn` expects a function name as its first argument"
                                .to_string(),
                        );
                    }
                };
                let Some(sig) = self.fns.get(&fname).cloned() else {
                    return self.err(format!(
                        "thread function `{fname}` not found"
                    ));
                };
                if !sig.type_params.is_empty() {
                    return self.err(format!(
                        "thread function `{fname}` is generic; generic thread functions are not supported in v1.2"
                    ));
                }
                if sig.params.len() != 1 {
                    return self.err(format!(
                        "thread function `{fname}` must take exactly 1 argument, got {}",
                        sig.params.len()
                    ));
                }
                let param_ty = sig.params[0].1.clone();
                let ret_ty = sig.ret.clone();
                let at = self.infer(&args[1], Some(&param_ty))?;
                if !types_match_or_coerce(&at, &param_ty) {
                    return self.err(format!(
                        "argument to thread function `{fname}` has wrong type: expected `{param_ty}`, found `{at}`"
                    ));
                }
                if contains_ref(&at) {
                    return self.err(format!(
                        "cannot send a borrowed value to another thread: type `{at}` contains a reference"
                    ));
                }
                if !ty_is_send(
                    &at,
                    &self.structs,
                    &self.enums,
                    &self.generic_structs,
                ) {
                    return self.err(format!(
                        "type `{at}` is not Send and cannot be sent to another thread"
                    ));
                }
                if !ty_is_single_slot(&at) {
                    return self.err(format!(
                        "type `{at}` cannot be sent to another thread: only single-slot values can cross a thread boundary"
                    ));
                }
                if contains_ref(&ret_ty) {
                    return self.err(format!(
                        "cannot return a borrowed value from a thread: type `{ret_ty}` contains a reference"
                    ));
                }
                if !ty_is_send(
                    &ret_ty,
                    &self.structs,
                    &self.enums,
                    &self.generic_structs,
                ) {
                    return self.err(format!(
                        "type `{ret_ty}` is not Send and cannot be returned from a thread"
                    ));
                }
                if !ty_is_single_slot(&ret_ty) {
                    return self.err(format!(
                        "type `{ret_ty}` cannot be returned from a thread: only single-slot values can cross a thread boundary"
                    ));
                }
                return Ok(Ty::Named("JoinHandle".to_string(), vec![ret_ty]));
            }
            // v3.2: `std::thread::scope(f, &x)` / `(&mut x)` — the
            // scoped-thread primitive (docs/design/V3.2.md §3).
            // `f` must be a plain one-argument free function whose
            // parameter is a borrow of a single-slot type; the
            // argument must be a borrow of a named place; the
            // return type follows the `spawn` rules (no reference,
            // `Send`, single-slot). The borrowed argument itself
            // is NOT `Send`-checked — that is the point of the
            // feature.
            if name == "std::thread::scope" {
                if args.len() != 2 {
                    return self.err(format!(
                        "`std::thread::scope` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let fname = match &args[0] {
                    Expr::Ident(n) => n.clone(),
                    _ => {
                        return self.err(
                            "`std::thread::scope` expects a function name as its first argument"
                                .to_string(),
                        );
                    }
                };
                let Some(sig) = self.fns.get(&fname).cloned() else {
                    return self.err(format!(
                        "thread function `{fname}` not found"
                    ));
                };
                if !sig.type_params.is_empty() {
                    return self.err(format!(
                        "thread function `{fname}` is generic; generic thread functions are not supported"
                    ));
                }
                if sig.params.len() != 1 {
                    if sig.params.is_empty() {
                        return self.err(format!(
                            "`std::thread::scope` thread function `{fname}` must take exactly 1 argument"
                        ));
                    }
                    return self.err(format!(
                        "thread function `{fname}` takes 1 argument, got {}",
                        sig.params.len()
                    ));
                }
                let param_ty = sig.params[0].1.clone();
                let ret_ty = sig.ret.clone();
                // The second argument must be a borrow of a named
                // place (a local, a parameter, or a field of one)
                // — never a borrow of a call result or other
                // temporary (docs/design/V3.2.md §3.5 case 4).
                let place_ok = match &args[1] {
                    Expr::Unary { op, expr }
                        if matches!(op, UnOp::Ref | UnOp::RefMut) =>
                    {
                        matches!(
                            expr.as_ref(),
                            Expr::Ident(_)
                                | Expr::Field { .. }
                                | Expr::Index { .. }
                        )
                    }
                    _ => false,
                };
                if !place_ok {
                    return self.err(
                        "`std::thread::scope` expects a borrowed argument: pass `&x` or `&mut x`"
                            .to_string(),
                    );
                }
                let inner_ty = match &param_ty {
                    Ty::Ref { inner, .. } => (**inner).clone(),
                    _ => {
                        return self.err(format!(
                            "thread function `{fname}` must take a borrowed argument for `std::thread::scope`"
                        ));
                    }
                };
                if !ty_is_single_slot(&inner_ty) {
                    return self.err(format!(
                        "type `{inner_ty}` cannot be borrowed into a scoped thread: only single-slot values can cross a thread boundary"
                    ));
                }
                let at = self.infer(&args[1], Some(&param_ty))?;
                if !types_match_or_coerce(&at, &param_ty) {
                    return self.err(format!(
                        "argument to thread function `{fname}` has wrong type: expected `{param_ty}`, found `{at}`"
                    ));
                }
                if contains_ref(&ret_ty) {
                    return self.err(format!(
                        "thread function `{fname}` cannot return a borrowed value: type `{ret_ty}` contains a reference"
                    ));
                }
                if !ty_is_send(
                    &ret_ty,
                    &self.structs,
                    &self.enums,
                    &self.generic_structs,
                ) {
                    return self.err(format!(
                        "type `{ret_ty}` is not Send and cannot be returned from a thread"
                    ));
                }
                if !ty_is_single_slot(&ret_ty) {
                    return self.err(format!(
                        "type `{ret_ty}` cannot be returned from a thread: only single-slot values can cross a thread boundary"
                    ));
                }
                return Ok(ret_ty);
            }
            // v3.2: the atomic constructors
            // (docs/design/V3.2.md §1) — one argument of the
            // payload type: `bool` for `AtomicBool`, an integer
            // for `AtomicI32` / `AtomicUsize`.
            if name == "std::sync::atomic::AtomicBool::new"
                || name == "std::sync::atomic::AtomicI32::new"
                || name == "std::sync::atomic::AtomicUsize::new"
            {
                if args.len() != 1 {
                    return self.err(format!(
                        "`{name}` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let bare = name.rsplit("::").nth(1).unwrap_or(name);
                let at = self.infer(&args[0], None)?;
                let ok = match bare {
                    "AtomicBool" => at == Ty::Bool,
                    _ => matches!(at, Ty::Int(_)),
                };
                if !ok {
                    let want = if bare == "AtomicBool" {
                        "a `bool`"
                    } else {
                        "an integer"
                    };
                    return self.err(format!(
                        "`{bare}::new` expects {want}, found `{at}`"
                    ));
                }
                return Ok(Ty::Named(bare.to_string(), vec![]));
            }
            // v3.2: `std::thread::sleep(ms: i32)` /
            // `yield_now()` (docs/design/V3.2.md §2).
            if name == "std::thread::sleep" {
                if args.len() != 1 {
                    return self.err(format!(
                        "`std::thread::sleep` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let at = self.infer(&args[0], None)?;
                if !matches!(at, Ty::Int(_)) {
                    return self.err(format!(
                        "`std::thread::sleep` expects an integer, found `{at}`"
                    ));
                }
                return Ok(Ty::Unit);
            }
            if name == "std::thread::yield_now" {
                if !args.is_empty() {
                    return self.err(format!(
                        "`std::thread::yield_now` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                return Ok(Ty::Unit);
            }
            // v3.2: `std::sync::mpsc::unbounded_channel()` — the
            // `channel()` shape with no capacity argument; `T`
            // comes from the expected type, like `channel()`.
            if name == "std::sync::mpsc::unbounded_channel" {
                if !args.is_empty() {
                    return self.err(format!(
                        "`std::sync::mpsc::unbounded_channel` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                let inner = match expected {
                    Some(Ty::Tuple(elems)) if elems.len() == 2 => {
                        match &elems[0] {
                            Ty::Named(n, a)
                                if n == "Sender" && a.len() == 1 =>
                            {
                                a[0].clone()
                            }
                            _ => Ty::Int(IntTy::I32),
                        }
                    }
                    _ => Ty::Int(IntTy::I32),
                };
                if let Some(msg) = channel_payload_error(
                    &inner,
                    &self.structs,
                    &self.enums,
                    &self.generic_structs,
                ) {
                    return self.err(msg);
                }
                return Ok(Ty::Tuple(vec![
                    Ty::Named("Sender".to_string(), vec![inner.clone()]),
                    Ty::Named("Receiver".to_string(), vec![inner]),
                ]));
            }
            // v3.2: `std::sync::mpsc::select(&rx1, &rx2)` — two
            // borrowed receivers of the same `T`, returning
            // `(i32, Option<T>)` (docs/design/V3.2.md §4.2).
            if name == "std::sync::mpsc::select" {
                if args.len() != 2 {
                    return self.err(format!(
                        "`std::sync::mpsc::select` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let mut payload: Option<Ty> = None;
                for arg in args {
                    let recv_ty = match arg {
                        Expr::Unary {
                            op: UnOp::Ref,
                            expr,
                        } => self.infer(expr, None)?,
                        _ => {
                            return self.err(
                                "`std::sync::mpsc::select` expects borrowed receivers (`&rx1`, `&rx2`)"
                                    .to_string(),
                            );
                        }
                    };
                    let t = match recv_ty {
                        Ty::Named(n, a)
                            if n == "Receiver" && a.len() == 1 =>
                        {
                            a[0].clone()
                        }
                        _ => {
                            return self.err(
                                "`std::sync::mpsc::select` expects borrowed receivers (`&rx1`, `&rx2`)"
                                    .to_string(),
                            );
                        }
                    };
                    match &payload {
                        None => payload = Some(t),
                        Some(prev) if *prev != t => {
                            return self.err(format!(
                                "receivers passed to `std::sync::mpsc::select` must have the same payload type: expected `{prev}`, found `{t}`"
                            ));
                        }
                        _ => {}
                    }
                }
                let inner = payload.expect("select payload");
                return Ok(Ty::Tuple(vec![
                    Ty::Int(IntTy::I32),
                    Ty::Named("Option".to_string(), vec![inner]),
                ]));
            }
            // v4.0: calling an `async fn` returns a `Future<T>` —
            // the body is not run by the call; it runs on its own
            // thread (§1.5). The parameters and return type were
            // validated against the `spawn` rules at declaration
            // time (see `register_fn`); here only the argument
            // types are checked against the declared parameters.
            if let Some(af) = self.async_fns.get(name).cloned() {
                if args.len() != af.params.len() {
                    return self.err(format!(
                        "async function `{name}` takes {} argument(s), got {}",
                        af.params.len(),
                        args.len()
                    ));
                }
                let mut param_tys = Vec::with_capacity(af.params.len());
                for p in &af.params {
                    param_tys.push(self.resolve_type(&p.ty)?);
                }
                let ret_ty = match &af.ret {
                    Some(t) => self.resolve_type(t)?,
                    None => Ty::Unit,
                };
                for (arg, pty) in args.iter().zip(param_tys.iter()) {
                    let at = self.infer(arg, Some(pty))?;
                    if !self.types_match_c(&at, pty) {
                        return self.err(format!(
                            "argument to async function `{name}` has wrong type: expected `{pty}`, found `{at}`"
                        ));
                    }
                }
                return Ok(Ty::Named("Future".to_string(), vec![ret_ty]));
            }
            if let Some(sig) = self.fns.get(name).cloned() {
                // v3.1.0 (§2.1): calling an `unsafe fn` requires
                // `unsafe`.
                if sig.is_unsafe && self.unsafe_depth == 0 {
                    return self.err(format!(
                        "call to unsafe function '{name}' requires an unsafe block"
                    ));
                }
                // Phase 7: a function from another module must be
                // `pub` to be called here.
                self.check_visible(name)?;
                let disp_name = self.disp(name);
                if args.len() != sig.params.len() {
                    return self.err(format!(
                        "function `{disp_name}` takes {} argument(s), got {}",
                        sig.params.len(),
                        args.len()
                    ));
                }
                // Phase 8: a generic fn is monomorphized per call —
                // infer each type parameter from the corresponding
                // argument type, then substitute it into the return
                // type. The body itself was already checked once
                // with the parameters as placeholders, so only
                // operations valid for every `T` may appear in it.
                if !sig.type_params.is_empty() {
                    let mut subst: HashMap<String, Ty> = HashMap::new();
                    // v4.11: closure-literal arguments are
                    // inferred last, with the type parameters
                    // bound by the other arguments substituted
                    // into the expected `fn` type — so
                    // `apply(|x| x + 1, 41)` infers `x: i64`
                    // from `T = i64` (bound by `41`... an
                    // integer literal binds `i32`; annotate or
                    // pass an `i64` value for `i64`).
                    let mut deferred: Vec<usize> = Vec::new();
                    for (i, (arg, (_, pty))) in
                        args.iter().zip(sig.params.iter()).enumerate()
                    {
                        if matches!(arg, Expr::Closure { .. }) {
                            deferred.push(i);
                            continue;
                        }
                        let at = self.infer(arg, Some(pty))?;
                        self.unify_param(pty, &at, &sig.type_params, &mut subst)?;
                    }
                    for i in deferred {
                        let arg = &args[i];
                        let pty = &sig.params[i].1;
                        let expected = subst_ty(pty, &subst);
                        let unbound: HashSet<String> = sig
                            .type_params
                            .iter()
                            .map(|tp| tp.name.clone())
                            .filter(|n| !subst.contains_key(n))
                            .collect();
                        if ty_mentions_names(&expected, &unbound) {
                            return self.err(format!(
                                "cannot infer the closure parameter types for `{disp_name}`: the type parameter is not bound by any other argument; annotate the closure parameters"
                            ));
                        }
                        let at = self.infer(arg, Some(&expected))?;
                        self.unify_param(pty, &at, &sig.type_params, &mut subst)?;
                    }
                    for tp in &sig.type_params {
                        if !subst.contains_key(&tp.name) {
                            return self.err(format!(
                                "cannot infer type parameter `{}` for function `{disp_name}`; every type parameter must appear in a parameter type (v1.0 has no turbofish syntax)",
                                tp.name
                            ));
                        }
                    }
                    // v4.0 (§3): a return type mentioning `T::Item`
                    // substitutes to the inferred concrete type's
                    // associated-type definition.
                    self.add_assoc_subst(&mut subst, &sig.type_params)?;
                    // v4.0: an `-> impl Trait` return carries its
                    // concrete type (substituted per call, §8.5.1).
                    let ret = subst_ty(
                        &self.attach_impl_concrete(name, sig.ret.clone()),
                        &subst,
                    );
                    return Ok(ret);
                }
                for (arg, (_, pty)) in args.iter().zip(sig.params.iter()) {
                    let at = self.infer(arg, Some(pty))?;
                    if !self.types_match_c(&at, pty) {
                        return self.err(format!(
                            "argument to `{disp_name}` has wrong type: expected `{pty}`, found `{at}`"
                        ));
                    }
                }
                // v4.0: an `-> impl Trait` return carries its
                // concrete type (§8.5.1).
                return Ok(self.attach_impl_concrete(name, sig.ret.clone()));
            }
            if let Some(ty) = self.try_variant_call(name, args, expected)? {
                return Ok(ty);
            }
            // v2.0 (§5.3 rule 2): a qualified path naming a package
            // that is not a dependency of the current package.
            if name.contains("::") {
                if let Some((first, _)) = name.split_once("::") {
                    if let Some(e) = self.package_first_seg_error(first) {
                        return Err(e);
                    }
                }
            }
            // v2.0 (§5.3 rule 1): a bare name that exists only in a
            // dependency gets a hint naming the qualified form.
            if !name.contains("::") {
                let mut cands: Vec<String> = self
                    .display
                    .values()
                    .filter(|d| {
                        d.rsplit("::").next() == Some(name)
                            && !d.starts_with(&format!("{}::", self.cur_package))
                    })
                    .cloned()
                    .collect();
                cands.sort();
                cands.dedup();
                cands.truncate(3);
                if cands.len() == 1 {
                    return self.err(format!(
                        "unknown function `{name}` (note: '{}' exists \u{2014} qualify it with the package name)",
                        cands[0]
                    ));
                }
                if cands.len() > 1 {
                    let listed: Vec<String> =
                        cands.iter().map(|c| format!("'{c}'")).collect();
                    return self.err(format!(
                        "unknown function `{name}` (note: {} exist \u{2014} qualify one with the package name)",
                        listed.join(", ")
                    ));
                }
            }
            return self.err(format!("unknown function `{name}`"));
        }
        // Phase 5a: `.len()` is the one method call v1 supports, for
        // arrays (and `String`/`&str`, `Vec<T>`/slices in later phases).
        // Anything else with a field callee is still rejected below.
        // Phase 5b adds `.push(x)` on `Vec<T>`.
        if let Expr::Field { base, name } = callee {
            // v4.8: SIMD vector methods. Only fires when the
            // receiver is a vector, so `HashMap::insert`, atomic
            // `store`, etc. keep their existing arms below.
            if matches!(
                name.as_str(),
                "extract" | "insert" | "reduce_add" | "cmp_eq" | "cmp_ne" | "cmp_lt"
                    | "cmp_le" | "cmp_gt" | "cmp_ge" | "any" | "all" | "select" | "store"
            ) {
                let bt = self.infer(base, None)?;
                let recv = strip_refs(bt.clone());
                if simd_of_ty(&recv).is_some() {
                    if let Some(ty) = self.infer_simd_method(&recv, name, args)? {
                        return Ok(ty);
                    }
                    return self.err(format!(
                        "type `{recv}` has no method `{name}()`; SIMD vectors provide `extract`, `insert`, `reduce_add`, `cmp_eq`, `cmp_ne`, `cmp_lt`, `cmp_le`, `cmp_gt`, `cmp_ge`, `any`, `all`, `select` and `store`"
                    ));
                }
            }
            // v3.1.0 (§2.3, §4): methods on a raw-pointer receiver.
            if matches!(
                name.as_str(),
                "is_null" | "offset" | "add" | "sub" | "read" | "write" | "read_volatile"
                    | "write_volatile"
            ) {
                let bt = self.infer(base, None)?;
                if let Ty::RawPtr { mutable, inner } = bt {
                    return self.infer_raw_ptr_method(base, name, &mutable, &inner, args);
                }
                // v4.7: `BufWriter::write` is handled below.
                let is_buf_writer = matches!(
                    strip_refs(bt.clone()),
                    Ty::Named(ref n, ref a) if n == "BufWriter" && a.is_empty()
                );
                if bt != Ty::Error && !is_buf_writer {
                    return self.err(format!(
                        "type `{bt}` has no method `{name}()`"
                    ));
                }
            }
            // v3.1.0 (§2.5): `Box::into_raw(self) -> *mut T`, unsafe only.
            if name == "into_raw" {
                let bt = self.infer(base, None)?;
                if let Ty::Box(inner) = bt {
                    self.require_unsafe("Box::into_raw")?;
                    if !args.is_empty() {
                        return self.err(format!(
                            "`into_raw` takes 0 arguments, got {}",
                            args.len()
                        ));
                    }
                    return Ok(Ty::RawPtr {
                        mutable: true,
                        inner,
                    });
                }
            }
            // v1.2: `m.lock() -> MutexGuard<T>` acquires the mutex
            // (spinning until free) and `h.join() -> T` blocks until
            // the thread finishes and returns its value. Neither
            // needs the base to be a mutable place: `lock()` mutates
            // the heap box, not the handle variable, and `join()`
            // consumes the handle (the borrow checker treats the
            // base as a move — see `borrowck::check_call`).
            if name == "lock" && args.is_empty() {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, a) if n == "Mutex" && a.len() == 1 => Ok(
                        Ty::Named("MutexGuard".to_string(), vec![a[0].clone()]),
                    ),
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `lock()`"
                    )),
                };
            }
            if name == "join" && args.is_empty() {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, a) if n == "JoinHandle" && a.len() == 1 => {
                        Ok(a[0].clone())
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `join()`"
                    )),
                };
            }
            // v1.3: `tx.send(v)` moves `v` into the channel (the
            // handle itself is only read, so repeated sends
            // typecheck); `rx.recv()` blocks and returns
            // `Option<T>`. The arms fire on the method name
            // first, so calling the wrong method on a handle is
            // the `has no method` error, not the generic one.
            if name == "send" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, a) if n == "Sender" && a.len() == 1 => {
                        if args.len() != 1 {
                            return self.err(format!(
                                "`send` takes 1 argument, got {}",
                                args.len()
                            ));
                        }
                        let at = self.infer(&args[0], Some(&a[0]))?;
                        if !types_match_or_coerce(&at, &a[0]) {
                            return self.err(format!(
                                "argument to 'send' has wrong type: expected '{}', found '{}'",
                                a[0], at
                            ));
                        }
                        Ok(Ty::Unit)
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `send()`"
                    )),
                };
            }
            if name == "recv" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, a) if n == "Receiver" && a.len() == 1 => {
                        if !args.is_empty() {
                            return self.err(format!(
                                "`recv` takes 0 arguments, got {}",
                                args.len()
                            ));
                        }
                        Ok(Ty::Named(
                            "Option".to_string(),
                            vec![a[0].clone()],
                        ))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `recv()`"
                    )),
                };
            }
            // v3.2: `tx.try_send(v) -> bool` — one non-blocking
            // attempt; `rx.try_recv() -> Option<T>` — the `recv`
            // shape without the wait (docs/design/V3.2.md §4.1).
            // The arms fire on the method name first, like `send`
            // / `recv` above.
            if name == "try_send" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, a) if n == "Sender" && a.len() == 1 => {
                        if args.len() != 1 {
                            return self.err(format!(
                                "`try_send` takes 1 argument, got {}",
                                args.len()
                            ));
                        }
                        let at = self.infer(&args[0], Some(&a[0]))?;
                        if !types_match_or_coerce(&at, &a[0]) {
                            return self.err(format!(
                                "argument to 'try_send' has wrong type: expected '{}', found '{}'",
                                a[0], at
                            ));
                        }
                        Ok(Ty::Bool)
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `try_send()`"
                    )),
                };
            }
            if name == "try_recv" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, a) if n == "Receiver" && a.len() == 1 => {
                        if !args.is_empty() {
                            return self.err(format!(
                                "`try_recv` takes 0 arguments, got {}",
                                args.len()
                            ));
                        }
                        Ok(Ty::Named(
                            "Option".to_string(),
                            vec![a[0].clone()],
                        ))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `try_recv()`"
                    )),
                };
            }
            // v3.2: `m.try_lock() -> Option<MutexGuard<T>>` and
            // `m.is_poisoned() -> bool` (docs/design/V3.2.md §5).
            if name == "try_lock" && args.is_empty() {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, a) if n == "Mutex" && a.len() == 1 => Ok(
                        Ty::Named(
                            "Option".to_string(),
                            vec![Ty::Named(
                                "MutexGuard".to_string(),
                                vec![a[0].clone()],
                            )],
                        ),
                    ),
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `try_lock()`"
                    )),
                };
            }
            if name == "is_poisoned" && args.is_empty() {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, a) if n == "Mutex" && a.len() == 1 => {
                        Ok(Ty::Bool)
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `is_poisoned()`"
                    )),
                };
            }
            // v4.0: `cv.wait(g)` / `cv.notify_one()` /
            // `cv.notify_all()` (docs/design/V4.0.md §6). `wait`
            // consumes the guard and returns a fresh guard for
            // the same mutex (Mesa semantics — re-check the
            // condition in a loop, §6.1).
            if name == "wait" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _) if n == "Condvar" => {
                        if args.len() != 1 {
                            return self.err(format!(
                                "`Condvar::wait` takes 1 argument, got {}",
                                args.len()
                            ));
                        }
                        let at = self.infer(&args[0], None)?;
                        match at {
                            Ty::Named(g, a)
                                if g == "MutexGuard" && a.len() == 1 =>
                            {
                                Ok(Ty::Named(
                                    "MutexGuard".to_string(),
                                    vec![a[0].clone()],
                                ))
                            }
                            Ty::Error => Ok(Ty::Error),
                            _ => self.err(format!(
                                "`Condvar::wait` expects a `MutexGuard<T>`, found `{at}`"
                            )),
                        }
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `wait()`"
                    )),
                };
            }
            if name == "notify_one" && args.is_empty() {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _) if n == "Condvar" => Ok(Ty::Unit),
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `notify_one()`"
                    )),
                };
            }
            if name == "notify_one" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _) if n == "Condvar" => self.err(format!(
                        "`Condvar::notify_one` takes 0 arguments, got {}",
                        args.len()
                    )),
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `notify_one()`"
                    )),
                };
            }
            if name == "notify_all" && args.is_empty() {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _) if n == "Condvar" => Ok(Ty::Unit),
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `notify_all()`"
                    )),
                };
            }
            if name == "notify_all" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _) if n == "Condvar" => self.err(format!(
                        "`Condvar::notify_all` takes 0 arguments, got {}",
                        args.len()
                    )),
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `notify_all()`"
                    )),
                };
            }
            // v3.2: the atomic methods (docs/design/V3.2.md §1):
            // `load() -> T`, `store(v: T) -> ()`,
            // `compare_exchange(expected: T, desired: T) -> bool`.
            if name == "load" && args.is_empty() {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _) if n == "AtomicBool" => Ok(Ty::Bool),
                    Ty::Named(n, _) if n == "AtomicI32" => {
                        Ok(Ty::Int(IntTy::I32))
                    }
                    Ty::Named(n, _) if n == "AtomicUsize" => {
                        Ok(Ty::Int(IntTy::I64))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `load()`"
                    )),
                };
            }
            if name == "store" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _) if n == "AtomicBool" => {
                        if args.len() != 1 {
                            return self.err(format!(
                                "`store` takes 1 argument, got {}",
                                args.len()
                            ));
                        }
                        let at = self.infer(&args[0], None)?;
                        if at != Ty::Bool {
                            return self.err(format!(
                                "argument to 'store' has wrong type: expected 'bool', found '{at}'"
                            ));
                        }
                        Ok(Ty::Unit)
                    }
                    Ty::Named(n, _) if n == "AtomicI32" => {
                        if args.len() != 1 {
                            return self.err(format!(
                                "`store` takes 1 argument, got {}",
                                args.len()
                            ));
                        }
                        let at = self.infer(&args[0], None)?;
                        if !matches!(at, Ty::Int(_)) {
                            return self.err(format!(
                                "argument to 'store' has wrong type: expected an integer, found '{at}'"
                            ));
                        }
                        Ok(Ty::Unit)
                    }
                    Ty::Named(n, _) if n == "AtomicUsize" => {
                        if args.len() != 1 {
                            return self.err(format!(
                                "`store` takes 1 argument, got {}",
                                args.len()
                            ));
                        }
                        let at = self.infer(&args[0], None)?;
                        if !matches!(at, Ty::Int(_)) {
                            return self.err(format!(
                                "argument to 'store' has wrong type: expected an integer, found '{at}'"
                            ));
                        }
                        Ok(Ty::Unit)
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `store()`"
                    )),
                };
            }
            if name == "compare_exchange" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _) if n == "AtomicBool" => {
                        if args.len() != 2 {
                            return self.err(format!(
                                "`compare_exchange` takes 2 arguments, got {}",
                                args.len()
                            ));
                        }
                        for arg in args {
                            let at = self.infer(arg, None)?;
                            if at != Ty::Bool {
                                return self.err(format!(
                                    "argument to 'compare_exchange' has wrong type: expected 'bool', found '{at}'"
                                ));
                            }
                        }
                        Ok(Ty::Bool)
                    }
                    Ty::Named(n, _)
                        if n == "AtomicI32" || n == "AtomicUsize" =>
                    {
                        if args.len() != 2 {
                            return self.err(format!(
                                "`compare_exchange` takes 2 arguments, got {}",
                                args.len()
                            ));
                        }
                        for arg in args {
                            let at = self.infer(arg, None)?;
                            if !matches!(at, Ty::Int(_)) {
                                return self.err(format!(
                                    "argument to 'compare_exchange' has wrong type: expected an integer, found '{at}'"
                                ));
                            }
                        }
                        Ok(Ty::Bool)
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `compare_exchange()`"
                    )),
                };
            }
            // `std::net` (docs/design/NET.md §1.1): the socket methods. The
            // arms fire on the method name first, so calling the
            // wrong method on a handle is the `has no method`
            // error, not the generic one (the `send` / `recv`
            // pattern above). The receiver is only borrowed: a
            // listener stays usable after `accept()`, a stream
            // after `read_up_to` / `write_all`.
            if name == "accept" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _) if n == "TcpListener" => {
                        if !args.is_empty() {
                            return self.err(format!(
                                "`accept` takes 0 arguments, got {}",
                                args.len()
                            ));
                        }
                        Ok(Ty::Named(
                            "Result".to_string(),
                            vec![
                                Ty::Named("TcpStream".to_string(), vec![]),
                                Ty::String,
                            ],
                        ))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `accept()`"
                    )),
                };
            }
            if name == "read_up_to" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _) if n == "TcpStream" => {
                        if args.len() != 1 {
                            return self.err(format!(
                                "`read_up_to` takes 1 argument, got {}",
                                args.len()
                            ));
                        }
                        let at = self.infer(
                            &args[0],
                            Some(&Ty::Int(IntTy::I32)),
                        )?;
                        if !types_match_or_coerce(
                            &at,
                            &Ty::Int(IntTy::I32),
                        ) {
                            return self.err(format!(
                                "argument to `read_up_to` has wrong type: expected `i32`, found `{at}`"
                            ));
                        }
                        Ok(Ty::Named(
                            "Result".to_string(),
                            vec![
                                Ty::Vec(Box::new(Ty::Int(IntTy::U8))),
                                Ty::String,
                            ],
                        ))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `read_up_to()`"
                    )),
                };
            }
            if name == "write_all" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _) if n == "TcpStream" => {
                        if args.len() != 1 {
                            return self.err(format!(
                                "`write_all` takes 1 argument, got {}",
                                args.len()
                            ));
                        }
                        let at = self.infer(&args[0], None)?;
                        let is_bytes = match strip_refs(at.clone()) {
                            Ty::Vec(t) | Ty::Slice(t) => is_int(&t),
                            _ => false,
                        };
                        if !is_bytes {
                            return self.err(format!(
                                "`write_all` expects `Vec<u8>` or `&[u8]`, found `{at}`"
                            ));
                        }
                        Ok(Ty::Named(
                            "Result".to_string(),
                            vec![Ty::Unit, Ty::String],
                        ))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `write_all()`"
                    )),
                };
            }
            if name == "write_all_str" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _) if n == "TcpStream" => {
                        if args.len() != 1 {
                            return self.err(format!(
                                "`write_all_str` takes 1 argument, got {}",
                                args.len()
                            ));
                        }
                        let str_ref = Ty::Ref {
                            mutable: false,
                            inner: Box::new(Ty::Str),
                        };
                        let at = self.infer(&args[0], Some(&str_ref))?;
                        if !types_match(&at, &str_ref)
                            && at != Ty::String
                        {
                            return self.err(format!(
                                "`write_all_str` expects `&str` or `String`, found `{at}`"
                            ));
                        }
                        Ok(Ty::Named(
                            "Result".to_string(),
                            vec![Ty::Unit, Ty::String],
                        ))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `write_all_str()`"
                    )),
                };
            }
            if name == "send_to" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _) if n == "UdpSocket" => {
                        if args.len() != 2 {
                            return self.err(format!(
                                "`send_to` takes 2 arguments, got {}",
                                args.len()
                            ));
                        }
                        let dt = self.infer(&args[0], None)?;
                        let is_bytes = match strip_refs(dt.clone()) {
                            Ty::Vec(t) | Ty::Slice(t) => is_int(&t),
                            _ => false,
                        };
                        if !is_bytes {
                            return self.err(format!(
                                "`send_to` expects `Vec<u8>` or `&[u8]` as its first argument, found `{dt}`"
                            ));
                        }
                        let str_ref = Ty::Ref {
                            mutable: false,
                            inner: Box::new(Ty::Str),
                        };
                        let at = self.infer(&args[1], Some(&str_ref))?;
                        if !types_match(&at, &str_ref) {
                            return self.err(format!(
                                "`send_to` expects `&str` as its second argument, found `{at}`"
                            ));
                        }
                        Ok(Ty::Named(
                            "Result".to_string(),
                            vec![Ty::Int(IntTy::I32), Ty::String],
                        ))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `send_to()`"
                    )),
                };
            }
            if name == "recv_from" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _) if n == "UdpSocket" => {
                        if args.len() != 1 {
                            return self.err(format!(
                                "`recv_from` takes 1 argument, got {}",
                                args.len()
                            ));
                        }
                        let at = self.infer(
                            &args[0],
                            Some(&Ty::Int(IntTy::I32)),
                        )?;
                        if !types_match_or_coerce(
                            &at,
                            &Ty::Int(IntTy::I32),
                        ) {
                            return self.err(format!(
                                "argument to `recv_from` has wrong type: expected `i32`, found `{at}`"
                            ));
                        }
                        Ok(Ty::Named(
                            "Result".to_string(),
                            vec![
                                Ty::Tuple(vec![
                                    Ty::Vec(Box::new(Ty::Int(
                                        IntTy::U8,
                                    ))),
                                    Ty::String,
                                ]),
                                Ty::String,
                            ],
                        ))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `recv_from()`"
                    )),
                };
            }
            // v4.2 (docs/design/V4.2.md §1.5/§4.1): the socket
            // extensions. `shutdown` is TcpStream-only;
            // `try_clone` / `set_nonblocking` / `local_addr`
            // work on all three socket types; the timeout
            // setters work on TcpStream and UdpSocket (not on a
            // listener — `accept` has no timeout).
            if name == "shutdown" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _) if n == "TcpStream" => {
                        if args.len() != 1 {
                            return self.err(format!(
                                "`shutdown` takes 1 argument, got {}",
                                args.len()
                            ));
                        }
                        let at = self.infer(
                            &args[0],
                            Some(&Ty::Int(IntTy::I32)),
                        )?;
                        if !types_match_or_coerce(
                            &at,
                            &Ty::Int(IntTy::I32),
                        ) {
                            return self.err(format!(
                                "argument to `shutdown` has wrong type: expected `i32`, found `{at}`"
                            ));
                        }
                        Ok(Ty::Named(
                            "Result".to_string(),
                            vec![Ty::Unit, Ty::String],
                        ))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `shutdown()`"
                    )),
                };
            }
            if name == "try_clone" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _)
                        if n == "TcpListener"
                            || n == "TcpStream"
                            || n == "UdpSocket" =>
                    {
                        if !args.is_empty() {
                            return self.err(format!(
                                "`try_clone` takes 0 arguments, got {}",
                                args.len()
                            ));
                        }
                        Ok(Ty::Named(
                            "Result".to_string(),
                            vec![
                                Ty::Named(n.to_string(), vec![]),
                                Ty::String,
                            ],
                        ))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `try_clone()`"
                    )),
                };
            }
            if name == "set_read_timeout" || name == "set_write_timeout" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _)
                        if n == "TcpStream" || n == "UdpSocket" =>
                    {
                        if args.len() != 1 {
                            return self.err(format!(
                                "`{name}` takes 1 argument, got {}",
                                args.len()
                            ));
                        }
                        let at = self.infer(
                            &args[0],
                            Some(&Ty::Int(IntTy::I32)),
                        )?;
                        if !types_match_or_coerce(
                            &at,
                            &Ty::Int(IntTy::I32),
                        ) {
                            return self.err(format!(
                                "argument to `{name}` has wrong type: expected `i32`, found `{at}`"
                            ));
                        }
                        Ok(Ty::Named(
                            "Result".to_string(),
                            vec![Ty::Unit, Ty::String],
                        ))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `{name}()`"
                    )),
                };
            }
            if name == "set_nonblocking" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _)
                        if n == "TcpListener"
                            || n == "TcpStream"
                            || n == "UdpSocket" =>
                    {
                        if args.len() != 1 {
                            return self.err(format!(
                                "`set_nonblocking` takes 1 argument, got {}",
                                args.len()
                            ));
                        }
                        let at = self.infer(&args[0], Some(&Ty::Bool))?;
                        if at != Ty::Bool {
                            return self.err(format!(
                                "argument to `set_nonblocking` has wrong type: expected `bool`, found `{at}`"
                            ));
                        }
                        Ok(Ty::Named(
                            "Result".to_string(),
                            vec![Ty::Unit, Ty::String],
                        ))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `set_nonblocking()`"
                    )),
                };
            }
            if name == "local_addr" {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Named(n, _)
                        if n == "TcpListener"
                            || n == "TcpStream"
                            || n == "UdpSocket" =>
                    {
                        if !args.is_empty() {
                            return self.err(format!(
                                "`local_addr` takes 0 arguments, got {}",
                                args.len()
                            ));
                        }
                        Ok(Ty::Named(
                            "Result".to_string(),
                            vec![Ty::String, Ty::String],
                        ))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `local_addr()`"
                    )),
                };
            }
            if name == "len" && args.is_empty() {
                let bt = self.infer(base, None)?;
                let bt = strip_refs(bt);
                return match bt {
                    Ty::Array(_, _)
                    | Ty::Slice(_)
                    | Ty::Vec(_)
                    | Ty::String
                    | Ty::Str => Ok(Ty::Int(IntTy::I32)),
                    Ty::Named(n, _) if n == "HashMap" => Ok(Ty::Int(IntTy::I32)),
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `len()`"
                    )),
                };
            }
            if name == "push" {
                // `v.push(x)` mutates the Vec in place (it may
                // realloc), so the Vec must be a mutable place.
                // B0b: `s.push(c)` appends one `char` to a `String`
                // (the `String` must be a mutable place, too).
                if args.len() != 1 {
                    return self.err(format!(
                        "`push` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let bt = self.infer(base, None)?;
                let bt_is_mut_ref = matches!(bt, Ty::Ref { mutable: true, .. });
                let bt_stripped = strip_refs(bt.clone());
                if bt_stripped == Ty::String && bt == Ty::String {
                    self.check_mutable_place(base)?;
                    let at = self.infer(&args[0], Some(&Ty::Char))?;
                    if at != Ty::Char {
                        return self.err(format!(
                            "`String::push` expects `char`, found `{at}`"
                        ));
                    }
                    return Ok(Ty::Unit);
                }
                let bt = bt_stripped;
                return match bt {
                    Ty::Vec(elem) => {
                        // B0c (G-29): pushing through a `&mut Vec`
                        // receiver (`self.push(x)` in a `&mut self`
                        // method) needs no mutable binding — the
                        // `&mut` already proves exclusive access.
                        // Only a plain (non-reference) base needs
                        // the mutable-place check.
                        if !bt_is_mut_ref {
                            self.check_mutable_place(base)?;
                        }
                        let at = self.infer(&args[0], Some(&elem))?;
                        if !types_match(&at, &elem) {
                            return self.err(format!(
                                "`push` argument has wrong type: expected `{elem}`, found `{at}`"
                            ));
                        }
                        Ok(Ty::Unit)
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `push()`"
                    )),
                };
            }
            // B0b string methods (SPEC §8). Read-only methods work
            // on `String` and on `&str` (including `&String`, which
            // strips to `String`); the mutating ones need a `String`
            // in a mutable place.
            let str_ref = Ty::Ref {
                mutable: false,
                inner: Box::new(Ty::Str),
            };
            let is_stringy = |t: &Ty| *t == Ty::String || *t == str_ref;
            // B0c (G-10): `HashMap<String, V>` methods (SPEC §8).
            // `insert` / `remove` mutate the map in place (the map
            // must be a mutable place, or behind a `&mut` reference,
            // like `Vec::push`); `get` / `contains` only read it.
            // Keys are `String` or `&str` (a `&str` key is copied
            // into the map); values move in. A non-map base (e.g.
            // a `String` for `.contains()`) falls through to the
            // string methods below.
            if matches!(name.as_str(), "insert" | "get" | "contains" | "remove") {
                let bt = self.infer(base, None)?;
                let bt_is_mut_ref =
                    matches!(bt, Ty::Ref { mutable: true, .. });
                let bt = strip_refs(bt);
                let vty = match &bt {
                    Ty::Named(n, a) if n == "HashMap" && a.len() == 2 => {
                        Some(a[1].clone())
                    }
                    Ty::Error => return Ok(Ty::Error),
                    _ => None,
                };
                if let Some(vty) = vty {
                if name == "insert" {
                    if args.len() != 2 {
                        return self.err(format!(
                            "`insert` takes 2 arguments, got {}",
                            args.len()
                        ));
                    }
                    if !bt_is_mut_ref {
                        self.check_mutable_place(base)?;
                    }
                    let kt = self.infer(&args[0], Some(&str_ref))?;
                    if !is_stringy(&kt) && kt != Ty::Error {
                        return self.err(format!(
                            "`insert` expects `&str` or `String` as its key, found `{kt}`"
                        ));
                    }
                    let at = self.infer(&args[1], Some(&vty))?;
                    if !types_match(&at, &vty) {
                        return self.err(format!(
                            "`insert` argument has wrong type: expected `{vty}`, found `{at}`"
                        ));
                    }
                    return Ok(Ty::Unit);
                }
                if args.len() != 1 {
                    return self.err(format!(
                        "`{name}` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                if name == "remove" && !bt_is_mut_ref {
                    self.check_mutable_place(base)?;
                }
                let kt = self.infer(&args[0], Some(&str_ref))?;
                if !is_stringy(&kt) && kt != Ty::Error {
                    return self.err(format!(
                        "`{name}` expects `&str` or `String` as its key, found `{kt}`"
                    ));
                }
                return Ok(match name.as_str() {
                    "get" => Ty::Named("Option".to_string(), vec![vty]),
                    _ => Ty::Bool,
                });
                }
            }
            // v4.10 stdlib batch (docs/design/V4.10.md): Vec
            // mutation ops, String/Vec capacity+reserve,
            // push_byte, sort_by. `insert`/`remove` reach here
            // only for non-HashMap bases (handled above).
            if matches!(
                name.as_str(),
                "pop" | "insert" | "remove" | "swap_remove" | "truncate"
                    | "clear" | "reserve" | "capacity" | "push_byte"
                    | "sort_by"
            ) {
                let bt = self.infer(base, None)?;
                let bt_is_mut_ref =
                    matches!(bt, Ty::Ref { mutable: true, .. });
                let bt_stripped = strip_refs(bt.clone());
                if bt_stripped == Ty::Error {
                    return Ok(Ty::Error);
                }
                // String capacity/reserve/push_byte.
                if bt_stripped == Ty::String {
                    match name.as_str() {
                        "capacity" if args.is_empty() => {
                            // `&str` has no capacity; `String` and
                            // `&String` do.
                            if bt == Ty::String
                                || matches!(&bt, Ty::Ref { inner, .. }
                                    if **inner == Ty::String)
                            {
                                return Ok(Ty::Int(IntTy::I32));
                            }
                            return self.err(
                                "type `&str` has no method `capacity()`"
                                    .to_string(),
                            );
                        }
                        "reserve" | "push_byte" if args.len() == 1 => {
                            if bt != Ty::String {
                                return self.err(format!(
                                    "type `{bt}` has no method `{name}()`"
                                ));
                            }
                            self.check_mutable_place(base)?;
                            let at = self.infer(
                                &args[0],
                                Some(&Ty::Int(IntTy::I32)),
                            )?;
                            if !is_int(&at) && at != Ty::Char {
                                return self.err(format!(
                                    "`{name}` expects an integer, found `{at}`"
                                ));
                            }
                            return Ok(Ty::Unit);
                        }
                        _ => {
                            return self.err(format!(
                                "type `{bt}` has no method `{name}()` with {} argument(s)",
                                args.len()
                            ));
                        }
                    }
                }
                let elem = match &bt_stripped {
                    Ty::Vec(e) => (**e).clone(),
                    _ => {
                        return self.err(format!(
                            "type `{bt_stripped}` has no method `{name}()`"
                        ));
                    }
                };
                if name == "capacity" {
                    if !args.is_empty() {
                        return self.err(
                            "`capacity` takes 0 arguments".to_string(),
                        );
                    }
                    return Ok(Ty::Int(IntTy::I32));
                }
                if !bt_is_mut_ref {
                    self.check_mutable_place(base)?;
                }
                match name.as_str() {
                    "pop" | "clear" => {
                        if !args.is_empty() {
                            return self.err(format!(
                                "`{name}` takes 0 arguments, got {}",
                                args.len()
                            ));
                        }
                        if name == "pop" {
                            return Ok(Ty::Named(
                                "Option".to_string(),
                                vec![elem],
                            ));
                        }
                        return Ok(Ty::Unit);
                    }
                    "remove" | "swap_remove" | "truncate" | "reserve" => {
                        if args.len() != 1 {
                            return self.err(format!(
                                "`{name}` takes 1 argument, got {}",
                                args.len()
                            ));
                        }
                        let at = self.infer(
                            &args[0],
                            Some(&Ty::Int(IntTy::I32)),
                        )?;
                        if !is_int(&at) {
                            return self.err(format!(
                                "`{name}` expects `i32`, found `{at}`"
                            ));
                        }
                        if name == "remove" || name == "swap_remove" {
                            return Ok(elem);
                        }
                        return Ok(Ty::Unit);
                    }
                    "insert" => {
                        if args.len() != 2 {
                            return self.err(format!(
                                "`insert` takes 2 arguments, got {}",
                                args.len()
                            ));
                        }
                        let it = self.infer(
                            &args[0],
                            Some(&Ty::Int(IntTy::I32)),
                        )?;
                        if !is_int(&it) {
                            return self.err(format!(
                                "`insert` expects an `i32` index, found `{it}`"
                            ));
                        }
                        let at = self.infer(&args[1], Some(&elem))?;
                        if !types_match(&at, &elem) {
                            return self.err(format!(
                                "`insert` argument has wrong type: expected `{elem}`, found `{at}`"
                            ));
                        }
                        return Ok(Ty::Unit);
                    }
                    "sort_by" => {
                        if matches!(elem, Ty::Tuple(_)) {
                            return self.err(format!(
                                "`sort_by()` is not supported for `Vec<{elem}>` (tuple elements are boxed)"
                            ));
                        }
                        if args.len() != 1 {
                            return self.err(format!(
                                "`sort_by` takes 1 argument (a comparator function), got {}",
                                args.len()
                            ));
                        }
                        let ref_elem = Ty::Ref {
                            mutable: false,
                            inner: Box::new(elem.clone()),
                        };
                        let (params, ret, bare) = self.infer_callable(
                            &args[0],
                            &[ref_elem.clone(), ref_elem.clone()],
                            None,
                            "sort_by",
                        )?;
                        if params.len() != 2
                            || !types_match(&params[0], &ref_elem)
                            || !types_match(&params[1], &ref_elem)
                            || !is_int(&ret)
                        {
                            return self.err(match &bare {
                                Some(fname) => format!(
                                    "`sort_by()` function `{fname}` must be `fn(&{elem}, &{elem}) -> i32`"
                                ),
                                None => format!(
                                    "`sort_by()` closure must be `fn(&{elem}, &{elem}) -> i32`, found `{}`",
                                    Ty::Fn(params, Box::new(ret))
                                ),
                            });
                        }
                        return Ok(Ty::Unit);
                    }
                    _ => unreachable!(),
                }
            }
            if name == "push_str" {
                if args.len() != 1 {
                    return self.err(format!(
                        "`push_str` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let bt = self.infer(base, None)?;
                if bt != Ty::String {
                    return self.err(format!(
                        "type `{bt}` has no method `push_str()`"
                    ));
                }
                self.check_mutable_place(base)?;
                let at = self.infer(&args[0], Some(&str_ref))?;
                if !is_stringy(&at) {
                    return self.err(format!(
                        "`push_str` expects `&str` or `String`, found `{at}`"
                    ));
                }
                return Ok(Ty::Unit);
            }
            if name == "is_empty" && args.is_empty() {
                let bt = strip_refs(self.infer(base, None)?);
                return match bt {
                    Ty::String | Ty::Str => Ok(Ty::Bool),
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `is_empty()`"
                    )),
                };
            }
            if matches!(name.as_str(), "starts_with" | "ends_with" | "contains") {
                if args.len() != 1 {
                    return self.err(format!(
                        "`{name}` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let bt = strip_refs(self.infer(base, None)?);
                if bt != Ty::String && bt != Ty::Str && bt != Ty::Error {
                    return self.err(format!(
                        "type `{bt}` has no method `{name}()`"
                    ));
                }
                let at = self.infer(&args[0], Some(&str_ref))?;
                if !is_stringy(&at) && at != Ty::Error {
                    return self.err(format!(
                        "`{name}` expects `&str` or `String`, found `{at}`"
                    ));
                }
                return Ok(Ty::Bool);
            }
            if name == "find" {
                if args.len() != 1 {
                    return self.err(format!(
                        "`find` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let bt = strip_refs(self.infer(base, None)?);
                if bt != Ty::String && bt != Ty::Str && bt != Ty::Error {
                    return self.err(format!(
                        "type `{bt}` has no method `find()`"
                    ));
                }
                let at = self.infer(&args[0], Some(&str_ref))?;
                if !is_stringy(&at) && at != Ty::Error {
                    return self.err(format!(
                        "`find` expects `&str` or `String`, found `{at}`"
                    ));
                }
                return Ok(Ty::Int(IntTy::I32));
            }
            if matches!(name.as_str(), "trim" | "trim_start" | "trim_end") && args.is_empty() {
                let bt = strip_refs(self.infer(base, None)?);
                return match bt {
                    Ty::String | Ty::Str => Ok(Ty::String),
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `{name}()`"
                    )),
                };
            }
            if name == "split" {
                if args.len() != 1 {
                    return self.err(format!(
                        "`split` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let bt = strip_refs(self.infer(base, None)?);
                if bt != Ty::String && bt != Ty::Str && bt != Ty::Error {
                    return self.err(format!(
                        "type `{bt}` has no method `split()`"
                    ));
                }
                let at = self.infer(&args[0], Some(&str_ref))?;
                if !is_stringy(&at) && at != Ty::Error {
                    return self.err(format!(
                        "`split` expects `&str` or `String`, found `{at}`"
                    ));
                }
                return Ok(Ty::Vec(Box::new(Ty::String)));
            }
            if name == "to_string" && args.is_empty() {
                let bt = strip_refs(self.infer(base, None)?);
                return match bt {
                    // v1.1 (floats): `f64`/`f32` print via the
                    // prelude `__ferra_f64_to_string`.
                    Ty::Int(_) | Ty::Bool | Ty::Char | Ty::String | Ty::Str
                    | Ty::Float(_) => Ok(Ty::String),
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `to_string()`"
                    )),
                };
            }
            // v1.1 (DOGFOOD items 2/3/4/8/9): case conversion,
            // `.clone()`, `.lines()` and `HashMap::keys()`.
            if matches!(name.as_str(), "to_lowercase" | "to_uppercase")
                && args.is_empty()
            {
                let bt = strip_refs(self.infer(base, None)?);
                return match bt {
                    Ty::String | Ty::Str => Ok(Ty::String),
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `{name}()`"
                    )),
                };
            }
            if matches!(
                name.as_str(),
                "to_ascii_lowercase" | "to_ascii_uppercase"
            ) && args.is_empty()
            {
                let bt = self.infer(base, None)?;
                return match bt {
                    Ty::Char => Ok(Ty::Char),
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `{name}()`"
                    )),
                };
            }
            if name == "clone" && args.is_empty() {
                let bt = strip_refs(self.infer(base, None)?);
                return match bt {
                    Ty::String | Ty::Str => Ok(Ty::String),
                    // v1.3: `tx.clone()` makes a second sender on
                    // the same channel (a receiver has no `clone`
                    // — it falls through to the error below).
                    Ty::Named(n, a) if n == "Sender" && a.len() == 1 => {
                        Ok(Ty::Named("Sender".to_string(), vec![a[0].clone()]))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `clone()`"
                    )),
                };
            }
            if name == "lines" && args.is_empty() {
                let bt = strip_refs(self.infer(base, None)?);
                return match bt {
                    Ty::String | Ty::Str => {
                        Ok(Ty::Vec(Box::new(Ty::String)))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `lines()`"
                    )),
                };
            }
            if name == "keys" && args.is_empty() {
                let bt = strip_refs(self.infer(base, None)?);
                return match bt {
                    Ty::Named(n, a)
                        if n == "HashMap" && a.len() == 2 =>
                    {
                        Ok(Ty::Vec(Box::new(Ty::String)))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `keys()`"
                    )),
                };
            }
            // v4.7 (DOGFOOD 4): `m.values()` — live values in
            // insertion order, pairing with `keys()[i]`.
            if name == "values" && args.is_empty() {
                let bt = strip_refs(self.infer(base, None)?);
                return match bt {
                    Ty::Named(n, a)
                        if n == "HashMap" && a.len() == 2 =>
                    {
                        Ok(Ty::Vec(Box::new(a[1].clone())))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `values()`"
                    )),
                };
            }
            // v4.11: `m.entries()` — live (key, value) pairs in
            // insertion order, pairing with `keys()[i]` /
            // `values()[i]`. Each pair is a boxed tuple element
            // of the returned `Vec<(String, V)>` (see `map_entries`
            // in src/ir.rs); keys and `String` values are cloned.
            if name == "entries" && args.is_empty() {
                let bt = strip_refs(self.infer(base, None)?);
                return match bt {
                    Ty::Named(n, a)
                        if n == "HashMap" && a.len() == 2 =>
                    {
                        Ok(Ty::Vec(Box::new(Ty::Tuple(vec![
                            Ty::String,
                            a[1].clone(),
                        ]))))
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt}` has no method `entries()`"
                    )),
                };
            }
            // v4.7: `v.sort()` — stable merge sort in place
            // (prelude; docs/design/V4.7.md section 5).
            if name == "sort" && args.is_empty() {
                let bt = self.infer(base, None)?;
                let bt_is_mut_ref =
                    matches!(bt, Ty::Ref { mutable: true, .. });
                let bt_stripped = strip_refs(bt.clone());
                return match bt_stripped {
                    Ty::Vec(elem) => {
                        let ok = matches!(
                            *elem,
                            Ty::Int(IntTy::I32)
                                | Ty::Int(IntTy::I64)
                                | Ty::Float(_)
                                | Ty::String
                                | Ty::Bool
                        );
                        if !ok {
                            return self.err(format!(
                                "`sort()` is not supported for `Vec<{elem}>` (supported: i32, i64, f32, f64, String, bool)"
                            ));
                        }
                        if !bt_is_mut_ref {
                            self.check_mutable_place(base)?;
                        }
                        Ok(Ty::Unit)
                    }
                    Ty::Error => Ok(Ty::Error),
                    _ => self.err(format!(
                        "type `{bt_stripped}` has no method `sort()`"
                    )),
                };
            }
            // v4.7: BufReader/BufWriter methods (prelude
            // structs; docs/design/V4.7.md section 2).
            if matches!(
                name.as_str(),
                "read_line" | "read_bytes" | "write" | "write_line" | "flush"
            ) {
                let bt = self.infer(base, None)?;
                let bt_is_mut_ref =
                    matches!(bt, Ty::Ref { mutable: true, .. });
                let bt_stripped = strip_refs(bt.clone());
                let recv = match &bt_stripped {
                    Ty::Named(n, a) if a.is_empty() => n.clone(),
                    _ => String::new(),
                };
                if recv == "BufReader" || recv == "BufWriter" {
                    if !bt_is_mut_ref {
                        self.check_mutable_place(base)?;
                    }
                    let result_string = Ty::Named(
                        "Result".to_string(),
                        vec![Ty::String, Ty::String],
                    );
                    let result_unit = Ty::Named(
                        "Result".to_string(),
                        vec![Ty::Unit, Ty::String],
                    );
                    return match (recv.as_str(), name.as_str()) {
                        ("BufReader", "read_line") if args.is_empty() => {
                            Ok(result_string)
                        }
                        ("BufReader", "read_bytes") if args.len() == 1 => {
                            let at = self.infer(
                                &args[0],
                                Some(&Ty::Int(IntTy::I32)),
                            )?;
                            if at != Ty::Int(IntTy::I32) {
                                return self.err(format!(
                                    "`read_bytes()` expects `i32`, found `{at}`"
                                ));
                            }
                            Ok(result_string)
                        }
                        ("BufWriter", "write" | "write_line")
                            if args.len() == 1 =>
                        {
                            let str_ref = Ty::Ref {
                                mutable: false,
                                inner: Box::new(Ty::Str),
                            };
                            let at = self.infer(&args[0], Some(&str_ref))?;
                            if !types_match(&at, &str_ref)
                                && at != Ty::String
                            {
                                return self.err(format!(
                                    "`{name}()` expects `&str`, found `{at}`"
                                ));
                            }
                            Ok(result_unit)
                        }
                        ("BufWriter", "flush") if args.is_empty() => {
                            Ok(result_unit)
                        }
                        _ => self.err(format!(
                            "type `{bt_stripped}` has no method `{name}()` with {} argument(s)",
                            args.len()
                        )),
                    };
                }
                if bt_stripped == Ty::Error {
                    return Ok(Ty::Error);
                }
                // Not a buffered type: fall through so trait /
                // no-method handling reports it (an inherent
                // `write` would have been rewritten in expand).
            }
            // v4.7 adapters, v4.11 callable arguments: map/
            // filter/fold take a bare fn name, a closure literal
            // (parameter types inferred from the element type),
            // or a `fn`-typed value (docs/design/V4.11.md §2.4).
            // `collect()` is the eager-adapter parity copy.
            if matches!(name.as_str(), "map" | "filter" | "fold" | "collect") {
                let bt = strip_refs(self.infer(base, None)?);
                let elem = match &bt {
                    Ty::Vec(e) => (**e).clone(),
                    Ty::Error => return Ok(Ty::Error),
                    _ => {
                        return self.err(format!(
                            "type `{bt}` has no method `{name}()`"
                        ));
                    }
                };
                if name == "collect" {
                    if !args.is_empty() {
                        return self.err(format!(
                            "`collect()` takes 0 arguments, got {}",
                            args.len()
                        ));
                    }
                    if !matches!(
                        elem,
                        Ty::Int(IntTy::I32)
                            | Ty::Int(IntTy::I64)
                            | Ty::Float(FloatTy::F64)
                            | Ty::String
                            | Ty::Bool
                    ) {
                        return self.err(format!(
                            "`collect()` is not supported for `Vec<{elem}>` (supported element types: i32, i64, f64, String, bool)"
                        ));
                    }
                    return Ok(Ty::Vec(Box::new(elem)));
                }
                let supported = |t: &Ty| {
                    matches!(
                        t,
                        Ty::Int(IntTy::I32)
                            | Ty::Int(IntTy::I64)
                            | Ty::Float(FloatTy::F64)
                            | Ty::String
                            | Ty::Bool
                    )
                };
                if !supported(&elem) {
                    return self.err(format!(
                        "`{name}()` is not supported for `Vec<{elem}>` (supported element types: i32, i64, f64, String, bool)"
                    ));
                }
                let (init_ty, farg) = if name == "fold" {
                    if args.len() != 2 {
                        return self.err(format!(
                            "`fold()` takes 2 arguments (init, function), got {}",
                            args.len()
                        ));
                    }
                    // v4.11: the element type is the expected
                    // type for the init value, so an integer
                    // literal init adopts the element's integer
                    // type (`xs.fold(0, |acc, x| acc + x)` over
                    // `Vec<i64>` accumulates in `i64`).
                    (Some(self.infer(&args[0], Some(&elem))?), &args[1])
                } else {
                    if args.len() != 1 {
                        return self.err(format!(
                            "`{name}()` takes 1 argument (a function), got {}",
                            args.len()
                        ));
                    }
                    (None, &args[0])
                };
                if name == "map" {
                    let (params, ret, bare) = self.infer_callable(
                        farg,
                        std::slice::from_ref(&elem),
                        None,
                        name,
                    )?;
                    if params.len() != 1 || !types_match(&params[0], &elem) {
                        return self.err(match &bare {
                            Some(fname) => format!(
                                "`map()` function `{fname}` must take one `{elem}` argument"
                            ),
                            None => format!(
                                "`map()` closure must take one `{elem}` argument, found `{}`",
                                Ty::Fn(params, Box::new(ret))
                            ),
                        });
                    }
                    if !supported(&ret) {
                        return self.err(match &bare {
                            Some(fname) => format!(
                                "`map()` function `{fname}` returns `{ret}` (supported: i32, i64, f64, String, bool)"
                            ),
                            None => format!(
                                "`map()` closure returns `{ret}` (supported: i32, i64, f64, String, bool)"
                            ),
                        });
                    }
                    return Ok(Ty::Vec(Box::new(ret)));
                }
                if name == "filter" {
                    let (params, ret, bare) = self.infer_callable(
                        farg,
                        std::slice::from_ref(&elem),
                        Some(&Ty::Bool),
                        name,
                    )?;
                    if params.len() != 1
                        || !types_match(&params[0], &elem)
                        || ret != Ty::Bool
                    {
                        return self.err(match &bare {
                            Some(fname) => format!(
                                "`filter()` function `{fname}` must be `fn({elem}) -> bool`"
                            ),
                            None => format!(
                                "`filter()` closure must be `fn({elem}) -> bool`, found `{}`",
                                Ty::Fn(params, Box::new(ret))
                            ),
                        });
                    }
                    return Ok(Ty::Vec(Box::new(elem)));
                }
                // fold
                let acc = init_ty.unwrap();
                if !supported(&acc) {
                    return self.err(format!(
                        "`fold()` accumulator type `{acc}` is not supported (supported: i32, i64, f64, String, bool)"
                    ));
                }
                let (params, ret, bare) = self.infer_callable(
                    farg,
                    &[acc.clone(), elem.clone()],
                    Some(&acc),
                    name,
                )?;
                if params.len() != 2
                    || !types_match(&params[0], &acc)
                    || !types_match(&params[1], &elem)
                    || !types_match(&ret, &acc)
                {
                    return self.err(match &bare {
                        Some(fname) => format!(
                            "`fold()` function `{fname}` must be `fn({acc}, {elem}) -> {acc}`"
                        ),
                        None => format!(
                            "`fold()` closure must be `fn({acc}, {elem}) -> {acc}`, found `{}`",
                            Ty::Fn(params, Box::new(ret))
                        ),
                    });
                }
                return Ok(acc);
            }
        }
        // v1.1 (real traits): a field call that is none of the
        // builtins above may be a trait method call — resolved by
        // receiver type (concrete) or by bounds (type parameter).
        // If no trait provides the method, fall through to the
        // usual "no method" error below.
        if let Expr::Field { base, name } = callee {
            if let Some(ty) = self.try_trait_call(base, name, args)? {
                return Ok(ty);
            }
        }
        if matches!(callee, Expr::Field { .. }) {
            let name = match callee {
                Expr::Field { name, .. } => name.as_str(),
                _ => unreachable!(),
            };
            return self.err(
                format!("no method `{name}` for this type; v1.0 methods come from `impl` blocks on i32, bool, String, Vec<T> and Box<T> (plus `.len()` and `.push()`, and the `String` methods `.push_str()`, `.is_empty()`, `.starts_with()`, `.ends_with()`, `.contains()`, `.find()`, `.trim()` / `.trim_start()` / `.trim_end()`, `.split()`, `.to_lowercase()`, `.to_uppercase()`, `.lines()`, `.clone()` and `.to_string()`, the `char` methods `.to_ascii_lowercase()` / `.to_ascii_uppercase()`, and the `HashMap` methods `.insert()`, `.get()`, `.contains()`, `.remove()`, `.keys()`, `.values()` and `.entries()`, `Vec::sort()`, the float math methods `.sqrt()`, `.pow()`, `.exp()`, `.log()`, `.sin()`, `.cos()`, `.tan()`, `.floor()`, `.ceil()`, `.round()` and `.abs()`), and method names must be unique across `impl` blocks")
            );
        }
        self.err("expression is not callable".to_string())
    }

    fn infer_vec_macro(
        &mut self,
        args: &[Expr],
        expected: Option<&Ty>,
    ) -> Result<Ty, TypeError> {
        let elem_expected = match expected {
            Some(Ty::Vec(t)) => Some((**t).clone()),
            _ => None,
        };
        if args.is_empty() {
            // Phase 5b: an empty `vec![]` defaults to `Vec<i32>`
            // (like `Vec::new()` without an annotation).
            return match elem_expected {
                Some(t) => Ok(Ty::Vec(Box::new(t))),
                None => Ok(Ty::Vec(Box::new(Ty::Int(IntTy::I32)))),
            };
        }
        let first = self.infer(&args[0], elem_expected.as_ref())?;
        for arg in &args[1..] {
            let t = self.infer(arg, Some(&first))?;
            if !types_match(&t, &first) {
                return self.err(format!(
                    "`vec!` elements must all have the same type: expected `{first}`, found `{t}`"
                ));
            }
        }
        Ok(Ty::Vec(Box::new(first)))
    }

    /// Enum variant constructors used as calls: `Some(x)`, `Ok(x)`,
    /// `Err(x)`, `Shape::Circle(r)`. Returns `Ok(None)` when `name` is
    /// not a variant at all.
    fn try_variant_call(
        &mut self,
        name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
    ) -> Result<Option<Ty>, TypeError> {
        let option_arg = |expected: Option<&Ty>| -> Option<Ty> {
            match expected {
                Some(Ty::Named(n, a)) if n == "Option" && a.len() == 1 => {
                    Some(a[0].clone())
                }
                _ => None,
            }
        };
        let result_args = |expected: Option<&Ty>| -> Option<(Ty, Ty)> {
            match expected {
                Some(Ty::Named(n, a)) if n == "Result" && a.len() == 2 => {
                    Some((a[0].clone(), a[1].clone()))
                }
                _ => None,
            }
        };
        match name {
            "Some" => {
                if args.len() != 1 {
                    return self.err("`Some` takes 1 argument".to_string());
                }
                let inner_exp = option_arg(expected);
                let at = self.infer(&args[0], inner_exp.as_ref())?;
                return Ok(Some(Ty::Named("Option".to_string(), vec![at])));
            }
            "Ok" => {
                if args.len() != 1 {
                    return self.err("`Ok` takes 1 argument".to_string());
                }
                let at = match result_args(expected) {
                    Some((t, e)) => {
                        let at = self.infer(&args[0], Some(&t))?;
                        if !types_match(&at, &t) {
                            return self.err(format!(
                                "argument to `Ok` has wrong type: expected `{t}`, found `{at}`"
                            ));
                        }
                        return Ok(Some(Ty::Named(
                            "Result".to_string(),
                            vec![at, e],
                        )));
                    }
                    None => self.infer(&args[0], None)?,
                };
                let _ = at;
                return self.err(
                    "cannot infer the error type of `Ok(...)`; add a type annotation, e.g. `let x: Result<i32, String> = Ok(42);`"
                        .to_string(),
                );
            }
            "Err" => {
                if args.len() != 1 {
                    return self.err("`Err` takes 1 argument".to_string());
                }
                let at = match result_args(expected) {
                    Some((t, e)) => {
                        let at = self.infer(&args[0], Some(&e))?;
                        if !types_match(&at, &e) {
                            return self.err(format!(
                                "argument to `Err` has wrong type: expected `{e}`, found `{at}`"
                            ));
                        }
                        return Ok(Some(Ty::Named(
                            "Result".to_string(),
                            vec![t, at],
                        )));
                    }
                    None => self.infer(&args[0], None)?,
                };
                let _ = at;
                return self.err(
                    "cannot infer the value type of `Err(...)`; add a type annotation, e.g. `let x: Result<i32, String> = Err(String::from(\"e\"));`"
                        .to_string(),
                );
            }
            _ => {}
        }
        if let Some((enum_name, variant)) = name.split_once("::") {
            if let Some(variants) = self.enums.get(enum_name).cloned() {
                // Phase 7: an enum from another module must be `pub`
                // for its variants to be constructed here.
                self.check_visible(enum_name)?;
                match variants.iter().find(|(n, _)| n == variant) {
                    Some((_, fields)) => {
                        if args.len() != fields.len() {
                            return self.err(format!(
                                "variant `{name}` takes {} argument(s), got {}",
                                fields.len(),
                                args.len()
                            ));
                        }
                        for (arg, fty) in args.iter().zip(fields.iter()) {
                            let at = self.infer(arg, Some(fty))?;
                            if !types_match(&at, fty) {
                                return self.err(format!(
                                    "argument to `{name}` has wrong type: expected `{fty}`, found `{at}`"
                                ));
                            }
                        }
                        return Ok(Some(Ty::Named(enum_name.to_string(), vec![])));
                    }
                    None => {
                        return self.err(format!(
                            "enum `{enum_name}` has no variant `{variant}`"
                        ));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Resolve a variant name to (enum name, field types). Builtin
    /// `None` is `Option`'s unit variant; `Some`/`Ok`/`Err` have
    /// context-dependent field types and are handled by callers.
    fn resolve_variant(&self, name: &str) -> Result<(String, Vec<Ty>), TypeError> {
        if name == "None" {
            return Ok(("Option".to_string(), vec![]));
        }
        if let Some((enum_name, variant)) = name.split_once("::") {
            if let Some(variants) = self.enums.get(enum_name) {
                // Phase 7: an enum from another module must be `pub`
                // for its variants to be used in patterns here.
                self.check_visible(enum_name)?;
                if let Some((_, fields)) = variants.iter().find(|(n, _)| n == variant) {
                    return Ok((enum_name.to_string(), fields.clone()));
                }
                return self.err(format!(
                    "enum `{enum_name}` has no variant `{variant}`"
                ));
            }
            // v2.0 (§5.3 rule 2): a qualified variant path
            // naming a non-dependency package.
            if let Some(e) = self.package_first_seg_error(enum_name) {
                return Err(e);
            }
            return self.err(format!("unknown enum `{}`", self.disp(enum_name)));
        }
        self.err(format!("unknown variant `{name}`"))
    }

    /// A bare unit variant name (e.g. `Red` for `enum Color { Red }`)
    /// that unambiguously names one variant. `None` is handled by callers.
    fn bare_unit_variant(&self, name: &str) -> Option<(String, Vec<Ty>)> {
        let mut found: Option<(String, Vec<Ty>)> = None;
        for (enum_name, variants) in &self.enums {
            for (vname, fields) in variants {
                if vname == name && fields.is_empty() {
                    if found.is_some() {
                        return None; // ambiguous across enums: treat as binding
                    }
                    found = Some((enum_name.clone(), fields.clone()));
                }
            }
        }
        found
    }

    // ---------- match exhaustiveness (Phase 7) ----------

    /// True when a pattern matches every value it could be applied
    /// to: `_`, a binding, or a tuple of such patterns. A literal
    /// (`Some(0)`, `true`) or a nested variant pattern is refutable,
    /// and an identifier that names a unit variant matches only that
    /// variant, not every value.
    fn pattern_is_irrefutable(&self, pat: &Pattern) -> bool {
        match pat {
            Pattern::Wildcard => true,
            Pattern::Ident(name) => {
                if name == "None" {
                    return false;
                }
                self.bare_unit_variant(name).is_none()
            }
            Pattern::Tuple(pats) => {
                pats.iter().all(|p| self.pattern_is_irrefutable(p))
            }
            _ => false,
        }
    }

    /// A `match` must cover every possible value of the scrutinee
    /// type, or have a `_` (or binding) arm as a fallback:
    /// - `bool`: both `true` and `false`;
    /// - `Option<T>`: `Some` and `None`; `Result<T, E>`: `Ok` and `Err`;
    /// - a user enum: every variant (a variant counts as covered
    ///   only when its payload pattern is irrefutable — `Some(0)`
    ///   does not cover all of `Some`);
    /// - integers and everything else (tuples, strings, ...): a `_`
    ///   or binding arm is required (there is no way to enumerate
    ///   all integer values, and tuple exhaustiveness is not
    ///   analysed in v1).
    fn check_exhaustive(&self, scrut: &Ty, arms: &[MatchArm]) -> Result<(), TypeError> {
        if *scrut == Ty::Error {
            return Ok(()); // suppress follow-on errors
        }
        let mut has_wildcard = false;
        let mut covered: HashSet<String> = HashSet::new();
        let mut bool_vals: HashSet<bool> = HashSet::new();
        for arm in arms {
            match &arm.pattern {
                Pattern::Wildcard => has_wildcard = true,
                Pattern::Ident(name) => {
                    if name == "None" {
                        covered.insert("None".to_string());
                    } else if let Some((enum_name, _)) = self.bare_unit_variant(name) {
                        // A bare unit variant covers its variant
                        // only when it belongs to the scrutinee enum.
                        if let Ty::Named(n, _) = scrut {
                            if n == &enum_name {
                                covered.insert(name.clone());
                            }
                        }
                    } else {
                        has_wildcard = true; // a binding covers everything
                    }
                }
                Pattern::Bool(b) => {
                    bool_vals.insert(*b);
                }
                Pattern::Int(_) => {
                    // One integer literal covers one value only.
                }
                Pattern::Tuple(_) => {
                    // Tuple exhaustiveness is not analysed in v1.
                }
                Pattern::EnumVariant { name, args } => {
                    if args.iter().all(|p| self.pattern_is_irrefutable(p)) {
                        // `Shape::Circle` covers variant `Circle`;
                        // `Some`/`Ok`/`Err` cover their variant.
                        let key = match name.split_once("::") {
                            Some((_, variant)) => variant.to_string(),
                            None => name.clone(),
                        };
                        covered.insert(key);
                    }
                }
            }
        }
        if has_wildcard {
            return Ok(());
        }
        match scrut {
            Ty::Bool => {
                if bool_vals.contains(&true) && bool_vals.contains(&false) {
                    Ok(())
                } else {
                    let missing = if bool_vals.contains(&true) {
                        "false"
                    } else {
                        "true"
                    };
                    self.err(format!(
                        "non-exhaustive match on `bool`: missing `{missing}` — add an arm for it or a `_` arm"
                    ))
                }
            }
            Ty::Named(n, _) if n == "Option" => {
                let mut missing = Vec::new();
                if !covered.contains("Some") {
                    missing.push("`Some(_)`");
                }
                if !covered.contains("None") {
                    missing.push("`None`");
                }
                if missing.is_empty() {
                    Ok(())
                } else {
                    self.err(format!(
                        "non-exhaustive match on `Option<T>`: missing {} — add arms for them or a `_` arm",
                        missing.join(" and ")
                    ))
                }
            }
            Ty::Named(n, _) if n == "Result" => {
                let mut missing = Vec::new();
                if !covered.contains("Ok") {
                    missing.push("`Ok(_)`");
                }
                if !covered.contains("Err") {
                    missing.push("`Err(_)`");
                }
                if missing.is_empty() {
                    Ok(())
                } else {
                    self.err(format!(
                        "non-exhaustive match on `Result<T, E>`: missing {} — add arms for them or a `_` arm",
                        missing.join(" and ")
                    ))
                }
            }
            Ty::Named(n, _) if self.enums.contains_key(n) => {
                let variants = self.enums.get(n).cloned().unwrap_or_default();
                let missing: Vec<&str> = variants
                    .iter()
                    .map(|(v, _)| v.as_str())
                    .filter(|v| !covered.contains(*v))
                    .collect();
                if missing.is_empty() {
                    Ok(())
                } else {
                    self.err(format!(
                        "non-exhaustive match on `{n}`: missing variant(s) {} — add arms for them or a `_` arm",
                        missing
                            .iter()
                            .map(|v| format!("`{v}`"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                }
            }
            Ty::Int(_) => self.err(
                "non-exhaustive match on an integer: add a `_` arm".to_string(),
            ),
            _ => self.err(
                "non-exhaustive match: add a `_` arm".to_string(),
            ),
        }
    }

    // ---------- patterns ----------

    fn bind_pattern(&mut self, pat: &Pattern, scrut: &Ty) -> Result<(), TypeError> {
        match pat {
            Pattern::Wildcard => Ok(()),
            Pattern::Ident(name) => {
                if name == "None" {
                    return match scrut {
                        Ty::Named(n, _) if n == "Option" => Ok(()),
                        _ => self.err(
                            "pattern `None` only matches `Option<T>`".to_string(),
                        ),
                    };
                }
                if let Some((enum_name, _)) = self.bare_unit_variant(name) {
                    match scrut {
                        Ty::Named(n, _) if n == &enum_name => return Ok(()),
                        _ => {
                            return self.err(format!(
                                "pattern `{name}` is a variant of `{enum_name}`, but the matched value has type `{scrut}`"
                            ))
                        }
                    }
                }
                self.declare_var(name.clone(), scrut.clone(), false, false);
                Ok(())
            }
            Pattern::Int(_) => {
                if is_int(scrut) || *scrut == Ty::Error {
                    Ok(())
                } else {
                    self.err(format!(
                        "integer pattern cannot match a value of type `{scrut}`"
                    ))
                }
            }
            Pattern::Bool(_) => {
                if *scrut == Ty::Bool || *scrut == Ty::Error {
                    Ok(())
                } else {
                    self.err(format!(
                        "boolean pattern cannot match a value of type `{scrut}`"
                    ))
                }
            }
            Pattern::Tuple(pats) => match scrut {
                Ty::Tuple(elems) => {
                    if pats.len() != elems.len() {
                        return self.err(format!(
                            "tuple pattern has {} element(s), but the matched value is a tuple of {} element(s)",
                            pats.len(),
                            elems.len()
                        ));
                    }
                    for (p, t) in pats.iter().zip(elems.iter()) {
                        self.bind_pattern(p, t)?;
                    }
                    Ok(())
                }
                // `()` as a pattern matches the unit type: `Ok(())`
                // is how a `Result<(), E>` success is matched.
                Ty::Unit if pats.is_empty() => Ok(()),
                Ty::Error => Ok(()),
                _ => self.err(format!(
                    "tuple pattern cannot match a value of type `{scrut}`"
                )),
            },
            Pattern::EnumVariant { name, args } => {
                // Builtin constructors use the scrutinee's type parameters.
                match name.as_str() {
                    "Some" => {
                        let inner = match scrut {
                            Ty::Named(n, a) if n == "Option" && a.len() == 1 => {
                                a[0].clone()
                            }
                            _ => {
                                return self.err(
                                    "pattern `Some(x)` only matches `Option<T>`".to_string(),
                                )
                            }
                        };
                        if args.len() != 1 {
                            return self.err(
                                "pattern `Some` takes 1 argument".to_string(),
                            );
                        }
                        return self.bind_pattern(&args[0], &inner);
                    }
                    "Ok" => {
                        let inner = match scrut {
                            Ty::Named(n, a) if n == "Result" && a.len() == 2 => {
                                a[0].clone()
                            }
                            _ => {
                                return self.err(
                                    "pattern `Ok(x)` only matches `Result<T, E>`".to_string(),
                                )
                            }
                        };
                        if args.len() != 1 {
                            return self.err("pattern `Ok` takes 1 argument".to_string());
                        }
                        return self.bind_pattern(&args[0], &inner);
                    }
                    "Err" => {
                        let inner = match scrut {
                            Ty::Named(n, a) if n == "Result" && a.len() == 2 => {
                                a[1].clone()
                            }
                            _ => {
                                return self.err(
                                    "pattern `Err(x)` only matches `Result<T, E>`".to_string(),
                                )
                            }
                        };
                        if args.len() != 1 {
                            return self.err("pattern `Err` takes 1 argument".to_string());
                        }
                        return self.bind_pattern(&args[0], &inner);
                    }
                    _ => {}
                }
                let (enum_name, fields) = self.resolve_variant(name)?;
                match scrut {
                    Ty::Named(n, _) if n == &enum_name => {}
                    Ty::Error => return Ok(()),
                    _ => {
                        return self.err(format!(
                            "pattern `{name}` is a variant of `{enum_name}`, but the matched value has type `{scrut}`"
                        ))
                    }
                }
                if args.len() != fields.len() {
                    return self.err(format!(
                        "pattern `{name}` takes {} argument(s), got {}",
                        fields.len(),
                        args.len()
                    ));
                }
                for (p, t) in args.iter().zip(fields.iter()) {
                    self.bind_pattern(p, t)?;
                }
                Ok(())
            }
        }
    }
}

/// Strip `&`/`Box` layers for field access and indexing, which
/// auto-deref as in Rust (`p.x` where `p: &Point`).
pub(crate) fn strip_refs(mut ty: Ty) -> Ty {
    loop {
        match ty {
            Ty::Ref { inner, .. } | Ty::Box(inner) => ty = *inner,
            other => return other,
        }
    }
}

/// Split a numeric literal into (digits, suffix): `"5u64"` -> `("5", Some("u64"))`.
fn split_suffix(s: &str) -> (&str, Option<&str>) {
    let idx = s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len());
    let (digits, suffix) = s.split_at(idx);
    (digits, if suffix.is_empty() { None } else { Some(suffix) })
}

fn check_int_range(digits: &str, ty: &IntTy, line: usize) -> Result<(), TypeError> {
    let clean: String = digits.chars().filter(|c| *c != '_').collect();
    match clean.parse::<u128>() {
        Ok(v) if v <= ty.max_literal() => Ok(()),
        _ => Err(TypeError::new(
            format!("integer literal `{digits}` is out of range for `{}`", ty.name()),
            line,
            1,
        )),
    }
}

/// True when the block's last statement always returns or diverges
/// (used to accept `fn f() -> i32 { if c { return 1; } else { return 2; } }`,
/// whose block type is `()` even though every path returns).
/// v3.1.0 (§2.4): does a function body contain `&*p` / `&mut *p`
/// (a borrow derived from a raw pointer)? Syntactic scan — the
/// type checker calls it after checking the body, so a safe
/// function returning such a borrow is rejected.
fn body_contains_raw_reborrow(stmts: &[Stmt]) -> bool {
    stmts.iter().any(stmt_contains_raw_reborrow)
}

fn stmt_contains_raw_reborrow(s: &Stmt) -> bool {
    match s {
        Stmt::Let { value, .. } => value
            .as_ref()
            .map(expr_contains_raw_reborrow)
            .unwrap_or(false),
        Stmt::LetTuple { value, .. } => expr_contains_raw_reborrow(value),
        Stmt::Return(e, _) => e
            .as_ref()
            .map(expr_contains_raw_reborrow)
            .unwrap_or(false),
        Stmt::Expr(e, _, _) => expr_contains_raw_reborrow(e),
        Stmt::Assign { target, value, .. } => {
            expr_contains_raw_reborrow(target) || expr_contains_raw_reborrow(value)
        }
        Stmt::Break | Stmt::Continue => false,
    }
}

fn expr_contains_raw_reborrow(e: &Expr) -> bool {
    match e {
        Expr::Unary { op, expr } => {
            if matches!(op, UnOp::Ref | UnOp::RefMut) {
                if let Expr::Unary {
                    op: UnOp::Deref, ..
                } = expr.as_ref()
                {
                    return true;
                }
            }
            expr_contains_raw_reborrow(expr)
        }
        Expr::Binary { left, right, .. } => {
            expr_contains_raw_reborrow(left) || expr_contains_raw_reborrow(right)
        }
        Expr::Call { callee, args } => {
            expr_contains_raw_reborrow(callee)
                || args.iter().any(expr_contains_raw_reborrow)
        }
        Expr::Index { base, index } => {
            expr_contains_raw_reborrow(base) || expr_contains_raw_reborrow(index)
        }
        Expr::Field { base, .. } => expr_contains_raw_reborrow(base),
        Expr::Struct { fields, .. } => fields.iter().any(|(_, v)| expr_contains_raw_reborrow(v)),
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_contains_raw_reborrow(cond)
                || body_contains_raw_reborrow(then_branch)
                || else_branch
                    .as_ref()
                    .map(|b| expr_contains_raw_reborrow(b))
                    .unwrap_or(false)
        }
        Expr::Block(stmts) | Expr::UnsafeBlock(stmts) => body_contains_raw_reborrow(stmts),
        Expr::Loop(body) | Expr::While { body, .. } => body_contains_raw_reborrow(body),
        Expr::For { iter, body, .. } => {
            expr_contains_raw_reborrow(iter) || body_contains_raw_reborrow(body)
        }
        Expr::Match { scrutinee, arms } => {
            expr_contains_raw_reborrow(scrutinee)
                || arms.iter().any(|a| expr_contains_raw_reborrow(&a.body))
        }
        Expr::Array(elems) | Expr::Tuple(elems) => {
            elems.iter().any(expr_contains_raw_reborrow)
        }
        Expr::Cast { expr, .. } | Expr::Try(expr) => expr_contains_raw_reborrow(expr),
        Expr::RawAddr { place, .. } => expr_contains_raw_reborrow(place),
        Expr::Asm { operands, .. } => operands.iter().any(|o| match o {
            AsmOperand::In { expr, .. } => expr_contains_raw_reborrow(expr),
            AsmOperand::Out { place, .. } | AsmOperand::InOut { place, .. } => {
                expr_contains_raw_reborrow(place)
            }
            AsmOperand::Const(e) => expr_contains_raw_reborrow(e),
        }),
        Expr::Range { start, end, .. } => {
            expr_contains_raw_reborrow(start) || expr_contains_raw_reborrow(end)
        }
        _ => false,
    }
}

fn block_always_returns(stmts: &[Stmt]) -> bool {
    match stmts.last() {
        Some(s) => stmt_always_returns(s),
        None => false,
    }
}

fn stmt_always_returns(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Return(..) => true,
        Stmt::Expr(e, _, _) => expr_always_returns(e),
        _ => false,
    }
}

fn expr_always_returns(e: &Expr) -> bool {
    match e {
        Expr::Block(stmts) => block_always_returns(stmts),
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => match else_branch {
            Some(else_e) => {
                block_always_returns(then_branch) && expr_always_returns(else_e)
            }
            None => false,
        },
        // `loop {}` never falls through unless it breaks; Phase 2 is
        // lenient here and treats a trailing `loop` as diverging.
        Expr::Loop(_) => true,
        Expr::Match { arms, .. } => {
            !arms.is_empty() && arms.iter().all(|a| expr_always_returns(&a.body))
        }
        Expr::Call { callee, .. } => {
            matches!(callee.as_ref(), Expr::Ident(n) if n == "panic!")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser;

    fn check_src(src: &str) -> Result<(), TypeError> {
        let prog = parser::parse(src).unwrap();
        check(&prog)
    }

    fn check_file(path: &str) -> Result<(), TypeError> {
        let src = std::fs::read_to_string(path).unwrap();
        check_src(&src)
    }

    fn assert_ok(src: &str) {
        if let Err(e) = check_src(src) {
            panic!("expected program to typecheck, got error: {e}\nsrc:\n{src}");
        }
    }

    fn assert_err(src: &str, needle: &str) {
        match check_src(src) {
            Ok(()) => panic!("expected error containing `{needle}`, but program checked ok\nsrc:\n{src}"),
            Err(e) => assert!(
                e.message.contains(needle),
                "error `{}` did not contain `{needle}`\nsrc:\n{src}",
                e.message
            ),
        }
    }

    // ---------- correct programs ----------

    #[test]
    fn fib_and_hello_typecheck() {
        assert!(check_file("tests/fib.fer").is_ok());
        assert!(check_file("examples/hello.fer").is_ok());
    }

    // B0b: string building and string methods typecheck.
    #[test]
    fn string_concat_and_format_typecheck() {
        assert_ok(
            r#"fn main() {
                let a = String::from("x");
                let b = a + "y" + String::from("z");
                let mut s = String::from("a");
                s.push_str("b");
                s.push('c');
                s += "d";
                s += String::from("e");
                let f = format!("{} {} {}", 1, true, b);
                let t = 42.to_string();
                println!("{} {} {} {}", b, s, f, t);
            }"#,
        );
        assert_ok(
            r#"fn main() {
                let s = String::from(" a b ");
                let v = s.trim().split(" ");
                println!("{} {} {} {}", s.len(), s.is_empty(), s.contains("a"), s.find("b"));
                println!("{} {} {}", s.starts_with(" "), s.ends_with(" "), v.len());
            }"#,
        );
        // `String` compares with `&str` in either order, with
        // both `==` and `!=`.
        assert_ok(
            r#"fn main() {
                let s = String::from("x");
                println!("{} {} {} {}", s == "x", s != "x", "x" == s, "x" != s);
            }"#,
        );
        // `+` on strings is only concatenation; arithmetic on a
        // string is still an error, and so is `push_str` with a
        // non-string argument.
        assert_err(
            "fn main() { let s = String::from(\"x\"); let t = s - \"y\"; }",
            "cannot apply `-`",
        );
        assert_err(
            "fn main() { let mut s = String::from(\"x\"); s.push_str(1); }",
            "push_str",
        );
        assert_err(
            "fn main() { let s = String::from(\"x\"); let f = format!(s); }",
            "first argument to `format!` must be a string literal",
        );
    }

    // B0c (G-10): `HashMap<String, V>` typechecks.
    #[test]
    fn hashmap_typecheck() {
        assert_ok(
            r#"fn main() {
                let mut m: HashMap<String, i32> = HashMap::new();
                m.insert("a", 1);
                m.insert(String::from("b"), 2);
                let n = m.len();
                let has = m.contains("a");
                match m.get("a") {
                    Some(v) => println!("{} {} {}", n, has, v),
                    None => println!("none"),
                }
                println!("{}", m.remove("a"));
                let mut s: HashMap<String, String> = HashMap::new();
                s.insert("k", String::from("v"));
                let mut b: HashMap<String, bool> = HashMap::new();
                b.insert("t", true);
            }"#,
        );
        // `HashMap::new()` without an annotation defaults to
        // `HashMap<String, i32>`.
        assert_ok(
            "fn main() { let mut m = HashMap::new(); m.insert(\"a\", 1); }",
        );
        assert_err(
            "fn main() { let m: HashMap<i32, i32> = HashMap::new(); }",
            "keys must be `String`",
        );
        assert_err(
            "fn main() { let m: HashMap<String, Vec<i32>> = HashMap::new(); }",
            "values must be",
        );
        assert_err(
            "fn main() { let mut m: HashMap<String, i32> = HashMap::new(); m.insert(\"a\", true); }",
            "wrong type",
        );
        assert_err(
            "fn main() { let mut m: HashMap<String, i32> = HashMap::new(); m.insert(1, 2); }",
            "expects `&str` or `String`",
        );
        assert_err(
            "fn main() { let m: HashMap<String, i32> = HashMap::new(); m.insert(\"a\", 1); }",
            "not declared as mutable",
        );
        assert_err(
            "fn main() { let m: HashMap<String, i32> = HashMap::new(); println!(\"{}\", m.get(1)); }",
            "expects `&str` or `String`",
        );
    }

    // B0b: file writing typechecks.
    #[test]
    fn fs_write_typecheck() {
        assert_ok(
            r#"fn save(p: &str) -> Result<(), String> {
                std::fs::write(p, "hi")?;
                let b: Vec<u8> = vec![1, 2];
                std::fs::write_bytes(p, &b)?;
                std::fs::set_executable(p)?;
                return Ok(());
            }
            fn main() {
                match save("x") {
                    Ok(()) => {},
                    Err(e) => println!("{}", e),
                }
            }"#,
        );
        assert_err(
            "fn main() { std::fs::write(\"x\", 1); }",
            "expects `&str` or `String`",
        );
        assert_err(
            "fn main() { std::fs::write_bytes(\"x\", vec![\"a\"]); }",
            "expects `Vec<u8>`",
        );
    }

    // v2.0 port (P0): the three new std functions typecheck.
    #[test]
    fn fs_dirs_typecheck() {
        assert_ok(
            r#"fn main() {
                match std::fs::create_dir_all("a/b") {
                    Ok(()) => {},
                    Err(e) => println!("{}", e),
                }
                match std::fs::read_dir(".") {
                    Ok(names) => println!("{}", names.len()),
                    Err(e) => println!("{}", e),
                }
                match std::env::current_dir() {
                    Ok(d) => println!("{}", d),
                    Err(e) => println!("{}", e),
                }
            }"#,
        );
        assert_err(
            "fn main() { std::fs::create_dir_all(\"a\", \"b\"); }",
            "`std::fs::create_dir_all` takes 1 argument, got 2",
        );
        assert_err(
            "fn main() { std::fs::create_dir_all(1); }",
            "`std::fs::create_dir_all` expects `&str`, found `i32`",
        );
        assert_err(
            "fn main() { std::fs::read_dir(1); }",
            "`std::fs::read_dir` expects `&str`, found `i32`",
        );
        assert_err(
            "fn main() { std::env::current_dir(1); }",
            "`std::env::current_dir` takes 0 arguments, got 1",
        );
    }

    // LSP port (P0): the two new stdin std functions typecheck.
    #[test]
    fn stdin_typecheck() {
        assert_ok(
            r#"fn main() {
                match std::io::read_stdin_line() {
                    Ok(l) => println!("{}", l),
                    Err(e) => println!("{}", e),
                }
                match std::io::read_stdin_bytes(4) {
                    Ok(s) => println!("{}", s),
                    Err(e) => println!("{}", e),
                }
            }"#,
        );
        assert_err(
            "fn main() { std::io::read_stdin_line(1); }",
            "`std::io::read_stdin_line` takes 0 arguments, got 1",
        );
        assert_err(
            "fn main() { std::io::read_stdin_bytes(); }",
            "`std::io::read_stdin_bytes` takes 1 argument, got 0",
        );
        assert_err(
            "fn main() { std::io::read_stdin_bytes(\"x\"); }",
            "`std::io::read_stdin_bytes` expects `i32`, found `&str`",
        );
    }

    #[test]
    fn spec_section_3_example() {
        assert_ok(
            r#"
fn main() {
    let s = String::from("hello");
    let t = s;
    println!("{}", t);
    let mut x = 5;
    let y = &mut x;
    *y += 1;
    println!("{}", x);
}

fn fib(n: i32) -> i32 {
    if n <= 1 {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}

struct Point {
    x: i32,
    y: i32,
}

enum Shape {
    Circle(f64),
    Rect(Point, Point),
}
"#,
        );
    }

    #[test]
    fn spec_section_5_2_borrows_typecheck() {
        // Borrow conflicts are the Phase 4 borrow checker's job; Phase 2
        // only checks the types, so this must pass here.
        assert_ok(
            r#"
fn main() {
    let mut x = 5;
    let r1 = &x;
    let r2 = &x;
    println!("{} {}", *r1, *r2);
    let m = &mut x;
    *m += 1;
}
"#,
        );
    }

    #[test]
    fn spec_section_6_result_and_match() {
        // Phase 7: `?` needs an enclosing function returning a
        // compatible `Result`/`Option`, so the `?` lives in a
        // helper returning `Result<(), String>` and `main` handles
        // the `Result` with `match` (SPEC §6).
        assert_ok(
            r#"
fn read_num(s: &str) -> Result<i32, String> {
    if s == "" {
        return Err(String::from("empty"));
    }
    return Ok(42);
}

fn run() -> Result<(), String> {
    let n = read_num("42")?;
    match n {
        0 => println!("zero"),
        _ => println!("got {}", n),
    }
    return Ok(());
}

fn main() {
    match run() {
        Ok(()) => {},
        Err(e) => println!("error: {}", e),
    }
}
"#,
        );
    }

    #[test]
    fn assign_forms_typecheck() {
        assert_ok(
            r#"
struct P { x: i32, y: i32 }
fn main() {
    let mut x = 5;
    let mut y = &mut x;
    let mut a = [1, 2, 3];
    let mut p = P { x: 0, y: 0 };
    x = 1;
    x += 1;
    x -= 1;
    x *= 2;
    x /= 2;
    x %= 2;
    *y = 1;
    *y += 1;
    a[0] = 5;
    p.x = 3;
}
"#,
        );
    }

    #[test]
    fn let_inference_and_casts() {
        assert_ok(
            r#"
fn main() {
    let a = 5;
    let b: i64 = 5;
    let c = 5u64;
    let d = 5i32;
    let e = 2.5;
    let f: f32 = 2.5;
    let g = a as i64;
    let h = 'x' as i32;
    let i = b as f64;
    let s = String::from("hi");
    let v = vec![1, 2, 3];
    let w: Vec<i32> = vec![];
    let t = (1, true, "s");
    let u = t.0;
    let arr = [1u8, 2u8];
    let n = arr[0];
}
"#,
        );
    }

    #[test]
    fn vec_and_slice_typecheck() {
        assert_ok(
            r#"
fn sum(s: &[i32]) -> i32 {
    let mut total = 0;
    for x in s { total += x; }
    return total;
}
fn main() {
    let mut v = Vec::new();
    v.push(1);
    v.push(2);
    let w = vec![10, 20];
    let u = vec![true, false];
    let s = &v;
    let t = &v[0..1];
    let a = [1, 2, 3];
    let b = &a;
    let c = &a[1..3];
    println!("{}", sum(&v));
    println!("{}", sum(s));
    println!("{}", v.len());
    println!("{}", v[0]);
    println!("{}", s.len());
    println!("{}", t[0]);
    println!("{}", b[2]);
    println!("{}", c[1]);
    let mut total = 0;
    for x in &v { total += x; }
    for y in v { total += y; }
    for z in w { total += z; }
}
"#,
        );
    }

    #[test]
    fn vec_type_errors() {
        // `push` needs a mutable Vec and an element of the right type.
        assert_err(
            "fn main() { let v = vec![1]; v.push(2); }",
            "not declared as mutable",
        );
        assert_err(
            "fn main() { let mut v = vec![1]; v.push(true); }",
            "expected `i32`, found `bool`",
        );
        // Assigning through a shared slice is forbidden, even when
        // the binding itself is `mut`.
        assert_err(
            "fn main() { let v = vec![1]; let mut s = &v; s[0] = 2; }",
            "cannot assign through an immutable reference",
        );
        // A bare slice `v[a..b]` is not a `&[T]` value on its own.
        assert_err(
            "fn main() { let v = vec![1, 2]; let s: &[i32] = v[0..1]; }",
            "mismatched types",
        );
    }

    #[test]
    fn if_as_expression_and_loops() {
        assert_ok(
            r#"
fn max(a: i32, b: i32) -> i32 {
    if a > b { a } else { b }
}
fn main() {
    let x = max(1, 2);
    let y = if x > 1 { 10 } else { 20 };
    let mut i = 0;
    while i < 10 {
        i += 1;
        if i == 5 { continue; }
        if i == 9 { break; }
    }
    for j in 0..10 {
        let _k = j;
    }
    for v in vec![1, 2] {
        let _w = v;
    }
    loop {
        break;
    }
}
"#,
        );
    }

    #[test]
    fn struct_enum_option_match() {
        assert_ok(
            r#"
struct Point { x: i32, y: i32 }
enum Shape { Circle(f64), Rect(Point, Point) }
fn area(s: Shape) -> f64 {
    match s {
        Shape::Circle(r) => r * 2.0,
        Shape::Rect(a, b) => 0.0,
    }
}
fn main() {
    let p = Point { x: 1, y: 2 };
    let q = p.x + p.y;
    let s: Option<i32> = Some(3);
    let n: Option<i32> = None;
    match s {
        Some(v) => println!("{}", v),
        None => println!("none"),
    }
    let _m = n;
    let _a = area(Shape::Circle(1.0));
    let _b = q;
}
"#,
        );
    }

    #[test]
    fn match_exhaustiveness() {
        // Exhaustive: bool, Option, Result, user enum, wildcard.
        assert_ok(
            r#"
fn f(b: bool) -> i32 {
    match b { true => 1, false => 2 }
}
fn g(o: Option<i32>) -> i32 {
    match o { Some(v) => v, None => 0 }
}
fn h(r: Result<i32, String>) -> i32 {
    match r { Ok(v) => v, Err(_) => -1 }
}
enum Shape { Circle(f64), Rect(i32, i32) }
fn a(s: Shape) -> i32 {
    match s { Shape::Circle(_) => 1, Shape::Rect(_, _) => 2 }
}
fn m(n: i32) -> i32 {
    match n { 0 => 0, _ => 1 }
}
fn main() {
    let _x = f(true) + g(None) + h(Ok(1)) + a(Shape::Circle(1.0)) + m(3);
}
"#,
        );
        // Missing an arm is a located error naming the gap.
        assert_err(
            "fn main() { let o: Option<i32> = Some(1); match o { Some(v) => println!(\"{}\", v), } }",
            "non-exhaustive match on `Option<T>`: missing `None`",
        );
        assert_err(
            "fn main() { let r: Result<i32, String> = Ok(1); match r { Ok(v) => println!(\"{}\", v), } }",
            "non-exhaustive match on `Result<T, E>`: missing `Err(_)`",
        );
        assert_err(
            "fn main() { match true { true => println!(\"t\"), } }",
            "non-exhaustive match on `bool`: missing `false`",
        );
        assert_err(
            "fn main() { match 1 { 0 => println!(\"z\"), } }",
            "non-exhaustive match on an integer: add a `_` arm",
        );
        assert_err(
            "enum Shape { Circle(f64), Rect(i32, i32) }\nfn a(s: Shape) -> i32 { match s { Shape::Circle(_) => 1, } }\nfn main() {}",
            "non-exhaustive match on `Shape`: missing variant(s) `Rect`",
        );
        // `Some(0)` does not cover all of `Some`.
        assert_err(
            "fn main() { let o: Option<i32> = Some(1); match o { Some(0) => println!(\"z\"), None => println!(\"n\"), } }",
            "non-exhaustive match on `Option<T>`: missing `Some(_)`",
        );
    }

    #[test]
    fn try_operator_needs_compatible_return() {
        // `?` in a function returning `()` is an error.
        assert_err(
            "fn read_num(s: &str) -> Result<i32, String> { return Ok(42); }\nfn main() { let n = read_num(\"42\")?; }",
            "cannot use `?` on `Result<T, E>` in a function returning `()`",
        );
        // The error types must match.
        assert_err(
            "fn f() -> Result<i32, i32> { let r: Result<i32, String> = Err(String::from(\"e\")); let x = r?; return Ok(x); }\nfn main() {}",
            "the error types must match",
        );
        // `?` on `Option` needs an `Option` return.
        assert_err(
            "fn f() -> Result<i32, String> { let o: Option<i32> = Some(1); let x = o?; return Ok(x); }\nfn main() {}",
            "cannot use `?` on `Option<T>` in a function returning `Result<i32, String>`",
        );
        // Compatible returns are fine, for both `Option` and `Result`.
        assert_ok(
            r#"
fn f() -> Result<i32, String> {
    let r: Result<i32, String> = Err(String::from("e"));
    let x = r?;
    return Ok(x);
}
fn g() -> Option<i32> {
    let o: Option<i32> = Some(3);
    let x = o?;
    return Some(x);
}
fn main() {}
"#,
        );
    }

    #[test]
    fn stdlib_signatures_typecheck() {
        assert_ok(
            r#"
fn run() -> Result<(), String> {
    let args = std::env::args();
    let n = args.len();
    let path = &args[1];
    let content = std::fs::read_to_string(path)?;
    let m = content.len();
    let _x = n + m;
    return Ok(());
}
fn main() {
    match run() {
        Ok(()) => {},
        Err(e) => println!("error: {}", e),
    }
}
"#,
        );
        assert_err(
            "fn main() { let args = std::env::args(1); }",
            "`std::env::args` takes 0 arguments",
        );
        assert_err(
            "fn main() { let s = String::from(\"x\"); let _r = std::fs::read_to_string(s); }",
            "`std::fs::read_to_string` expects `&str`, found `String`",
        );
    }

    #[test]
    fn string_index_typechecks() {
        assert_ok(
            r#"
fn main() {
    let s = String::from("hi\n");
    let c = s[0];
    let is_nl = s[2] == '\n';
    let _x = c;
    let _y = is_nl;
}
"#,
        );
        // A string byte cannot be assigned to.
        assert_err(
            "fn main() { let mut s = String::from(\"hi\"); s[0] = 'x'; }",
            "cannot assign to a byte of a `String`",
        );
    }

    #[test]
    fn if_else_returning_from_all_branches() {
        assert_ok(
            r#"
fn f(c: bool) -> i32 {
    if c {
        return 1;
    } else {
        return 2;
    }
}
fn main() {
    let _x = f(true);
}
"#,
        );
    }

    // ---------- incorrect programs ----------

    #[test]
    fn type_mismatch_let() {
        assert_err(
            "fn main() { let x: i32 = \"hi\"; }",
            "mismatched types in `let x`: expected `i32`, found `&str`",
        );
        assert_err(
            "fn main() { let x: i32 = 5u64; }",
            "mismatched types in `let x`: expected `i32`, found `u64`",
        );
    }

    #[test]
    fn int_plus_bool() {
        assert_err("fn main() { let x = 1 + true; }", "cannot apply `+`");
    }

    #[test]
    fn if_condition_must_be_bool() {
        assert_err("fn main() { if 1 {} }", "`if` condition must be `bool`");
        assert_err(
            "fn main() { while 1 {} }",
            "`while` condition must be `bool`",
        );
    }

    #[test]
    fn unknown_variable_and_function() {
        assert_err("fn main() { let x = y; }", "unknown variable `y`");
        assert_err("fn main() { nosuchfn(1); }", "unknown function `nosuchfn`");
        assert_err(
            "fn main() { let x: Nope = 1; }",
            "unknown type `Nope`",
        );
    }

    #[test]
    fn wrong_arg_count_and_type() {
        assert_err(
            "fn f(a: i32, b: i32) -> i32 { a + b }\nfn main() { let x = f(1); }",
            "function `f` takes 2 argument(s), got 1",
        );
        assert_err(
            "fn f(a: i32) -> i32 { a }\nfn main() { let x = f(\"s\"); }",
            "argument to `f` has wrong type: expected `i32`, found `&str`",
        );
    }

    #[test]
    fn assign_to_immutable() {
        assert_err(
            "fn main() { let x = 5; x = 6; }",
            "cannot assign to immutable variable `x`",
        );
        assert_err(
            "fn main() { let x = 5; x += 1; }",
            "cannot assign to immutable variable `x`",
        );
        assert_err(
            "fn main() { let x = 5; let r = &x; *r = 6; }",
            "cannot assign through an immutable reference",
        );
    }

    #[test]
    fn assign_through_ref_field_v11() {
        // v1.1: assigning to a field through a shared `&T` is an
        // error (the old `check_assignable` only looked at the
        // binding's mutability, so `let mut r = &p; r.x = 2;`
        // wrongly passed). Assigning through a `&mut T` is fine —
        // that is what `&mut self` methods do.
        assert_err(
            "struct P { x: i32 }\nfn main() { let p = P { x: 1 }; let mut r = &p; r.x = 2; }",
            "cannot assign through an immutable reference",
        );
        assert_ok(
            "struct P { x: i32 }\nimpl P { fn set_x(&mut self, v: i32) { self.x = v; } }\nfn main() { let mut p = P { x: 1 }; p.set_x(2); println!(\"{}\", p.x); }",
        );
    }

    #[test]
    fn diverging_if_does_not_constrain_else_v11() {
        // v1.1 regression (found by the clean bootstrap): an `if`
        // whose then-branch diverges (`return`) must not pass
        // `Never` as the else branch's expected type — a bare `if`
        // without `else` (or a `match`) in the else branch is `()`,
        // not an error.
        assert_ok(
            r#"fn f(x: i32) -> i32 {
                if x == 0 {
                    return 0;
                } else if x == 1 {
                    println!("one");
                } else {
                    println!("other");
                }
                return x;
            }
            fn main() { println!("{}", f(1)); }"#,
        );
        assert_ok(
            r#"fn f(x: i32) -> i32 {
                if x == 0 {
                    return 0;
                } else {
                    match x {
                        1 => println!("one"),
                        _ => println!("other"),
                    }
                }
                return x;
            }
            fn main() { println!("{}", f(2)); }"#,
        );
        // The value form still works: a diverging then-branch and
        // a valued else branch give the else branch's type.
        assert_ok(
            "fn f(x: i32) -> i32 { let y = if x == 0 { return 0; } else { 5 }; return y; }\nfn main() { println!(\"{}\", f(1)); }",
        );
    }

    #[test]
    fn float_mod_assign_is_error_v11() {
        // v1.1: `%` / `%=` are not defined for floats (binary `%`
        // is rejected in `infer_binary`; `%=` here).
        assert_err(
            "fn main() { let mut x = 1.5; x %= 2.0; }",
            "cannot apply `%=` to values of type `f64`",
        );
        assert_err("fn main() { let x = 1.5 % 2.0; }", "cannot apply `%`");
    }

    #[test]
    fn nonexistent_field_and_bad_index_and_deref() {
        assert_err(
            "struct P { x: i32 }\nfn main() { let p = P { x: 1 }; let y = p.z; }",
            "struct `P` has no field `z`",
        );
        assert_err(
            "fn main() { let x = 5; let y = x[0]; }",
            "cannot index a value of type `i32`",
        );
        assert_err(
            "fn main() { let x = 5; let y = *x; }",
            "cannot dereference a value of type `i32`",
        );
    }

    #[test]
    fn return_type_mismatch() {
        assert_err(
            "fn f() -> i32 { return \"s\"; }\nfn main() {}",
            "return type mismatch: expected `i32`, found `&str`",
        );
        assert_err(
            "fn f() -> i32 { }\nfn main() {}",
            "function `f` must return `i32`",
        );
    }

    #[test]
    fn if_else_branch_mismatch() {
        assert_err(
            "fn main() { let x = if true { 1 } else { \"s\" }; }",
            "`if` and `else` branches have different types",
        );
    }

    #[test]
    fn duplicate_definitions_and_struct_ref() {
        assert_err(
            "fn f() {}\nfn f() {}",
            "duplicate definition of `f`",
        );
        assert_err(
            "struct Foo { r: &i32 }\nfn main() {}",
            "cannot hold a reference in field `r`",
        );
        assert_err(
            "fn f(a: i32, a: i32) {}\nfn main() {}",
            "duplicate parameter `a`",
        );
    }

    #[test]
    fn bad_cast_and_bad_format_string() {
        assert_err(
            "fn main() { let x = \"hi\" as i32; }",
            "cannot cast `&str` as `i32`",
        );
        assert_err(
            "fn main() { let s = String::from(\"x\"); println!(s); }",
            "first argument to `println!` must be a string literal",
        );
        assert_err(
            "fn main() { let x = 1; let y = x?; }",
            "cannot use `?` on a value of type `i32`",
        );
    }

    #[test]
    fn break_outside_loop_and_unknown_macro() {
        assert_err("fn main() { break; }", "`break` outside of a loop");
        assert_err("fn main() { foo!(1); }", "unknown macro `foo!`");
    }

    #[test]
    fn literal_out_of_range_and_unknown_suffix() {
        assert_err(
            "fn main() { let x: u8 = 300; }",
            "out of range for `u8`",
        );
        assert_err("fn main() { let x = 5u33; }", "unknown integer suffix `u33`");
    }

    #[test]
    fn fixture_type_error_files() {
        for (path, needle) in [
            ("tests/type_errors/mismatch.fer", "mismatched types"),
            ("tests/type_errors/unknown_var.fer", "unknown variable"),
            ("tests/type_errors/assign_immutable.fer", "immutable variable"),
        ] {
            match check_file(path) {
                Ok(()) => panic!("{path} should fail to typecheck"),
                Err(e) => assert!(
                    e.message.contains(needle),
                    "{path}: error `{}` did not contain `{needle}`",
                    e.message
                ),
            }
        }
    }

    #[test]
    fn fixture_valid_files() {
        assert!(check_file("tests/assign.fer").is_ok());
        assert!(check_file("tests/structs.fer").is_ok());
    }
}
