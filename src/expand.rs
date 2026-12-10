// Ferra expansion pass — Phase 8.
//
// Runs on the parsed program before typechecking (and again,
// idempotently, inside `typecheck::check_with_info` and `ir::lower`
// so direct callers of those passes get the same behaviour):
//
// - Inherent `impl` blocks on supported types are desugared into
//   free functions: `impl i32 { fn double(self) -> i32 { ... } }`
//   becomes a function named `__method_i32_double` taking the
//   receiver as its first parameter, and every call `x.double(args)`
//   is rewritten to `__method_i32_double(x, args)`. Method names
//   must be unique across all `impl` blocks in v1.0, so no receiver
//   type is needed to resolve a call — the rewrite is purely
//   syntactic and therefore cannot mis-resolve.
// - `impl Trait for Type` (v1.1, real traits) is desugared into
//   free functions named `__trait_{Trait}_{mangle}_{method}` (see
//   `ast::trait_method_fn_name`) and recorded in
//   `Program::trait_impls`, so the type checker, borrow checker and
//   IR can resolve trait method calls by receiver type. The impl
//   must provide every method of the trait with a matching
//   signature (after `Self` substitution), and no extra methods.
//   Trait method calls are NOT rewritten here — the receiver type
//   decides which trait's method a call resolves to, so they stay
//   as field calls until typechecking.
// - `trait` declarations are kept in the program since v1.1: the
//   type checker registers their method signatures.
// - A method name may not be both an inherent method and a trait
//   method (the syntactic rewrite of inherent calls is keyed by
//   name alone, so a shared name would mis-resolve trait calls),
//   nor a builtin method name (`.len()`, `.push()`, ... — builtins
//   resolve before any trait lookup).
// - `impl` blocks on structs/enums are supported since v1.1 (B0a
//   values pass by pointer / heap pointer); a generic `impl`
//   (`impl Pair<T>`) and `impl` on any other unsupported type are
//   rejected with a clear error instead of silently miscompiling.
// - Generic methods (`fn m<T>(&self, x: T) -> T`) are supported
//   since v1.1: the method's type parameters pass through to the
//   generated free function, which monomorphizes like any generic
//   free function.

use crate::ast::*;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq)]
pub struct ExpandError {
    pub message: String,
    pub line: usize,
    pub col: usize,
}

fn err<T>(message: String, line: usize) -> Result<T, ExpandError> {
    Err(ExpandError {
        message,
        line,
        col: 1,
    })
}

/// Expand `impl`/`trait` items away. Idempotent: a program with no
/// `impl` items and no method calls left is returned unchanged
/// (trait declarations are kept, and `Program::trait_impls` is
/// carried over).
pub fn expand_program(prog: &Program) -> Result<Program, ExpandError> {
    let mut struct_names: HashSet<&str> = HashSet::new();
    let mut enum_names: HashSet<&str> = HashSet::new();
    let mut fn_names: HashSet<&str> = HashSet::new();
    for item in &prog.items {
        match item {
            Item::Struct(s) => {
                struct_names.insert(&s.name);
            }
            Item::Enum(e) => {
                enum_names.insert(&e.name);
            }
            Item::Fn(f) => {
                fn_names.insert(&f.name);
            }
            _ => {}
        }
    }

    // Trait declarations, by name — needed to validate `impl
    // Trait for Type` (the trait must exist, and the impl must
    // match its signatures). A trait method's first parameter must
    // be a `self` form (`self` / `&self` / `&mut self`, parsed as
    // the `__Self` placeholder); a trait method without `self`
    // (an associated function) has no call syntax in v1.1 and is
    // rejected here, as are duplicate method names in one trait.
    let mut trait_decls: HashMap<&str, &Vec<TraitMethod>> = HashMap::new();
    for item in &prog.items {
        if let Item::Trait { name, methods, line } = item {
            for m in methods {
                match m.params.first() {
                    Some(p) if self_kind_of(&p.ty).is_some() => {}
                    _ => {
                        return err(
                            format!(
                                "trait method `{}` of trait `{name}` must take `self`, `&self` or `&mut self` as its first parameter",
                                m.name
                            ),
                            *line,
                        );
                    }
                }
                if crate::traits::is_builtin_method_name(&m.name) {
                    return err(
                        format!(
                            "trait method `{}` of trait `{name}` has the same name as a builtin method (`.{}()`); rename it",
                            m.name, m.name
                        ),
                        *line,
                    );
                }
            }
            let mut seen: HashSet<&str> = HashSet::new();
            for m in methods {
                if !seen.insert(m.name.as_str()) {
                    return err(
                        format!(
                            "duplicate method `{}` in trait `{name}`",
                            m.name
                        ),
                        *line,
                    );
                }
            }
            trait_decls.insert(name.as_str(), methods);
        }
    }

    // method name -> (generated free-function name, receiver kind).
    let mut methods: HashMap<String, (String, SelfKind)> = HashMap::new();
    // Trait method names, for the collision check against inherent
    // methods (a name may not be both — the syntactic rewrite of
    // inherent calls is keyed by name alone).
    let mut trait_method_names: HashSet<String> = HashSet::new();
    let mut method_fns: Vec<FnItem> = Vec::new();
    let mut items: Vec<Item> = Vec::new();
    // Trait implementations recorded by earlier expansions are
    // carried over (idempotency); new ones are appended below.
    let mut trait_impls: Vec<TraitImpl> = prog.trait_impls.clone();
    for item in &prog.items {
        match item {
            Item::Impl {
                target,
                trait_name,
                methods: impl_methods,
                line,
            } => {
                if let Some(t) = trait_name {
                    // v1.1 (real traits): `impl Trait for Type`.
                    let Some(trait_methods) = trait_decls.get(t.as_str()) else {
                        return err(
                            format!(
                                "unknown trait `{t}` in `impl {t} for {}`; the trait must be declared before it is implemented",
                                type_to_string(target)
                            ),
                            *line,
                        );
                    };
                    check_impl_target(target, &struct_names, &enum_names)
                        .map_err(|m| ExpandError {
                            message: m,
                            line: *line,
                            col: 1,
                        })?;
                    if trait_impls.iter().any(|imp| {
                        imp.trait_name == *t && imp.target == *target
                    }) {
                        return err(
                            format!(
                                "trait `{t}` is already implemented for `{}`",
                                type_to_string(target)
                            ),
                            *line,
                        );
                    }
                    // v1.1 limitation: codegen erases the
                    // distinction between integer widths (all are
                    // one 64-bit slot) and between `f32`/`f64`
                    // (one float slot), so trait calls are resolved
                    // in the later passes by machine type. Two impls
                    // of the same trait for types sharing a machine
                    // representation (e.g. `i32` and `i64`, or
                    // `f32` and `f64`) would be indistinguishable
                    // there — reject them here with a clear error
                    // instead of mis-resolving a call.
                    if let Some(other) = trait_impls.iter().find(|imp| {
                        imp.trait_name == *t
                            && ir_key(&imp.target) == ir_key(target)
                            && imp.target != *target
                    }) {
                        return err(
                            format!(
                                "trait `{t}` is implemented for both `{}` and `{}`, but they share one machine representation in v1.1 (all integers are one 64-bit slot, `f32`/`f64` share the float slot); implement the trait for only one of them",
                                type_to_string(&other.target),
                                type_to_string(target)
                            ),
                            *line,
                        );
                    }
                    // Every trait method must be implemented, with
                    // a matching signature (after `Self`
                    // substitution); no extra methods are allowed.
                    for tm in trait_methods.iter() {
                        if !impl_methods.iter().any(|m| m.name == tm.name) {
                            return err(
                                format!(
                                    "impl of trait `{t}` for `{}` does not implement method `{}`",
                                    type_to_string(target),
                                    tm.name
                                ),
                                *line,
                            );
                        }
                    }
                    for m in impl_methods {
                        let Some(tm) =
                            trait_methods.iter().find(|tm| tm.name == m.name)
                        else {
                            return err(
                                format!(
                                    "method `{}` in `impl {t} for {}` is not a method of trait `{t}`",
                                    m.name,
                                    type_to_string(target)
                                ),
                                *line,
                            );
                        };
                        if methods.contains_key(&m.name) {
                            return err(
                                format!(
                                    "method `{}` is defined both as an inherent method and as a method of trait `{t}`; a method name may not be both (inherent calls are rewritten by name alone)",
                                    m.name
                                ),
                                m.line,
                            );
                        }
                        // The `self` parameter and the signature
                        // must match the trait's (after `Self`
                        // substitution). A generic method in a trait
                        // impl keeps its own type parameters (they
                        // pass through to the generated free fn,
                        // like an inherent generic method).
                        let Some(self_param) = m.params.first() else {
                            return err(
                                format!(
                                    "method `{}` in `impl {t} for {}` has no `self` parameter; trait methods must take `self`, `&self` or `&mut self`",
                                    m.name,
                                    type_to_string(target)
                                ),
                                m.line,
                            );
                        };
                        if self_param.name != "self" {
                            return err(
                                format!(
                                    "method `{}` in `impl {t} for {}` has no `self` parameter; trait methods must take `self`, `&self` or `&mut self`",
                                    m.name,
                                    type_to_string(target)
                                ),
                                m.line,
                            );
                        }
                        let expected_params: Vec<Type> = tm
                            .params
                            .iter()
                            .map(|p| subst_self_ty(&p.ty, target))
                            .collect();
                        let expected_ret =
                            tm.ret.as_ref().map(|t| subst_self_ty(t, target));
                        // The impl may itself write `Self`, so
                        // substitute on this side too before
                        // comparing.
                        let actual_params: Vec<Type> = m
                            .params
                            .iter()
                            .map(|p| subst_self_ty(&p.ty, target))
                            .collect();
                        let actual_ret = m
                            .ret
                            .as_ref()
                            .map(|t| subst_self_ty(t, target));
                        if expected_params != actual_params
                            || expected_ret != actual_ret
                        {
                            let fmt_sig = |params: &[Type], ret: &Option<Type>| {
                                let ps: Vec<String> = params
                                    .iter()
                                    .map(type_to_string)
                                    .collect();
                                let r = match ret {
                                    Some(t) => type_to_string(t),
                                    None => "()".to_string(),
                                };
                                format!("({}) -> {r}", ps.join(", "))
                            };
                            return err(
                                format!(
                                    "method `{}` in `impl {t} for {}` does not match trait `{t}`'s signature: expected {}, found {}",
                                    m.name,
                                    type_to_string(target),
                                    fmt_sig(&expected_params, &expected_ret),
                                    fmt_sig(&actual_params, &actual_ret),
                                ),
                                m.line,
                            );
                        }
                        let mangled =
                            trait_method_fn_name(t, target, &m.name);
                        if fn_names.contains(mangled.as_str()) {
                            return err(
                                format!(
                                    "method `{}` on `{}` conflicts with an existing function named `{mangled}`; rename one of them",
                                    m.name,
                                    type_to_string(target)
                                ),
                                m.line,
                            );
                        }
                        trait_method_names.insert(m.name.clone());
                        // The generated free fn carries the impl's
                        // signature with `Self` replaced by the
                        // target type (a raw `Self` would be an
                        // unknown type to the later passes).
                        method_fns.push(FnItem {
                            is_unsafe: m.is_unsafe,
                            name: mangled,
                            type_params: m.type_params.clone(),
                            params: m
                                .params
                                .iter()
                                .map(|p| Param {
                                    name: p.name.clone(),
                                    ty: subst_self_ty(&p.ty, target),
                                })
                                .collect(),
                            ret: m
                                .ret
                                .as_ref()
                                .map(|t| subst_self_ty(t, target)),
                            body: m.body.clone(),
                            line: m.line,
                            col: m.col,
                        });
                    }
                    trait_impls.push(TraitImpl {
                        trait_name: t.clone(),
                        target: target.clone(),
                        methods: trait_methods
                            .iter()
                            .map(|m| m.name.clone())
                            .collect(),
                    });
                    continue;
                }
                check_impl_target(target, &struct_names, &enum_names)
                    .map_err(|m| ExpandError {
                        message: m,
                        line: *line,
                        col: 1,
                    })?;
                for m in impl_methods {
                    // v1.1: generic methods are supported — the
                    // method's own type parameters are passed
                    // through to the generated free function, which
                    // is then monomorphized like any generic free
                    // function (the receiver is the first parameter
                    // and is concrete; `T` is inferred from the
                    // other arguments).
                    let Some(self_param) = m.params.first() else {
                        return err(
                            format!(
                                "method `{}` in `impl {}` has no `self` parameter; v1.0 methods must take `self`, `&self` or `&mut self`",
                                m.name,
                                type_to_string(target)
                            ),
                            m.line,
                        );
                    };
                    if self_param.name != "self" {
                        return err(
                            format!(
                                "method `{}` in `impl {}` has no `self` parameter; v1.0 methods must take `self`, `&self` or `&mut self`",
                                m.name,
                                type_to_string(target)
                            ),
                            m.line,
                        );
                    }
                    let allowed_self = [
                        target.clone(),
                        Type::Ref {
                            mutable: false,
                            inner: Box::new(target.clone()),
                        },
                        Type::Ref {
                            mutable: true,
                            inner: Box::new(target.clone()),
                        },
                    ];
                    if !allowed_self.contains(&self_param.ty) {
                        return err(
                            format!(
                                "method `{}` declares `self` with type `{}`, but `self` in `impl {}` must be `{}`, `&{}` or `&mut {}`",
                                m.name,
                                type_to_string(&self_param.ty),
                                type_to_string(target),
                                type_to_string(target),
                                type_to_string(target),
                                type_to_string(target),
                            ),
                            m.line,
                        );
                    }
                    if methods.contains_key(&m.name) {
                        return err(
                            format!(
                                "method `{}` is defined in more than one `impl` block; v1.0 requires method names to be unique across all `impl` blocks",
                                m.name
                            ),
                            m.line,
                        );
                    }
                    if trait_method_names.contains(&m.name) {
                        return err(
                            format!(
                                "method `{}` is defined both as an inherent method and as a method of a trait; a method name may not be both (inherent calls are rewritten by name alone)",
                                m.name
                            ),
                            m.line,
                        );
                    }
                    let mangled = method_fn_name(target, &m.name);
                    if fn_names.contains(mangled.as_str()) {
                        return err(
                            format!(
                                "method `{}` on `{}` conflicts with an existing function named `{mangled}`; rename one of them",
                                m.name,
                                type_to_string(target)
                            ),
                            m.line,
                        );
                    }
                    // How a call site must pass the receiver: by
                    // value, borrowed, or mutably borrowed — Rust's
                    // autoref, done syntactically here.
                    let kind = match &self_param.ty {
                        Type::Ref { mutable, .. } if *mutable => SelfKind::RefMut,
                        Type::Ref { .. } => SelfKind::Ref,
                        _ => SelfKind::ByValue,
                    };
                    methods.insert(m.name.clone(), (mangled.clone(), kind));
                    method_fns.push(FnItem {
                        is_unsafe: m.is_unsafe,
                        name: mangled,
                        type_params: m.type_params.clone(),
                        params: m.params.clone(),
                        ret: m.ret.clone(),
                        body: m.body.clone(),
                        line: m.line,
                        col: m.col,
                    });
                }
            }
            // v1.1: trait declarations are kept — the type checker
            // registers their method signatures, and trait method
            // calls resolve against them.
            Item::Trait { .. } => items.push(item.clone()),
            other => items.push(other.clone()),
        }
    }

    // Rewrite method calls in every function body, including the
    // generated method functions themselves (a method may call
    // another method). `.len()` / `.push()` are builtins, not
    // methods, and are left alone; an unknown method name is also
    // left alone so the type checker reports it.
    for item in items.iter_mut() {
        if let Item::Fn(f) = item {
            rewrite_stmts(&mut f.body, &methods);
        }
    }
    for f in method_fns.iter_mut() {
        rewrite_stmts(&mut f.body, &methods);
    }
    for f in method_fns {
        items.push(Item::Fn(f));
    }

    // v1.1 (floats): inject the float prelude (idempotently) — the
    // `__ferra_f64_to_string` printer that `println!` / `format!` /
    // `.to_string()` on floats call. It is appended AFTER the
    // method rewrite, so its own calls (`.push()`, `.push_str()`,
    // `.to_string()` — all builtins) are left alone. If the user
    // defined a function with the same name, theirs wins and the
    // prelude is skipped (an override changes float printing).
    // Parsing it here keeps the printer in Ferra — one
    // implementation, shared by every program.
    let mut visibility = prog.visibility.clone();
    if !items
        .iter()
        .any(|i| matches!(i, Item::Fn(f) if f.name == "__ferra_f64_to_string"))
    {
        let prelude = crate::parser::parse(crate::prelude::FLOAT_PRELUDE)
            .map_err(|e| ExpandError {
                message: format!(
                    "internal error: float prelude failed to parse: {}",
                    e.message
                ),
                line: 1,
                col: 1,
            })?;
        for item in prelude.items {
            items.push(item);
        }
        visibility.extend(prelude.visibility);
    }

    Ok(Program {
        items,
        visibility,
        trait_impls,
        display_names: prog.display_names.clone(),
        package_names: prog.package_names.clone(),
        pkg_deps: prog.pkg_deps.clone(),
        item_files: prog.item_files.clone(),
    })
}

/// The machine representation a type lowers to, as a key: integer
/// types (and `char`) all share one 64-bit slot, `f32`/`f64` share
/// the float slot, everything else is distinguished by name (and,
/// recursively, by its arguments). Used to reject trait impls that
/// codegen could not tell apart (see the `impl Trait for Type`
/// handling in `expand_program`).
fn ir_key(t: &Type) -> String {
    match t {
        Type::Named(name, args) => {
            let base = match name.as_str() {
                "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64"
                | "isize" | "usize" | "char" => "int",
                "f32" | "f64" => "float",
                _ => name.as_str(),
            };
            if args.is_empty() {
                base.to_string()
            } else {
                let inner: Vec<String> = args.iter().map(ir_key).collect();
                format!("{base}<{}>", inner.join(", "))
            }
        }
        Type::Ref { mutable, inner } => {
            if *mutable {
                format!("&mut {}", ir_key(inner))
            } else {
                format!("&{}", ir_key(inner))
            }
        }
        Type::RawPtr { mutable, inner } => {
            if *mutable {
                format!("*mut {}", ir_key(inner))
            } else {
                format!("*const {}", ir_key(inner))
            }
        }
        Type::Array { inner, size } => match size {
            Some(n) => format!("[{}; {n}]", ir_key(inner)),
            None => format!("[{}]", ir_key(inner)),
        },
        Type::Slice(inner) => format!("[{}]", ir_key(inner)),
        Type::Tuple(tys) => {
            let parts: Vec<String> = tys.iter().map(ir_key).collect();
            format!("({})", parts.join(", "))
        }
        Type::Unit => "()".to_string(),
    }
}

/// `impl` is only supported for types whose values codegen can
/// already build and pass: integers, `bool`, `char`, `String`,
/// `f32`/`f64` (v1.1), `Vec<i32|bool|String|f64>`, `Box<i32|bool>`,
/// and user structs/enums (v1.1, concrete only — a generic `impl`
/// such as `impl Pair<T>` is still a compile error). Anything else
/// is a clear error, never a silent miscompile.
fn check_impl_target(
    target: &Type,
    structs: &HashSet<&str>,
    enums: &HashSet<&str>,
) -> Result<(), String> {
    match target {
        Type::Named(name, args) => match name.as_str() {
            "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "isize"
            | "usize" | "bool" | "char" | "String" | "f32" | "f64" => {
                if args.is_empty() {
                    Ok(())
                } else {
                    Err(format!(
                        "impl for type `{}` is not supported in v1.1",
                        type_to_string(target)
                    ))
                }
            }
            "Vec" => {
                if args.len() == 1
                    && matches!(
                        &args[0],
                        Type::Named(n, a)
                            if a.is_empty()
                                && matches!(
                                    n.as_str(),
                                    "i8" | "i16"
                                        | "i32"
                                        | "i64"
                                        | "u8"
                                        | "u16"
                                        | "u32"
                                        | "u64"
                                        | "isize"
                                        | "usize"
                                        | "bool"
                                        | "String"
                                        | "f32"
                                        | "f64"
                                )
                    )
                {
                    Ok(())
                } else {
                    Err(format!(
                        "impl for type `{}` is not supported in v1.1; methods on `Vec` are supported for `Vec<i32>`, `Vec<bool>`, `Vec<String>` and `Vec<f64>`/`Vec<f32>` only",
                        type_to_string(target)
                    ))
                }
            }
            "Box" => {
                if args.len() == 1
                    && matches!(
                        &args[0],
                        Type::Named(n, a)
                            if a.is_empty()
                                && matches!(
                                    n.as_str(),
                                    "i8" | "i16"
                                        | "i32"
                                        | "i64"
                                        | "u8"
                                        | "u16"
                                        | "u32"
                                        | "u64"
                                        | "isize"
                                        | "usize"
                                        | "bool"
                                )
                    )
                {
                    Ok(())
                } else {
                    Err(format!(
                        "impl for type `{}` is not supported in v1.0; methods on `Box` are supported for `Box<i32>` and `Box<bool>` only",
                        type_to_string(target)
                    ))
                }
            }
            "Option" | "Result" => Err(format!(
                "impl for `{name}` is not supported in v1.0"
            )),
            _ => {
                // v1.1: `impl` on a user struct/enum works — struct
                // values are passed by pointer and enum values are
                // a single heap-pointer slot (B0a ABI). A generic
                // `impl` (`impl Pair<T>`) is still out of scope.
                if structs.contains(name.as_str()) {
                    if args.is_empty() {
                        Ok(())
                    } else {
                        Err(format!(
                            "impl for generic struct `{name}` is not supported in v1.1: `impl` on a generic struct is not implemented; use a concrete struct or a free function"
                        ))
                    }
                } else if enums.contains(name.as_str()) {
                    if args.is_empty() {
                        Ok(())
                    } else {
                        Err(format!(
                            "impl for generic enum `{name}` is not supported in v1.1"
                        ))
                    }
                } else if args.is_empty() {
                    Err(format!("unknown type `{name}` in `impl` block"))
                } else {
                    Err(format!(
                        "impl for type `{}` is not supported in v1.1",
                        type_to_string(target)
                    ))
                }
            }
        },
        _ => Err(format!(
            "impl for type `{}` is not supported in v1.1; methods are supported for i32, bool, String, f64/f32, Vec<i32|bool|String|f64> and Box<i32|bool>, and for user structs/enums",
            type_to_string(target)
        )),
    }
}

// `SelfKind` (by value / `&self` / `&mut self`) lives in `ast.rs`
// now — it is shared by the type checker, borrow checker and IR.

fn rewrite_stmts(stmts: &mut [Stmt], methods: &HashMap<String, (String, SelfKind)>) {
    for stmt in stmts.iter_mut() {
        match stmt {
            Stmt::Let { value, .. } => {
                if let Some(v) = value {
                    rewrite_expr(v, methods);
                }
            }
            // v1.3: tuple destructuring — rewrite the value only.
            Stmt::LetTuple { value, .. } => {
                rewrite_expr(value, methods);
            }
            Stmt::Return(expr, _) => {
                if let Some(e) = expr {
                    rewrite_expr(e, methods);
                }
            }
            Stmt::Break | Stmt::Continue => {}
            Stmt::Expr(e, _, _) => rewrite_expr(e, methods),
            Stmt::Assign { target, value, .. } => {
                rewrite_expr(target, methods);
                rewrite_expr(value, methods);
            }
        }
    }
}

fn rewrite_expr(e: &mut Expr, methods: &HashMap<String, (String, SelfKind)>) {
    match e {
        Expr::Int(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Char(_)
        | Expr::Bool(_)
        | Expr::Ident(_) => {}
        Expr::Binary { left, right, .. } => {
            rewrite_expr(left, methods);
            rewrite_expr(right, methods);
        }
        Expr::Unary { expr, .. } => rewrite_expr(expr, methods),
        Expr::Call { callee, args } => {
            rewrite_expr(callee, methods);
            for a in args.iter_mut() {
                rewrite_expr(a, methods);
            }
            // `recv.method(args)` -> `__method_T_method(recv, args)`,
            // unless it is a builtin (`.len()` / `.push()` / the B0b
            // `String` methods) or an unknown method (left for the
            // type checker to report).
            // A `&self` / `&mut self` method auto-borrows the
            // receiver, as in Rust; a receiver that is already a
            // reference is not auto-dereferenced in v1.0.
            if let Expr::Field { base, name } = callee.as_mut() {
                if !matches!(
                    name.as_str(),
                    "len"
                        | "push"
                        | "push_str"
                        | "is_empty"
                        | "starts_with"
                        | "ends_with"
                        | "contains"
                        | "find"
                        | "trim"
                        | "trim_start"
                        | "trim_end"
                        | "split"
                        | "to_lowercase"
                        | "to_uppercase"
                        | "to_ascii_lowercase"
                        | "to_ascii_uppercase"
                        | "clone"
                        | "lines"
                        | "keys"
                        | "to_string"
                ) {
                    if let Some((mangled, kind)) = methods.get(name.as_str()) {
                        let recv = std::mem::replace(
                            base.as_mut(),
                            Expr::Bool(false),
                        );
                        let recv = match kind {
                            SelfKind::ByValue => recv,
                            SelfKind::Ref => Expr::Unary {
                                op: UnOp::Ref,
                                expr: Box::new(recv),
                            },
                            SelfKind::RefMut => Expr::Unary {
                                op: UnOp::RefMut,
                                expr: Box::new(recv),
                            },
                        };
                        let mut new_args = vec![recv];
                        new_args.append(args);
                        *callee = Box::new(Expr::Ident(mangled.clone()));
                        *args = new_args;
                    }
                }
            }
        }
        Expr::Index { base, index } => {
            rewrite_expr(base, methods);
            rewrite_expr(index, methods);
        }
        Expr::Struct { fields, .. } => {
            for (_, fe) in fields.iter_mut() {
                rewrite_expr(fe, methods);
            }
        }
        Expr::Field { base, .. } => rewrite_expr(base, methods),
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            rewrite_expr(cond, methods);
            rewrite_stmts(then_branch, methods);
            if let Some(eb) = else_branch {
                rewrite_expr(eb, methods);
            }
        }
        Expr::Block(stmts) | Expr::UnsafeBlock(stmts) => rewrite_stmts(stmts, methods),
        Expr::RawAddr { place, .. } => rewrite_expr(place, methods),
        Expr::Asm { operands, .. } => {
            for op in operands {
                match op {
                    AsmOperand::In { expr, .. } => rewrite_expr(expr, methods),
                    AsmOperand::Out { place, .. } | AsmOperand::InOut { place, .. } => {
                        rewrite_expr(place, methods)
                    }
                    AsmOperand::Const(e) => rewrite_expr(e, methods),
                }
            }
        }
        Expr::Loop(stmts) => rewrite_stmts(stmts, methods),
        Expr::While { cond, body } => {
            rewrite_expr(cond, methods);
            rewrite_stmts(body, methods);
        }
        Expr::For { iter, body, .. } => {
            rewrite_expr(iter, methods);
            rewrite_stmts(body, methods);
        }
        Expr::Match { scrutinee, arms } => {
            rewrite_expr(scrutinee, methods);
            for arm in arms.iter_mut() {
                rewrite_expr(&mut arm.body, methods);
            }
        }
        Expr::Array(elems) => {
            for el in elems.iter_mut() {
                rewrite_expr(el, methods);
            }
        }
        Expr::Tuple(elems) => {
            for el in elems.iter_mut() {
                rewrite_expr(el, methods);
            }
        }
        Expr::Cast { expr, .. } => rewrite_expr(expr, methods),
        Expr::Try(expr) => rewrite_expr(expr, methods),
        Expr::Range { start, end, .. } => {
            rewrite_expr(start, methods);
            rewrite_expr(end, methods);
        }
    }
}
