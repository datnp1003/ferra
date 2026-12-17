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
    // v4.0: associated types/constants are validated too (unique
    // names, no collision with method names).
    let mut trait_decls: HashMap<&str, &Vec<TraitMethod>> = HashMap::new();
    let mut trait_assoc: HashMap<&str, (&Vec<String>, &Vec<(String, Type)>)> =
        HashMap::new();
    for item in &prog.items {
        if let Item::Trait {
            name,
            methods,
            assoc_types,
            assoc_consts,
            line,
        } = item
        {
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
            for at in assoc_types {
                if !seen.insert(at.as_str()) {
                    return err(
                        format!(
                            "duplicate associated type `{at}` in trait `{name}`",
                        ),
                        *line,
                    );
                }
            }
            for (ac, _) in assoc_consts {
                if !seen.insert(ac.as_str()) {
                    return err(
                        format!(
                            "duplicate associated constant `{ac}` in trait `{name}`",
                        ),
                        *line,
                    );
                }
            }
            trait_decls.insert(name.as_str(), methods);
            trait_assoc.insert(name.as_str(), (assoc_types, assoc_consts));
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
    // v4.0: async functions recorded by earlier expansions are
    // carried over the same way; new ones are appended below.
    let mut async_fns: Vec<AsyncFn> = prog.async_fns.clone();
    // v4.0: (type name, const name, value) for associated
    // constants, for the `Concrete::NAME` substitution in the
    // rewrite pass below. Carried-over impls contribute theirs
    // too, so the substitution survives re-expansion.
    let mut assoc_const_values: Vec<(String, String, i64)> = Vec::new();
    for imp in &trait_impls {
        if let Type::Named(tname, targs) = &imp.target {
            if targs.is_empty() {
                for (cname, cval) in &imp.assoc_consts {
                    assoc_const_values.push((tname.clone(), cname.clone(), *cval));
                }
            }
        }
    }
    for item in &prog.items {
        match item {
            Item::Impl {
                target,
                trait_name,
                methods: impl_methods,
                assoc_types: impl_assoc_types,
                assoc_consts: impl_assoc_consts,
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
                    // v4.0: the trait's associated items, for the
                    // validation below.
                    let empty_assoc_types: Vec<String> = Vec::new();
                    let empty_assoc_consts: Vec<(String, Type)> = Vec::new();
                    let (decl_assoc_types, decl_assoc_consts) =
                        trait_assoc
                            .get(t.as_str())
                            .copied()
                            .unwrap_or((&empty_assoc_types, &empty_assoc_consts));
                    // v4.0: every declared associated type must be
                    // defined, with a concrete definition (no
                    // `Self`, no projection, no type parameter);
                    // every declared associated constant must be
                    // defined with type `i32` and an integer-literal
                    // value; no undeclared associated items.
                    for at in decl_assoc_types.iter() {
                        let Some((_, def)) = impl_assoc_types
                            .iter()
                            .find(|(n, _)| n == at)
                        else {
                            return err(
                                format!(
                                    "impl of trait `{t}` for `{}` does not define associated type `{at}`",
                                    type_to_string(target)
                                ),
                                *line,
                            );
                        };
                        if !assoc_type_is_concrete(def) {
                            return err(
                                format!(
                                    "associated type `{at}` of trait `{t}` must be a concrete type; found `{}`",
                                    type_to_string(def)
                                ),
                                *line,
                            );
                        }
                    }
                    for (an, _) in impl_assoc_types.iter() {
                        if !decl_assoc_types.contains(an) {
                            return err(
                                format!(
                                    "associated type `{an}` in `impl {t} for {}` is not an associated type of trait `{t}`",
                                    type_to_string(target)
                                ),
                                *line,
                            );
                        }
                    }
                    let mut assoc_const_vals: Vec<(String, i64)> = Vec::new();
                    for (ac, acty) in decl_assoc_consts.iter() {
                        let Some((_, cty, cval)) = impl_assoc_consts
                            .iter()
                            .find(|(n, _, _)| n == ac)
                        else {
                            return err(
                                format!(
                                    "impl of trait `{t}` for `{}` does not define associated constant `{ac}`",
                                    type_to_string(target)
                                ),
                                *line,
                            );
                        };
                        if *cty != Type::Named("i32".to_string(), vec![]) {
                            return err(
                                format!(
                                    "associated constant `{ac}` of trait `{t}` must have type `i32`; found `{}`",
                                    type_to_string(cty)
                                ),
                                *line,
                            );
                        }
                        let Expr::Int(lit) = cval else {
                            return err(
                                format!(
                                    "associated constant `{ac}` of trait `{t}` must be an integer literal",
                                ),
                                *line,
                            );
                        };
                        let v: i64 = lit.parse().map_err(|_| ExpandError {
                            message: format!(
                                "associated constant `{ac}` of trait `{t}` must be an integer literal"
                            ),
                            line: *line,
                            col: 1,
                        })?;
                        assoc_const_vals.push((ac.clone(), v));
                    }
                    for (an, _, _) in impl_assoc_consts.iter() {
                        if !decl_assoc_consts.iter().any(|(n, _)| n == an) {
                            return err(
                                format!(
                                    "associated constant `{an}` in `impl {t} for {}` is not an associated constant of trait `{t}`",
                                    type_to_string(target)
                                ),
                                *line,
                            );
                        }
                    }
                    let assoc_defs: Vec<(String, Type)> =
                        impl_assoc_types.clone();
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
                    // v4.0: a method with a default body (§4) may
                    // be omitted — it is synthesized below.
                    for tm in trait_methods.iter() {
                        if !impl_methods.iter().any(|m| m.name == tm.name)
                            && tm.body.is_none()
                        {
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
                            .map(|p| {
                                subst_self_assoc_ty(&subst_self_ty(&p.ty, target), &assoc_defs)
                            })
                            .collect();
                        let expected_ret = tm.ret.as_ref().map(|t| {
                            subst_self_assoc_ty(&subst_self_ty(t, target), &assoc_defs)
                        });
                        // The impl may itself write `Self`, so
                        // substitute on this side too before
                        // comparing.
                        let actual_params: Vec<Type> = m
                            .params
                            .iter()
                            .map(|p| {
                                subst_self_assoc_ty(&subst_self_ty(&p.ty, target), &assoc_defs)
                            })
                            .collect();
                        let actual_ret = m.ret.as_ref().map(|t| {
                            subst_self_assoc_ty(&subst_self_ty(t, target), &assoc_defs)
                        });
                        // v4.0: a generic trait method's type
                        // parameters must match the trait's
                        // declaration exactly (same names, bounds,
                        // order).
                        if tm.type_params != m.type_params {
                            let fmt_tp = |tps: &[TypeParam]| {
                                let ps: Vec<String> = tps
                                    .iter()
                                    .map(|tp| {
                                        if tp.bounds.is_empty() {
                                            tp.name.clone()
                                        } else {
                                            format!("{}: {}", tp.name, tp.bounds.join(" + "))
                                        }
                                    })
                                    .collect();
                                format!("<{}>", ps.join(", "))
                            };
                            return err(
                                format!(
                                    "method `{}` in `impl {t} for {}` does not match trait `{t}`'s type parameters: expected {}, found {}",
                                    m.name,
                                    type_to_string(target),
                                    fmt_tp(&tm.type_params),
                                    fmt_tp(&m.type_params),
                                ),
                                m.line,
                            );
                        }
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
                        // unknown type to the later passes), and
                        // v4.0 associated types substituted too.
                        // Its body is substituted the same way:
                        // `Self::Item` types become the concrete
                        // definition, `Self::MAX` expressions become
                        // the integer literal.
                        let mut gen_body = m.body.clone();
                        subst_body_stmts(
                            &mut gen_body,
                            target,
                            &assoc_defs,
                            &assoc_const_vals,
                        );
                        method_fns.push(FnItem {
                            is_unsafe: m.is_unsafe,
                            is_async: false,
                            name: mangled,
                            type_params: m.type_params.clone(),
                            params: m
                                .params
                                .iter()
                                .map(|p| Param {
                                    name: p.name.clone(),
                                    ty: subst_self_assoc_ty(
                                        &subst_self_ty(&p.ty, target),
                                        &assoc_defs,
                                    ),
                                })
                                .collect(),
                            ret: m.ret.as_ref().map(|t| {
                                subst_self_assoc_ty(
                                    &subst_self_ty(t, target),
                                    &assoc_defs,
                                )
                            }),
                            body: gen_body,
                            line: m.line,
                            col: m.col,
                        });
                    }
                    // v4.0: synthesize the default bodies (§4) for
                    // methods the impl omits. The generated fn is
                    // built from the trait's default body with the
                    // same substitutions as a written method.
                    for tm in trait_methods.iter() {
                        let Some(def_body) = &tm.body else {
                            continue;
                        };
                        if impl_methods.iter().any(|m| m.name == tm.name) {
                            continue;
                        }
                        let mangled =
                            trait_method_fn_name(t, target, &tm.name);
                        if fn_names.contains(mangled.as_str()) {
                            return err(
                                format!(
                                    "method `{}` on `{}` conflicts with an existing function named `{mangled}`; rename one of them",
                                    tm.name,
                                    type_to_string(target)
                                ),
                                tm.line,
                            );
                        }
                        trait_method_names.insert(tm.name.clone());
                        let mut gen_body = def_body.clone();
                        subst_body_stmts(
                            &mut gen_body,
                            target,
                            &assoc_defs,
                            &assoc_const_vals,
                        );
                        method_fns.push(FnItem {
                            is_unsafe: false,
                            is_async: false,
                            name: mangled,
                            type_params: tm.type_params.clone(),
                            params: tm
                                .params
                                .iter()
                                .map(|p| Param {
                                    name: p.name.clone(),
                                    ty: subst_self_assoc_ty(
                                        &subst_self_ty(&p.ty, target),
                                        &assoc_defs,
                                    ),
                                })
                                .collect(),
                            ret: tm.ret.as_ref().map(|t| {
                                subst_self_assoc_ty(
                                    &subst_self_ty(t, target),
                                    &assoc_defs,
                                )
                            }),
                            body: gen_body,
                            line: tm.line,
                            col: 1,
                        });
                    }
                    trait_impls.push(TraitImpl {
                        trait_name: t.clone(),
                        target: target.clone(),
                        methods: trait_methods
                            .iter()
                            .map(|m| m.name.clone())
                            .collect(),
                        assoc_types: assoc_defs,
                        assoc_consts: assoc_const_vals.clone(),
                    });
                    // v4.0: `Concrete::NAME` in an expression means
                    // this impl's associated-constant value (§3.1).
                    // Record it for the rewrite pass below, which
                    // substitutes the integer literal at use sites.
                    // Only a plain (non-generic) target type is
                    // nameable as `Concrete::NAME`.
                    if let Type::Named(tname, targs) = target {
                        if targs.is_empty() {
                            for (cname, cval) in &assoc_const_vals {
                                assoc_const_values.push((
                                    tname.clone(),
                                    cname.clone(),
                                    *cval,
                                ));
                            }
                        }
                    }
                    continue;
                }
                // v4.0: associated items are only allowed in
                // `impl Trait for Type`, not in inherent impls.
                if !impl_assoc_types.is_empty() {
                    return err(
                        format!(
                            "associated type `{}` in an inherent `impl` for `{}`: associated types are only allowed in `impl Trait for Type`",
                            impl_assoc_types[0].0,
                            type_to_string(target)
                        ),
                        *line,
                    );
                }
                if !impl_assoc_consts.is_empty() {
                    return err(
                        format!(
                            "associated constant `{}` in an inherent `impl` for `{}`: associated constants are only allowed in `impl Trait for Type`",
                            impl_assoc_consts[0].0,
                            type_to_string(target)
                        ),
                        *line,
                    );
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
                        is_async: false,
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
            // v4.0: `async fn f` — the body is renamed to
            // `__async_body_f` and the signature recorded in
            // `Program::async_fns` (see `ast::AsyncFn`). Calls to
            // `f(...)` stay as plain calls; the type checker and
            // IR resolve them from the record. Structural checks
            // live here (generic async, `async main`); the
            // `Send` / single-slot argument checks live in the
            // type checker, next to the `spawn` rules they mirror.
            Item::Fn(f) if f.is_async => {
                if f.name == "main" {
                    return err(
                        "`main` cannot be `async`; use `std::future::block_on(...)` inside `fn main` instead"
                            .to_string(),
                        f.line,
                    );
                }
                if !f.type_params.is_empty() {
                    return err(
                        format!(
                            "async function `{}` is generic; generic async functions are not supported in v4.0",
                            f.name
                        ),
                        f.line,
                    );
                }
                let body_name = format!("__async_body_{}", f.name);
                if fn_names.contains(body_name.as_str())
                    || method_fns.iter().any(|mf| mf.name == body_name)
                {
                    return err(
                        format!(
                            "async function `{}` conflicts with an existing function named `{body_name}`; rename one of them",
                            f.name
                        ),
                        f.line,
                    );
                }
                if !async_fns.iter().any(|a| a.name == f.name) {
                    async_fns.push(AsyncFn {
                        name: f.name.clone(),
                        params: f.params.clone(),
                        ret: f.ret.clone(),
                        line: f.line,
                    });
                }
                items.push(Item::Fn(FnItem {
                    is_unsafe: f.is_unsafe,
                    is_async: false,
                    name: body_name,
                    type_params: f.type_params.clone(),
                    params: f.params.clone(),
                    ret: f.ret.clone(),
                    body: f.body.clone(),
                    line: f.line,
                    col: f.col,
                }));
            }
            other => items.push(other.clone()),
        }
    }

    // Rewrite method calls in every function body, including the
    // generated method functions themselves (a method may call
    // another method). `.len()` / `.push()` are builtins, not
    // methods, and are left alone; an unknown method name is also
    // left alone so the type checker reports it.
    // v4.0: `Concrete::NAME` associated-constant uses are
    // substituted with their integer literals here (§3.1).
    for item in items.iter_mut() {
        if let Item::Fn(f) = item {
            rewrite_stmts(&mut f.body, &methods, &assoc_const_values);
        }
    }
    for f in method_fns.iter_mut() {
        rewrite_stmts(&mut f.body, &methods, &assoc_const_values);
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
    // v4.7: inject the std prelude (`std::path`, float math,
    // `Vec` sort) only when the program uses it — a `.sort()`
    // call, or a `__ferra_path_*` / `__ferra_math_*` call the
    // rewrite below produced from `std::path::` / `std::math::`
    // / a float method. Idempotent like the float prelude.
    if !items
        .iter()
        .any(|i| matches!(i, Item::Fn(f) if f.name == "__ferra_path_join"))
        && items.iter().any(item_uses_std_prelude)
    {
        let prelude = crate::parser::parse(crate::prelude::STD_PRELUDE)
            .map_err(|e| ExpandError {
                message: format!(
                    "internal error: std prelude failed to parse: {}",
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

    // v4.7: inject the io prelude (BufReader/BufWriter,
    // read_all) only when used, like the std prelude.
    if !items
        .iter()
        .any(|i| matches!(i, Item::Fn(f) if f.name == "__ferra_buf_flush"))
        && items.iter().any(item_uses_io_prelude)
    {
        let prelude = crate::parser::parse(crate::prelude::IO_PRELUDE)
            .map_err(|e| ExpandError {
                message: format!(
                    "internal error: io prelude failed to parse: {}",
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

    // v4.11: assign program-unique closure ids (docs/design/
    // V4.11.md §4). Deterministic walk order; ids already
    // assigned by an earlier expansion are kept, so re-expansion
    // is idempotent and the type checker's closure record (keyed
    // by id) matches the items IR lowering sees.
    assign_closure_ids(&mut items);

    Ok(Program {
        items,
        visibility,
        trait_impls,
        async_fns,
        impl_trait_concrete: prog.impl_trait_concrete.clone(),
        display_names: prog.display_names.clone(),
        package_names: prog.package_names.clone(),
        pkg_deps: prog.pkg_deps.clone(),
        item_files: prog.item_files.clone(),
        // v4.3.1: cfg filtering happens in the loader, before
        // expansion; the expanded program is cfg-free.
        item_cfgs: Vec::new(),
        pkg_disabled_deps: prog.pkg_disabled_deps.clone(),
        closures: prog.closures.clone(),
    })
}

/// v4.0: is this associated-type definition concrete — no `Self`,
/// no `A::B` projection, no `dyn`/`impl Trait`? A definition that
/// mentions any of those cannot be substituted into a signature.
fn assoc_type_is_concrete(t: &Type) -> bool {
    if is_self_ty(t) || split_assoc_ty(t).is_some() {
        return false;
    }
    match t {
        Type::Named(_, args) => args.iter().all(assoc_type_is_concrete),
        Type::Ref { inner, .. } | Type::RawPtr { inner, .. } => {
            assoc_type_is_concrete(inner)
        }
        Type::Array { inner, .. } => assoc_type_is_concrete(inner),
        Type::Slice(inner) => assoc_type_is_concrete(inner),
        Type::Tuple(tys) => tys.iter().all(assoc_type_is_concrete),
        Type::Dyn(_) | Type::ImplTrait(_) => false,
        Type::Fn { params, ret } => {
            params.iter().all(assoc_type_is_concrete)
                && assoc_type_is_concrete(ret)
        }
        Type::Unit => true,
    }
}

/// v4.0: substitute `Self` (→ `target`) and `Self::Item`
/// (→ the impl's definition) throughout a type.
fn subst_trait_ty(t: &Type, target: &Type, assoc_defs: &[(String, Type)]) -> Type {
    subst_self_assoc_ty(&subst_self_ty(t, target), assoc_defs)
}

/// v4.0: substitute `Self` / `Self::Item` in the *types* of a
/// trait-method body (let annotations, casts) and `Self::MAX`
/// in its *expressions* (→ the integer literal). Applied to every
/// generated `__trait_...` function body (written methods and
/// synthesized defaults alike), so an impl method may write
/// `Self::Item` / `Self::MAX` and mean its own definitions.
fn subst_body_stmts(
    stmts: &mut [Stmt],
    target: &Type,
    assoc_defs: &[(String, Type)],
    assoc_consts: &[(String, i64)],
) {
    for stmt in stmts.iter_mut() {
        match stmt {
            Stmt::Let { ty, value, .. } => {
                if let Some(t) = ty {
                    *t = subst_trait_ty(t, target, assoc_defs);
                }
                if let Some(v) = value {
                    subst_body_expr(v, target, assoc_defs, assoc_consts);
                }
            }
            Stmt::LetTuple { ty, value, .. } => {
                if let Some(t) = ty {
                    *t = subst_trait_ty(t, target, assoc_defs);
                }
                subst_body_expr(value, target, assoc_defs, assoc_consts);
            }
            Stmt::Return(expr, _) => {
                if let Some(e) = expr {
                    subst_body_expr(e, target, assoc_defs, assoc_consts);
                }
            }
            Stmt::Break | Stmt::Continue => {}
            Stmt::Expr(e, _, _) => subst_body_expr(e, target, assoc_defs, assoc_consts),
            Stmt::Assign { target: t, value, .. } => {
                subst_body_expr(t, target, assoc_defs, assoc_consts);
                subst_body_expr(value, target, assoc_defs, assoc_consts);
            }
        }
    }
}

fn subst_body_expr(
    e: &mut Expr,
    target: &Type,
    assoc_defs: &[(String, Type)],
    assoc_consts: &[(String, i64)],
) {
    match e {
        Expr::Ident(name) => {
            // `Self::MAX` in expression position → the literal.
            if let Some((base, cname)) = name.split_once("::") {
                if base == "Self" {
                    if let Some((_, v)) =
                        assoc_consts.iter().find(|(n, _)| n == cname)
                    {
                        *e = Expr::Int(v.to_string());
                    }
                }
            }
        }
        Expr::Int(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Char(_)
        | Expr::Bool(_) => {}
        Expr::Binary { left, right, .. } => {
            subst_body_expr(left, target, assoc_defs, assoc_consts);
            subst_body_expr(right, target, assoc_defs, assoc_consts);
        }
        Expr::Unary { expr, .. } => subst_body_expr(expr, target, assoc_defs, assoc_consts),
        Expr::Call { callee, args } => {
            subst_body_expr(callee, target, assoc_defs, assoc_consts);
            for a in args.iter_mut() {
                subst_body_expr(a, target, assoc_defs, assoc_consts);
            }
        }
        Expr::Index { base, index } => {
            subst_body_expr(base, target, assoc_defs, assoc_consts);
            subst_body_expr(index, target, assoc_defs, assoc_consts);
        }
        Expr::Struct { fields, .. } => {
            for (_, fe) in fields.iter_mut() {
                subst_body_expr(fe, target, assoc_defs, assoc_consts);
            }
        }
        Expr::Field { base, .. } => subst_body_expr(base, target, assoc_defs, assoc_consts),
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            subst_body_expr(cond, target, assoc_defs, assoc_consts);
            subst_body_stmts(then_branch, target, assoc_defs, assoc_consts);
            if let Some(eb) = else_branch {
                subst_body_expr(eb, target, assoc_defs, assoc_consts);
            }
        }
        Expr::Block(stmts) | Expr::UnsafeBlock(stmts) => {
            subst_body_stmts(stmts, target, assoc_defs, assoc_consts)
        }
        Expr::RawAddr { place, .. } => subst_body_expr(place, target, assoc_defs, assoc_consts),
        Expr::Asm { operands, .. } => {
            for op in operands {
                match op {
                    AsmOperand::In { expr, .. } => {
                        subst_body_expr(expr, target, assoc_defs, assoc_consts)
                    }
                    AsmOperand::Out { place, .. } | AsmOperand::InOut { place, .. } => {
                        subst_body_expr(place, target, assoc_defs, assoc_consts)
                    }
                    AsmOperand::Const(e) => {
                        subst_body_expr(e, target, assoc_defs, assoc_consts)
                    }
                }
            }
        }
        Expr::Loop(stmts) => subst_body_stmts(stmts, target, assoc_defs, assoc_consts),
        Expr::While { cond, body } => {
            subst_body_expr(cond, target, assoc_defs, assoc_consts);
            subst_body_stmts(body, target, assoc_defs, assoc_consts);
        }
        Expr::For { iter, body, .. } => {
            subst_body_expr(iter, target, assoc_defs, assoc_consts);
            subst_body_stmts(body, target, assoc_defs, assoc_consts);
        }
        Expr::Match { scrutinee, arms } => {
            subst_body_expr(scrutinee, target, assoc_defs, assoc_consts);
            for arm in arms.iter_mut() {
                subst_body_expr(&mut arm.body, target, assoc_defs, assoc_consts);
            }
        }
        Expr::Array(elems) => {
            for el in elems.iter_mut() {
                subst_body_expr(el, target, assoc_defs, assoc_consts);
            }
        }
        Expr::Tuple(elems) => {
            for el in elems.iter_mut() {
                subst_body_expr(el, target, assoc_defs, assoc_consts);
            }
        }
        Expr::Cast { expr, ty } => {
            *ty = subst_trait_ty(ty, target, assoc_defs);
            subst_body_expr(expr, target, assoc_defs, assoc_consts);
        }
        Expr::Try(expr) => subst_body_expr(expr, target, assoc_defs, assoc_consts),
        Expr::Await(expr) => subst_body_expr(expr, target, assoc_defs, assoc_consts),
        Expr::Range { start, end, .. } => {
            subst_body_expr(start, target, assoc_defs, assoc_consts);
            subst_body_expr(end, target, assoc_defs, assoc_consts);
        }
        Expr::Closure { params, ret, body, .. } => {
            for pr in params.iter_mut() {
                if let Some(t) = &mut pr.ty {
                    *t = subst_trait_ty(t, target, assoc_defs);
                }
            }
            if let Some(t) = ret {
                *t = subst_trait_ty(t, target, assoc_defs);
            }
            subst_body_expr(body, target, assoc_defs, assoc_consts);
        }
    }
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
        Type::Dyn(name) => format!("dyn {name}"),
        Type::ImplTrait(name) => format!("impl {name}"),
        Type::Fn { params, ret } => {
            let parts: Vec<String> = params.iter().map(ir_key).collect();
            format!("fn({}) -> {}", parts.join(", "), ir_key(ret))
        }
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

fn rewrite_stmts(
    stmts: &mut [Stmt],
    methods: &HashMap<String, (String, SelfKind)>,
    assoc_consts: &[(String, String, i64)],
) {
    for stmt in stmts.iter_mut() {
        match stmt {
            Stmt::Let { value, .. } => {
                if let Some(v) = value {
                    rewrite_expr(v, methods, assoc_consts);
                }
            }
            // v1.3: tuple destructuring — rewrite the value only.
            Stmt::LetTuple { value, .. } => {
                rewrite_expr(value, methods, assoc_consts);
            }
            Stmt::Return(expr, _) => {
                if let Some(e) = expr {
                    rewrite_expr(e, methods, assoc_consts);
                }
            }
            Stmt::Break | Stmt::Continue => {}
            Stmt::Expr(e, _, _) => rewrite_expr(e, methods, assoc_consts),
            Stmt::Assign { target, value, .. } => {
                rewrite_expr(target, methods, assoc_consts);
                rewrite_expr(value, methods, assoc_consts);
            }
        }
    }
}

fn rewrite_expr(
    e: &mut Expr,
    methods: &HashMap<String, (String, SelfKind)>,
    assoc_consts: &[(String, String, i64)],
) {
    match e {
        Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Char(_) | Expr::Bool(_) => {}
        // v4.0: `Concrete::NAME` in an expression means the
        // impl's associated-constant value (§3.1) — substitute
        // the integer literal. Anything else with `::` (a
        // qualified function/type name) is left alone.
        Expr::Ident(name) => {
            if let Some((base, cname)) = name.split_once("::") {
                if !cname.contains("::") {
                    if let Some((_, _, v)) = assoc_consts
                        .iter()
                        .find(|(t, n, _)| t == base && n == cname)
                    {
                        *e = Expr::Int(v.to_string());
                    }
                }
            }
        }
        Expr::Binary { left, right, .. } => {
            rewrite_expr(left, methods, assoc_consts);
            rewrite_expr(right, methods, assoc_consts);
        }
        Expr::Unary { expr, .. } => rewrite_expr(expr, methods, assoc_consts),
        Expr::Call { callee, args } => {
            rewrite_expr(callee, methods, assoc_consts);
            for a in args.iter_mut() {
                rewrite_expr(a, methods, assoc_consts);
            }
            // v4.7: `std::path::join(...)` / `std::math::sqrt(...)`
            // are prelude functions; rewrite to their internal
            // names so every later pass sees an ordinary call.
            if let Expr::Ident(name) = callee.as_mut() {
                if let Some(rest) = name.strip_prefix("std::path::") {
                    *name = format!("__ferra_path_{rest}");
                } else if let Some(rest) = name.strip_prefix("std::math::") {
                    *name = format!("__ferra_math_{rest}");
                } else if name == "std::io::read_all" {
                    *name = "__ferra_io_read_all".to_string();
                } else if let Some(rest) = name.strip_prefix("std::io::buf_") {
                    *name = format!("__ferra_buf_{rest}");
                }
            }
            // `recv.method(args)` -> `__method_T_method(recv, args)`,
            // unless it is a builtin (`.len()` / `.push()` / the B0b
            // `String` methods) or an unknown method (left for the
            // type checker to report).
            // A `&self` / `&mut self` method auto-borrows the
            // receiver, as in Rust; a receiver that is already a
            // reference is not auto-dereferenced in v1.0.
            if let Expr::Field { base, name } = callee.as_mut() {
                // v4.7: float math methods (`x.sqrt()`, `x.pow(y)`,
                // ...) are prelude functions, unless an inherent
                // method of the same name exists (that wins, via
                // the ordinary rewrite below). Trait methods with
                // these names are rejected as builtin names.
                if matches!(
                    name.as_str(),
                    "sqrt" | "pow" | "exp" | "log" | "sin" | "cos" | "tan"
                        | "floor" | "ceil" | "round" | "abs"
                ) && !methods.contains_key(name.as_str())
                {
                    let recv = std::mem::replace(base.as_mut(), Expr::Bool(false));
                    let mut new_args = vec![recv];
                    new_args.append(args);
                    *callee = Box::new(Expr::Ident(format!("__ferra_math_{name}")));
                    *args = new_args;
                } else if !matches!(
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
                        | "values"
                        | "entries"
                        | "sort"
                        | "pop"
                        | "swap_remove"
                        | "truncate"
                        | "clear"
                        | "reserve"
                        | "capacity"
                        | "push_byte"
                        | "sort_by"
                        | "map"
                        | "filter"
                        | "fold"
                        | "collect"
                        | "read_line"
                        | "read_bytes"
                        | "write_line"
                        | "flush"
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
            rewrite_expr(base, methods, assoc_consts);
            rewrite_expr(index, methods, assoc_consts);
        }
        Expr::Struct { fields, .. } => {
            for (_, fe) in fields.iter_mut() {
                rewrite_expr(fe, methods, assoc_consts);
            }
        }
        Expr::Field { base, .. } => rewrite_expr(base, methods, assoc_consts),
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            rewrite_expr(cond, methods, assoc_consts);
            rewrite_stmts(then_branch, methods, assoc_consts);
            if let Some(eb) = else_branch {
                rewrite_expr(eb, methods, assoc_consts);
            }
        }
        Expr::Block(stmts) | Expr::UnsafeBlock(stmts) => rewrite_stmts(stmts, methods, assoc_consts),
        Expr::RawAddr { place, .. } => rewrite_expr(place, methods, assoc_consts),
        Expr::Asm { operands, .. } => {
            for op in operands {
                match op {
                    AsmOperand::In { expr, .. } => rewrite_expr(expr, methods, assoc_consts),
                    AsmOperand::Out { place, .. } | AsmOperand::InOut { place, .. } => {
                        rewrite_expr(place, methods, assoc_consts)
                    }
                    AsmOperand::Const(e) => rewrite_expr(e, methods, assoc_consts),
                }
            }
        }
        Expr::Loop(stmts) => rewrite_stmts(stmts, methods, assoc_consts),
        Expr::While { cond, body } => {
            rewrite_expr(cond, methods, assoc_consts);
            rewrite_stmts(body, methods, assoc_consts);
        }
        Expr::For { iter, body, .. } => {
            rewrite_expr(iter, methods, assoc_consts);
            rewrite_stmts(body, methods, assoc_consts);
        }
        Expr::Match { scrutinee, arms } => {
            rewrite_expr(scrutinee, methods, assoc_consts);
            for arm in arms.iter_mut() {
                rewrite_expr(&mut arm.body, methods, assoc_consts);
            }
        }
        Expr::Array(elems) => {
            for el in elems.iter_mut() {
                rewrite_expr(el, methods, assoc_consts);
            }
        }
        Expr::Tuple(elems) => {
            for el in elems.iter_mut() {
                rewrite_expr(el, methods, assoc_consts);
            }
        }
        Expr::Cast { expr, .. } => rewrite_expr(expr, methods, assoc_consts),
        Expr::Try(expr) => rewrite_expr(expr, methods, assoc_consts),
        Expr::Await(expr) => rewrite_expr(expr, methods, assoc_consts),
        Expr::Range { start, end, .. } => {
            rewrite_expr(start, methods, assoc_consts);
            rewrite_expr(end, methods, assoc_consts);
        }
        // v4.11: method calls inside a closure body rewrite like
        // any other body.
        Expr::Closure { body, .. } => rewrite_expr(body, methods, assoc_consts),
    }
}

// v4.7: does this item use the std prelude (a rewritten
// `__ferra_path_*` / `__ferra_math_*` call, or a `.sort()`
// method call)? Drives conditional prelude injection above.
fn item_uses_std_prelude(item: &Item) -> bool {
    match item {
        Item::Fn(f) => stmts_use_std_prelude(&f.body),
        Item::Const(c) => expr_uses_std_prelude(&c.value),
        _ => false,
    }
}
fn stmts_use_std_prelude(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|st| match st {
        Stmt::Let { value, .. } => {
            value.as_ref().is_some_and(expr_uses_std_prelude)
        }
        Stmt::LetTuple { value, .. } => expr_uses_std_prelude(value),
        Stmt::Return(v, _) => v.as_ref().is_some_and(expr_uses_std_prelude),
        Stmt::Expr(e, _, _) => expr_uses_std_prelude(e),
        Stmt::Assign { target, value, .. } => {
            expr_uses_std_prelude(target) || expr_uses_std_prelude(value)
        }
        Stmt::Break | Stmt::Continue => false,
    })
}
fn expr_uses_std_prelude(e: &Expr) -> bool {
    match e {
        Expr::Ident(name) => {
            name.starts_with("__ferra_path_")
                || name.starts_with("__ferra_math_")
        }
        Expr::Call { callee, args } => {
            // `.sort()` is lowered by the IR to a prelude call.
            if let Expr::Field { name, .. } = callee.as_ref() {
                if name == "sort" {
                    return true;
                }
            }
            expr_uses_std_prelude(callee)
                || args.iter().any(expr_uses_std_prelude)
        }
        Expr::Binary { left, right, .. } => {
            expr_uses_std_prelude(left) || expr_uses_std_prelude(right)
        }
        Expr::Unary { expr, .. }
        | Expr::Cast { expr, .. }
        | Expr::Try(expr)
        | Expr::Await(expr) => expr_uses_std_prelude(expr),
        Expr::Index { base, index } => {
            expr_uses_std_prelude(base) || expr_uses_std_prelude(index)
        }
        Expr::Struct { fields, .. } => {
            fields.iter().any(|(_, fe)| expr_uses_std_prelude(fe))
        }
        Expr::Field { base, .. } => expr_uses_std_prelude(base),
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_uses_std_prelude(cond)
                || stmts_use_std_prelude(then_branch)
                || else_branch
                    .as_ref()
                    .is_some_and(|eb| expr_uses_std_prelude(eb))
        }
        Expr::Block(stmts)
        | Expr::UnsafeBlock(stmts)
        | Expr::Loop(stmts) => stmts_use_std_prelude(stmts),
        Expr::While { cond, body } => {
            expr_uses_std_prelude(cond) || stmts_use_std_prelude(body)
        }
        Expr::For { iter, body, .. } => {
            expr_uses_std_prelude(iter) || stmts_use_std_prelude(body)
        }
        Expr::Match { scrutinee, arms } => {
            expr_uses_std_prelude(scrutinee)
                || arms.iter().any(|a| expr_uses_std_prelude(&a.body))
        }
        Expr::Array(elems) | Expr::Tuple(elems) => {
            elems.iter().any(expr_uses_std_prelude)
        }
        Expr::RawAddr { place, .. } => expr_uses_std_prelude(place),
        Expr::Asm { operands, .. } => operands.iter().any(|op| match op {
            AsmOperand::In { expr, .. } => expr_uses_std_prelude(expr),
            AsmOperand::Out { place, .. }
            | AsmOperand::InOut { place, .. } => {
                expr_uses_std_prelude(place)
            }
            AsmOperand::Const(e) => expr_uses_std_prelude(e),
        }),
        Expr::Range { start, end, .. } => {
            expr_uses_std_prelude(start) || expr_uses_std_prelude(end)
        }
        Expr::Closure { body, .. } => expr_uses_std_prelude(body),
        Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Char(_)
        | Expr::Bool(_) => false,
    }
}

// v4.7: io-prelude use = a rewritten `__ferra_buf_*` /
// `__ferra_io_read_all` call, a buffered method call, or a
// `BufReader`/`BufWriter` type mention in a signature/let.
fn item_uses_io_prelude(item: &Item) -> bool {
    match item {
        Item::Fn(f) => {
            f.params.iter().any(|pr| ty_mentions_buf(&pr.ty))
                || f.ret.as_ref().is_some_and(ty_mentions_buf)
                || stmts_use_io_prelude(&f.body)
        }
        Item::Struct(st) => st.fields.iter().any(|(_, t)| ty_mentions_buf(t)),
        Item::Const(c) => expr_uses_io_prelude(&c.value),
        _ => false,
    }
}
fn ty_mentions_buf(t: &Type) -> bool {
    match t {
        Type::Named(name, args) => {
            name == "BufReader"
                || name == "BufWriter"
                || args.iter().any(ty_mentions_buf)
        }
        Type::Ref { inner, .. }
        | Type::RawPtr { inner, .. }
        | Type::Array { inner, .. }
        | Type::Slice(inner) => ty_mentions_buf(inner),
        Type::Tuple(tys) => tys.iter().any(ty_mentions_buf),
        _ => false,
    }
}
fn stmts_use_io_prelude(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|st| match st {
        Stmt::Let { ty, value, .. } => {
            ty.as_ref().is_some_and(ty_mentions_buf)
                || value.as_ref().is_some_and(expr_uses_io_prelude)
        }
        Stmt::LetTuple { value, .. } => expr_uses_io_prelude(value),
        Stmt::Return(v, _) => v.as_ref().is_some_and(expr_uses_io_prelude),
        Stmt::Expr(e, _, _) => expr_uses_io_prelude(e),
        Stmt::Assign { target, value, .. } => {
            expr_uses_io_prelude(target) || expr_uses_io_prelude(value)
        }
        Stmt::Break | Stmt::Continue => false,
    })
}
fn expr_uses_io_prelude(e: &Expr) -> bool {
    match e {
        Expr::Ident(name) => {
            name.starts_with("__ferra_buf_") || name == "__ferra_io_read_all"
        }
        Expr::Call { callee, args } => {
            if let Expr::Field { name, .. } = callee.as_ref() {
                if matches!(
                    name.as_str(),
                    "read_line" | "read_bytes" | "write_line" | "flush"
                ) {
                    return true;
                }
            }
            expr_uses_io_prelude(callee)
                || args.iter().any(expr_uses_io_prelude)
        }
        Expr::Binary { left, right, .. } => {
            expr_uses_io_prelude(left) || expr_uses_io_prelude(right)
        }
        Expr::Unary { expr, .. } => expr_uses_io_prelude(expr),
        Expr::Cast { expr, ty } => {
            ty_mentions_buf(ty) || expr_uses_io_prelude(expr)
        }
        Expr::Try(expr) | Expr::Await(expr) => expr_uses_io_prelude(expr),
        Expr::Index { base, index } => {
            expr_uses_io_prelude(base) || expr_uses_io_prelude(index)
        }
        Expr::Struct { name, fields } => {
            name == "BufReader"
                || name == "BufWriter"
                || fields.iter().any(|(_, fe)| expr_uses_io_prelude(fe))
        }
        Expr::Field { base, .. } => expr_uses_io_prelude(base),
        Expr::If { cond, then_branch, else_branch } => {
            expr_uses_io_prelude(cond)
                || stmts_use_io_prelude(then_branch)
                || else_branch.as_ref().is_some_and(|eb| expr_uses_io_prelude(eb))
        }
        Expr::Block(stmts) | Expr::UnsafeBlock(stmts) | Expr::Loop(stmts) => {
            stmts_use_io_prelude(stmts)
        }
        Expr::While { cond, body } => {
            expr_uses_io_prelude(cond) || stmts_use_io_prelude(body)
        }
        Expr::For { iter, body, .. } => {
            expr_uses_io_prelude(iter) || stmts_use_io_prelude(body)
        }
        Expr::Match { scrutinee, arms } => {
            expr_uses_io_prelude(scrutinee)
                || arms.iter().any(|a| expr_uses_io_prelude(&a.body))
        }
        Expr::Array(elems) | Expr::Tuple(elems) => {
            elems.iter().any(expr_uses_io_prelude)
        }
        Expr::RawAddr { place, .. } => expr_uses_io_prelude(place),
        Expr::Asm { operands, .. } => operands.iter().any(|op| match op {
            AsmOperand::In { expr, .. } => expr_uses_io_prelude(expr),
            AsmOperand::Out { place, .. } | AsmOperand::InOut { place, .. } => {
                expr_uses_io_prelude(place)
            }
            AsmOperand::Const(e) => expr_uses_io_prelude(e),
        }),
        Expr::Range { start, end, .. } => {
            expr_uses_io_prelude(start) || expr_uses_io_prelude(end)
        }
        Expr::Closure { body, .. } => expr_uses_io_prelude(body),
        Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Char(_)
        | Expr::Bool(_) => false,
    }
}

// ---------- v4.11: closure id assignment ----------

fn assign_closure_ids(items: &mut [Item]) {
    // Start above every id an earlier expansion assigned.
    let mut next = 1usize;
    for item in items.iter() {
        match item {
            Item::Fn(f) => max_closure_id_stmts(&f.body, &mut next),
            Item::Const(c) => max_closure_id_expr(&c.value, &mut next),
            _ => {}
        }
    }
    for item in items.iter_mut() {
        match item {
            Item::Fn(f) => assign_closure_ids_stmts(&mut f.body, &mut next),
            Item::Const(c) => assign_closure_ids_expr(&mut c.value, &mut next),
            _ => {}
        }
    }
}

fn max_closure_id_stmts(stmts: &[Stmt], next: &mut usize) {
    for stmt in stmts {
        match stmt {
            Stmt::Let { value, .. } => {
                if let Some(v) = value {
                    max_closure_id_expr(v, next);
                }
            }
            Stmt::LetTuple { value, .. } => max_closure_id_expr(value, next),
            Stmt::Return(e, _) => {
                if let Some(e) = e {
                    max_closure_id_expr(e, next);
                }
            }
            Stmt::Expr(e, _, _) => max_closure_id_expr(e, next),
            Stmt::Assign { target, value, .. } => {
                max_closure_id_expr(target, next);
                max_closure_id_expr(value, next);
            }
            Stmt::Break | Stmt::Continue => {}
        }
    }
}

fn max_closure_id_expr(e: &Expr, next: &mut usize) {
    match e {
        Expr::Closure { id, body, .. } => {
            if *id >= *next {
                *next = *id + 1;
            }
            max_closure_id_expr(body, next);
        }
        Expr::Binary { left, right, .. } => {
            max_closure_id_expr(left, next);
            max_closure_id_expr(right, next);
        }
        Expr::Unary { expr, .. }
        | Expr::Cast { expr, .. }
        | Expr::Try(expr)
        | Expr::Await(expr)
        | Expr::Field { base: expr, .. }
        | Expr::RawAddr { place: expr, .. } => max_closure_id_expr(expr, next),
        Expr::Call { callee, args } => {
            max_closure_id_expr(callee, next);
            for a in args {
                max_closure_id_expr(a, next);
            }
        }
        Expr::Index { base, index } => {
            max_closure_id_expr(base, next);
            max_closure_id_expr(index, next);
        }
        Expr::Struct { fields, .. } => {
            for (_, fe) in fields {
                max_closure_id_expr(fe, next);
            }
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            max_closure_id_expr(cond, next);
            max_closure_id_stmts(then_branch, next);
            if let Some(eb) = else_branch {
                max_closure_id_expr(eb, next);
            }
        }
        Expr::Block(stmts) | Expr::UnsafeBlock(stmts) | Expr::Loop(stmts) => {
            max_closure_id_stmts(stmts, next)
        }
        Expr::While { cond, body } => {
            max_closure_id_expr(cond, next);
            max_closure_id_stmts(body, next);
        }
        Expr::For { iter, body, .. } => {
            max_closure_id_expr(iter, next);
            max_closure_id_stmts(body, next);
        }
        Expr::Match { scrutinee, arms } => {
            max_closure_id_expr(scrutinee, next);
            for arm in arms {
                max_closure_id_expr(&arm.body, next);
            }
        }
        Expr::Array(elems) | Expr::Tuple(elems) => {
            for el in elems {
                max_closure_id_expr(el, next);
            }
        }
        Expr::Range { start, end, .. } => {
            max_closure_id_expr(start, next);
            max_closure_id_expr(end, next);
        }
        Expr::Asm { operands, .. } => {
            for op in operands {
                match op {
                    AsmOperand::In { expr, .. } => max_closure_id_expr(expr, next),
                    AsmOperand::Out { place, .. }
                    | AsmOperand::InOut { place, .. } => {
                        max_closure_id_expr(place, next)
                    }
                    AsmOperand::Const(e) => max_closure_id_expr(e, next),
                }
            }
        }
        _ => {}
    }
}

fn assign_closure_ids_stmts(stmts: &mut [Stmt], next: &mut usize) {
    for stmt in stmts.iter_mut() {
        match stmt {
            Stmt::Let { value, .. } => {
                if let Some(v) = value {
                    assign_closure_ids_expr(v, next);
                }
            }
            Stmt::LetTuple { value, .. } => assign_closure_ids_expr(value, next),
            Stmt::Return(e, _) => {
                if let Some(e) = e {
                    assign_closure_ids_expr(e, next);
                }
            }
            Stmt::Expr(e, _, _) => assign_closure_ids_expr(e, next),
            Stmt::Assign { target, value, .. } => {
                assign_closure_ids_expr(target, next);
                assign_closure_ids_expr(value, next);
            }
            Stmt::Break | Stmt::Continue => {}
        }
    }
}

fn assign_closure_ids_expr(e: &mut Expr, next: &mut usize) {
    match e {
        Expr::Closure { id, body, .. } => {
            if *id == 0 {
                *id = *next;
                *next += 1;
            }
            assign_closure_ids_expr(body, next);
        }
        Expr::Binary { left, right, .. } => {
            assign_closure_ids_expr(left, next);
            assign_closure_ids_expr(right, next);
        }
        Expr::Unary { expr, .. }
        | Expr::Cast { expr, .. }
        | Expr::Try(expr)
        | Expr::Await(expr)
        | Expr::Field { base: expr, .. }
        | Expr::RawAddr { place: expr, .. } => assign_closure_ids_expr(expr, next),
        Expr::Call { callee, args } => {
            assign_closure_ids_expr(callee, next);
            for a in args.iter_mut() {
                assign_closure_ids_expr(a, next);
            }
        }
        Expr::Index { base, index } => {
            assign_closure_ids_expr(base, next);
            assign_closure_ids_expr(index, next);
        }
        Expr::Struct { fields, .. } => {
            for (_, fe) in fields.iter_mut() {
                assign_closure_ids_expr(fe, next);
            }
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            assign_closure_ids_expr(cond, next);
            assign_closure_ids_stmts(then_branch, next);
            if let Some(eb) = else_branch {
                assign_closure_ids_expr(eb, next);
            }
        }
        Expr::Block(stmts) | Expr::UnsafeBlock(stmts) | Expr::Loop(stmts) => {
            assign_closure_ids_stmts(stmts, next)
        }
        Expr::While { cond, body } => {
            assign_closure_ids_expr(cond, next);
            assign_closure_ids_stmts(body, next);
        }
        Expr::For { iter, body, .. } => {
            assign_closure_ids_expr(iter, next);
            assign_closure_ids_stmts(body, next);
        }
        Expr::Match { scrutinee, arms } => {
            assign_closure_ids_expr(scrutinee, next);
            for arm in arms.iter_mut() {
                assign_closure_ids_expr(&mut arm.body, next);
            }
        }
        Expr::Array(elems) | Expr::Tuple(elems) => {
            for el in elems.iter_mut() {
                assign_closure_ids_expr(el, next);
            }
        }
        Expr::Range { start, end, .. } => {
            assign_closure_ids_expr(start, next);
            assign_closure_ids_expr(end, next);
        }
        Expr::Asm { operands, .. } => {
            for op in operands.iter_mut() {
                match op {
                    AsmOperand::In { expr, .. } => {
                        assign_closure_ids_expr(expr, next)
                    }
                    AsmOperand::Out { place, .. }
                    | AsmOperand::InOut { place, .. } => {
                        assign_closure_ids_expr(place, next)
                    }
                    AsmOperand::Const(e) => assign_closure_ids_expr(e, next),
                }
            }
        }
        _ => {}
    }
}
