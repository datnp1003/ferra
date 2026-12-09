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
// - `impl Trait for Type` is rejected with a clear error: traits
//   are parsed but not implemented in v1.0.
// - `trait` declarations are parsed and then dropped: they declare
//   no code, so dropping them cannot miscompile anything.
// - `impl` blocks on structs/enums (whose values codegen cannot
//   build or pass yet) and on any other unsupported type are
//   rejected with a clear error instead of silently miscompiling.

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
/// `impl`/`trait` items and no method calls left is returned
/// unchanged.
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

    // method name -> (generated free-function name, receiver kind).
    let mut methods: HashMap<String, (String, SelfKind)> = HashMap::new();
    let mut method_fns: Vec<FnItem> = Vec::new();
    let mut items: Vec<Item> = Vec::new();
    for item in &prog.items {
        match item {
            Item::Impl {
                target,
                trait_name,
                methods: impl_methods,
                line,
            } => {
                if let Some(t) = trait_name {
                    return err(
                        format!(
                            "impl of trait `{t}` for `{}` is not supported in v1.0: traits are parsed but not implemented; use an inherent `impl` block or a free function",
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
                    if !m.type_params.is_empty() {
                        return err(
                            format!(
                                "generic method `{}` is not supported in v1.0; generic free functions are supported, generic methods are not",
                                m.name
                            ),
                            m.line,
                        );
                    }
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
                        name: mangled,
                        type_params: Vec::new(),
                        params: m.params.clone(),
                        ret: m.ret.clone(),
                        body: m.body.clone(),
                        line: m.line,
                        col: m.col,
                    });
                }
            }
            // Trait declarations declare no code; dropping them is safe.
            Item::Trait { .. } => {}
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

    Ok(Program {
        items,
        visibility: prog.visibility.clone(),
    })
}

/// `impl` is only supported for types whose values codegen can
/// already build and pass: integers, `bool`, `char`, `String`,
/// `Vec<i32|bool|String>` and `Box<i32|bool>`. Anything else is a
/// clear error, never a silent miscompile.
fn check_impl_target(
    target: &Type,
    structs: &HashSet<&str>,
    enums: &HashSet<&str>,
) -> Result<(), String> {
    match target {
        Type::Named(name, args) => match name.as_str() {
            "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "isize"
            | "usize" | "bool" | "char" | "String" => {
                if args.is_empty() {
                    Ok(())
                } else {
                    Err(format!(
                        "impl for type `{}` is not supported in v1.0",
                        type_to_string(target)
                    ))
                }
            }
            "f32" | "f64" => Err(format!(
                "impl for `{name}` is not supported in v1.0: floating-point values are not supported in codegen"
            )),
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
                                )
                    )
                {
                    Ok(())
                } else {
                    Err(format!(
                        "impl for type `{}` is not supported in v1.0; methods on `Vec` are supported for `Vec<i32>`, `Vec<bool>` and `Vec<String>` only",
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
                if structs.contains(name.as_str()) {
                    Err(format!(
                        "impl for struct `{name}` is not supported in v1.0: struct values cannot be built or passed in codegen; use free functions instead"
                    ))
                } else if enums.contains(name.as_str()) {
                    Err(format!(
                        "impl for enum `{name}` is not supported in v1.0: enum values cannot be built or passed in codegen; use free functions instead"
                    ))
                } else if args.is_empty() {
                    Err(format!("unknown type `{name}` in `impl` block"))
                } else {
                    Err(format!(
                        "impl for type `{}` is not supported in v1.0",
                        type_to_string(target)
                    ))
                }
            }
        },
        _ => Err(format!(
            "impl for type `{}` is not supported in v1.0; methods are supported for i32, bool, String, Vec<i32|bool|String> and Box<i32|bool>",
            type_to_string(target)
        )),
    }
}

/// How a method receives its `self`: by value, `&self`, `&mut self`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelfKind {
    ByValue,
    Ref,
    RefMut,
}

fn rewrite_stmts(stmts: &mut [Stmt], methods: &HashMap<String, (String, SelfKind)>) {
    for stmt in stmts.iter_mut() {
        match stmt {
            Stmt::Let { value, .. } => {
                if let Some(v) = value {
                    rewrite_expr(v, methods);
                }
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
        Expr::Block(stmts) => rewrite_stmts(stmts, methods),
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
