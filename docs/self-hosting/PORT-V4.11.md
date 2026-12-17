# Port record — v4.11.0 closures in the Ferra-written compiler

> Gaps batch part 3, 2026-12-16. Local commits on
> `ferra-gaps-v4.11`, not pushed, not released. Design:
> `docs/design/V4.11.md`. Release notes:
> `docs/releases/RELEASE-v4.11.0.md`.

## What was ported

The full v4.11 closure feature, mirroring the Rust compiler:

- `ast_ast.fer`: `AST_EXPR_CLOSURE` (27) and `AST_TYPE_FN` (209)
  arena nodes, type rendering/mangling.
- `types_ty.fer`: `TY_FN` (20), structural equality, single-slot,
  substitution, display/mangle (incl. erased).
- `parser_parser.fer`: `fn(T, U) -> R` types; closure literals in
  operand position (`|x|`, `||`, annotations, `mut`, `_`, optional
  `-> R` with block body).
- `expand_expand.fer`: `collect` as a builtin method, closure/fn
  arms in every walker (rewrite, clone with fresh ids, Self/trait
  substitution), deterministic closure-id assignment after prelude
  injection (scan-all, preserves ids on re-expansion, so the
  driver/typechecker/IR expansions agree).
- `modules_loader.fer`: fn-type rewriting, closure rewriting
  (parameter/return annotations + body), closure parameters in
  bound-name collection (incl. container recursion), and bare fn
  names used as values mangling like calls (bare and qualified).
- `types_typecheck.fer`: closure records threaded through the
  checker into `ProgramInfo.closures` (flat
  `[id, body, ret_ty, line, nparams, ncaptures, params...,
  captures...]`), capture flag on scope variables, free-variable
  analysis, inference (annotation / expected / adapter context /
  generic deferral), callable checking for adapters/`sort_by`/
  `collect`, fn-value calls (variable, literal, struct field,
  index/call/block/deref callee), bare-fn coercion, Send/Sync
  rejection, closure equality rejection.
- `borrowck_liveness.fer` + `borrowck_borrowck.fer`: closure
  bodies checked as their own unit in both passes (seq alignment
  preserved; variable ordinals restart per closure under the
  `{fn}#closure{id}` name the typechecker records), capture
  move/read at the literal, capture guards (move-out, field,
  match, for, returning `&capture`), adapter-source capture
  rejection, fn-value call handling.
- `ir_ir.fer`: `IR_TY_FN` (33), `IR_DROP_CLOSURE` (11).
- `ir_lower.fer`: Ty/AST fn-type conversion, `Vec<fn>` element
  env drops (incl. truncate/clear and index assignment),
  `Box<fn>`/`Option<fn>`/`Result<fn, _>` payloads, closure
  literal + bare-fn wrapper environment construction, fn-value
  calls via `DynCall` with the env as hidden first argument,
  callable abstraction for adapters/`collect`/`sort_by`,
  expected-type plumbing (fn tail, assignment, push/insert,
  `vec!`, `Box::new`, fold init), and end-of-lowering synthesis
  of `__closure_{id}`/`__closure_{id}_drop` and
  `__fnwrap_{name}`/`__fnwrap_{name}_drop` by scanning
  `call_names`, interleaved with the monomorphisation drain
  (closure bodies may queue monos and reference further
  closures; mono bodies may contain closures).
- `codegen_runtime.fer`: `ferra_closure_drop` helper, hosted and
  freestanding.
- `ir_opt.fer`: `__closure`/`__fnwrap` added to the inliner
  keep-alive prefixes. `analysis_analysis.fer`: Vec
  `map`/`filter`/`fold`/`collect` completions.

No new syntax was needed to write the port: the Ferra-written
compiler itself uses no closure literals, so the self-hosting
rule holds trivially for the new syntax (it is implemented with
existing Ferra only).

## Verification (measured)

- Stage1 (built by the Rust compiler) builds
  `tests/closures.fer`; output identical to the Rust compiler
  (direct and `--emit-asm`) and to stage2.
- Error spot-checks under stage1 match the Rust messages
  (use-after-move capture, wrong arity, move-out of capture,
  adapter-source capture, closure to `thread::spawn`).
- fib 55, wc `4 13 75`, threads_spawn 5050, threads_mutex 4000
  under stage1.
- Re-bootstrap after the 4.11.0 version bump: stage2 == stage3
  byte-identical, 6,995,664 bytes, SHA-256
  `b32a84fb3f7260322713cad0ea728787e4882f4360c5396809d832df21166dde`; `ferra 4.11.0` from both compilers. (Peak RSS
  of the stage builds measured ~4.3 GB; on this shared host the
  first attempts were OOM-killed at ~3.2 GB available — the
  pre-port baseline OOM-killed identically, so this is host
  headroom, not a port regression.)
- Rust gates: bin 570/570; integration serial dns 2 / json 2 /
  regex 2 / registry 8 / ui 10 / lsp 17 / tls 25, http 8/9
  (`fmt_check_new_files`, pre-existing), crypto 10/12
  (`crypto_basic`/`_asm` OOM, pre-existing).
