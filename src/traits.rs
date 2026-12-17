// Shared trait resolution for v1.1 real traits.
//
// Three passes need to resolve a trait method call `recv.method(args)`
// — the type checker (to check it), the borrow checker (to know
// whether the receiver moves, is borrowed, or is mutably borrowed),
// and the IR lowering (to find the generated `__trait_...` function
// and its self kind) — but each works with its own type
// representation. This module holds the representation-independent
// core: given the trait declarations, the `Program::trait_impls`
// records, a method name and a receiver type in AST form, find the
// (trait, method signature) the call resolves to.
//
// The caller converts its receiver type to AST form first
// (`ty_to_ast` for a typecheck/borrowck `Ty`, `ir_ty_to_ast` for an
// IR `IrTy` — strip any reference first and keep the reference-ness
// separately, because the self kind decides how the receiver is
// passed). A type-parameter receiver resolves through its bounds
// instead (`resolve_for_param`).

use crate::ast::*;
use crate::typecheck::Ty;
use std::collections::HashMap;

/// Convert a resolved typecheck type back to AST form, for matching
/// against `TraitImpl.target`. Returns `None` for types no trait
/// impl can target (slices, arrays, tuples, `&str`, `()`, ranges,
/// `!`, error recovery) — a call on those simply finds no impl.
pub fn ty_to_ast(ty: &Ty) -> Option<Type> {
    match ty {
        Ty::Int(t) => Some(Type::Named(t.name().to_string(), vec![])),
        Ty::Float(t) => Some(Type::Named(t.name().to_string(), vec![])),
        Ty::Bool => Some(Type::Named("bool".to_string(), vec![])),
        Ty::Char => Some(Type::Named("char".to_string(), vec![])),
        Ty::String => Some(Type::Named("String".to_string(), vec![])),
        Ty::Vec(inner) => Some(Type::Named(
            "Vec".to_string(),
            vec![ty_to_ast(inner)?],
        )),
        Ty::Box(inner) => Some(Type::Named(
            "Box".to_string(),
            vec![ty_to_ast(inner)?],
        )),
        Ty::Named(name, args) => {
            let mut ast_args = Vec::with_capacity(args.len());
            for a in args {
                ast_args.push(ty_to_ast(a)?);
            }
            Some(Type::Named(name.clone(), ast_args))
        }
        // v4.0: a `dyn Trait` value's impl target is the trait
        // object itself (used by the `dyn` coercion check).
        Ty::Dyn(name) => Some(Type::Dyn(name.clone())),
        // References are stripped by the caller; anything else has
        // no trait impl target.
        _ => None,
    }
}

/// A trait method's signature with `Self` replaced by the receiver
/// type: parameter types (the first is the `self` parameter) and
/// the return type (`None` means `()`).
pub fn subst_trait_sig(
    method: &TraitMethod,
    recv_ty: &Type,
) -> (Vec<Type>, Option<Type>) {
    let params = method
        .params
        .iter()
        .map(|p| subst_self_ty(&p.ty, recv_ty))
        .collect();
    let ret = method.ret.as_ref().map(|t| subst_self_ty(t, recv_ty));
    (params, ret)
}

/// The self kind of a trait method (from its first parameter, in
/// its raw form — before `Self` substitution, since substitution
/// replaces `Self` with the receiver type and `self_kind_of` looks
/// for the `Self` placeholder). `None` when the method has no
/// `self` parameter at all (the expansion pass rejects such trait
/// methods, so this is unreachable for a well-formed program).
pub fn trait_self_kind(method: &TraitMethod) -> Option<SelfKind> {
    method.params.first().and_then(|p| self_kind_of(&p.ty))
}

/// Resolve a trait method call on a CONCRETE receiver type.
/// Returns `Ok(None)` when no impl of any trait provides the method
/// for this type (the caller then reports its usual "no method"
/// error), `Ok(Some((trait_name, method)))` on a unique match, and
/// `Err` when two traits both provide the method for this type —
/// the call is ambiguous and must be disambiguated (v1.1 has no
/// qualified-call syntax for that yet).
pub fn resolve_trait_method(
    traits: &HashMap<String, Vec<TraitMethod>>,
    impls: &[TraitImpl],
    method: &str,
    recv_ty: &Type,
) -> Result<Option<(String, TraitMethod)>, String> {
    let mut found: Vec<(String, TraitMethod)> = Vec::new();
    for imp in impls {
        if imp.target != *recv_ty || !imp.methods.contains(&method.to_string()) {
            continue;
        }
        let Some(methods) = traits.get(&imp.trait_name) else {
            continue;
        };
        if let Some(m) = methods.iter().find(|m| m.name == method) {
            found.push((imp.trait_name.clone(), m.clone()));
        }
    }
    match found.len() {
        0 => Ok(None),
        1 => Ok(Some(found.into_iter().next().unwrap())),
        _ => {
            let names: Vec<String> =
                found.iter().map(|(t, _)| t.clone()).collect();
            Err(format!(
                "method `{method}` is ambiguous for type `{}`: it is provided by traits {} — v1.1 has no qualified-call syntax to disambiguate",
                type_to_string(recv_ty),
                names.join(", ")
            ))
        }
    }
}

/// Resolve a trait method call on a TYPE-PARAMETER receiver
/// (`x.method(...)` where `x: T` inside `fn f<T: Bound>(...)`).
/// Searches only the parameter's bounds, in order. Returns
/// `Ok(None)` when no bound trait provides the method, and `Err`
/// on ambiguity (two bound traits both provide it).
pub fn resolve_trait_method_for_param(
    traits: &HashMap<String, Vec<TraitMethod>>,
    method: &str,
    bounds: &[String],
) -> Result<Option<(String, TraitMethod)>, String> {
    let mut found: Vec<(String, TraitMethod)> = Vec::new();
    for b in bounds {
        if let Some(methods) = traits.get(b) {
            if let Some(m) = methods.iter().find(|m| m.name == method) {
                found.push((b.clone(), m.clone()));
            }
        }
    }
    match found.len() {
        0 => Ok(None),
        1 => Ok(Some(found.into_iter().next().unwrap())),
        _ => {
            let names: Vec<String> =
                found.iter().map(|(t, _)| t.clone()).collect();
            Err(format!(
                "method `{method}` is ambiguous for a type parameter bounded by {}: it is provided by traits {} — v1.1 has no qualified-call syntax to disambiguate",
                bounds.join(" + "),
                names.join(", ")
            ))
        }
    }
}

/// Is `name` a builtin method name (`.len()`, `.push()`, the
/// `String`/`HashMap` methods)? The expansion pass rejects trait
/// methods with these names: a builtin call is resolved before any
/// trait lookup in every pass, so a trait method of the same name
/// would be silently shadowed.
pub fn is_builtin_method_name(name: &str) -> bool {
    matches!(
        name,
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
            | "insert"
            | "get"
            | "remove"
            | "values"
            | "entries"
            | "sort"
            | "sqrt"
            | "pow"
            | "exp"
            | "log"
            | "sin"
            | "cos"
            | "tan"
            | "floor"
            | "ceil"
            | "round"
            | "abs"
            | "map"
            | "filter"
            | "fold"
            | "read_line"
            | "read_bytes"
            | "write_line"
            | "flush"
    )
}
