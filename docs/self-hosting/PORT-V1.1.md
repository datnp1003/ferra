# Ferra Step 2 — Port v1.1 into the Ferra-written compiler (docs/self-hosting/PORT-V1.1.md)

> Base lineage: `ferra-src-clean/` (clean rebuild). `ferra-src/`
> compiler code untouched; only test fixtures added under
> `ferra-src/loader_cases/`, `ferra-src/borrowck_cases/` and
> `ferra-src/typecheck_cases/` (the drivers reference those
> paths from the repo root; there is no `*_cases` dir in
> `ferra-src-clean/`).
> Rust compiler: v1.1, `cargo test` 190/190, local commit `523c531`.
> All docs in English. Nothing pushed to GitHub. `ferra-logo-final.png` untouched.
>
> Compiler source rule (bootstrap): the Ferra compiler source itself
> uses only the v1.0 language subset (no float literals, no traits,
> no generic methods in compiler code), so stage-1 (built by Rust)
> can build stage-2 and stage-2 can build stage-3 from the same source.
> The float prelude is data (a string constant parsed at compile time),
> not compiler code.

## Baseline (verified 2026-12-09, before porting)

- `cargo test`: 190 passed, 0 failed.
- Rust compiler gates: `tests/fib.fer` = 55, `examples/wc.fer` = `4 13 75`,
  `tests/traits.fer` = `21, (3, 4), 42, (6, 8), 42, (2, 4), HELLO, 2, 10`,
  `tests/floats.fer` runs correctly (see docs/design/V1.1-WORKLOG.md).
- `ferra-src-clean/clean-stage2` (v1.0 code) rejects all four v1.1 tests:
  - `tests/traits.fer`: `error: expected '>', found ':' at tests/traits.fer:67:13`
  - `tests/floats.fer`: `error: type 'f64' has no method 'to_string()'`
  - `tests/v11_methods.fer`: `error: impl for struct 'Point' is not supported in v1.0`
  - `tests/v11_dogfood.fer`: `error: expected expression, found 'return'`
- Clean-rebuild baseline test drivers (under clean-stage2): lexer 13,
  parser 32, loader/expand 43, typecheck 60, borrowck 50, IR 20 + 1
  documented difference, codegen-smoke 4, codegen 19 + 1 documented
  difference, driver 56. Total 293 pass + 2 documented differences.
  (HashMap djb2 vs FNV-1a in `--dump-ir` output.)

## Phase D — DOGFOOD items (v1.1 P1)

Status: DONE, verified 2026-12-09 under `/tmp/port-stage1`
(built by the Rust compiler from `ferra-src-clean/main.fer`,
1,868,587 bytes).

- [x] D1 parser: `return` as a match-arm body (desugars to a block
      holding the return statement; arm type `Never`).
- [x] D2 typecheck: `Never` is not an expected type — diverging `if`
      then-branch must not constrain the `else` branch; diverging
      match arms do not set the match type; all-diverging match = `Never`.
- [x] D3 `eprintln!` / `eprint!` (typecheck + IR + borrowck `expr_ty`),
      and driver `run` "built ..." notice to stderr.
- [x] D4 String ordering (`< <= > >=` on `String`/`&str`, either order):
      typecheck allows, IR `StrCmp` binop, `ferra_str_cmp` runtime helper.
- [x] D5 char arithmetic (`c - '0'`, `'a' + 1` -> `char`; int literal
      where `char` expected), `to_lowercase`/`to_uppercase` (String),
      `to_ascii_lowercase`/`to_ascii_uppercase` (char) via runtime helpers.
- [x] D6 `HashMap::keys()`, `String::lines()`, `String::clone()`.
- [x] D7 borrowck flow-sensitive moves across `if`/`match` branches
      (snapshot / restore / join of moved-state; maybe-moved counts
      as moved after the merge).
- [x] D8 `check_assignable` Field arm mirrors Index arm (field
      assignment through `&mut T` allowed, through `&T` an error) —
      needed by `&mut self` methods (Phase M), done here with D.

Verification (`/tmp/port-stage1`):

- `tests/v11_dogfood.fer`: exit 7; stdout AND stderr byte-identical
  to the same file built by the Rust compiler (`diff` clean).
- `panic!` probe: exit 101, output byte-identical to Rust.
- Ferra test drivers under port-stage1 (binaries built by
  port-stage1, then run): lexer 13/13, parser 32/32, loader/expand
  43/43, typecheck 60/60, borrowck 50/50, IR 20 + 1 documented
  difference, codegen-smoke 4/4, codegen 19 + 1 documented
  difference, driver 56/56. Total **293 pass + 2 documented
  differences — identical to the clean-rebuild baseline**.
- `--dump-ir` on a String-ordering probe, temp numbers normalized:
  the `main` IR matches the Rust compiler exactly; the only diff is
  the Rust-injected float prelude (`__ferra_f64_to_string`, expected
  until Phase F).

Fixes found while verifying D (both also fix pre-existing v1.0
Ferra-compiler bugs, not just v1.1 gaps):

- `eprintln!`/`eprint!` first passed `stderr=1` to `ir_lower_print`,
  but that parameter is the *panic* flag there: it emitted `IR_EXIT`
  and killed the program. `ir_lower_print` now mirrors Rust
  `lower_print` (trailing `PRINTNEWLINE` goes to the same stream),
  and `panic!` emits its own newline + `IR_EXIT` in `ir_lower_call`.
- `IR_EXIT` codegen reads slot `a` as a *literal* exit code, but the
  old panic tail passed a temp holding 101, so `panic!` exited with
  the temp's slot number (36 / 1 in probes) instead of 101. The
  `panic!` arm now emits `IR_EXIT` with literal `101`.
- Ferra borrow rule learned: never borrow the same `&mut` variable
  twice in one expression (e.g. two `parse_peek_code(t, &mut *st)`
  in one `&&`, or nested `ir_ty_vec(&mut *irt, ir_ty_string(&mut *irt))`);
  hoist into a local first. Hit in `parser_parser.fer` (D1) and
  `ir_lower.fer` (D6 `lines` arm).

## Phase M — generic methods + impl on structs/enums (v1.1 P3)

Status: DONE except the float-dependent parts of
`tests/v11_methods.fer`, which need Phase F (floats). Verified
2026-12-09 under `/tmp/port-stage1` (1,873,220 bytes).

- `expand_check_target` now allows f32/f64, `Vec<f32>`/`Vec<f64>`
  and concrete structs/enums (messages mirror Rust v1.1);
  generic `impl Pair<T>` still errors.
- Generic methods supported: the `tp_len > 0` rejection was
  removed; the method's type parameters already passed through
  to the generated free fn via `tp`/`ds`, which monomorphizes
  like a generic free fn.
- `test_loader_expand.fer`: **44 passed, 0 failed** (was 43:
  struct-impl / generic-method / float-impl rejections became
  success tests, plus a new generic-impl rejection test with
  fixture `ferra-src/loader_cases/expand_generic_impl.fer`).
- Float-free probe (struct `Point` with `&self`/`&mut self`/
  by-value `self` + generic `pick<T>`, enum `Shape` with
  `&self` + `match *self`, `impl i32` `choose<T>`/
  `pair_with<U, V>`, `impl Vec<i32>` `sum`): output
  `25, 4, 6, yes, 10, 4, 6, 4, true, 12, false, a, b, 200, x, 7, 10`
  — byte-identical to the Rust compiler on the same probe.
- `tests/v11_methods.fer` passes `check` under port-stage1;
  `build` fails only on floats (clean error at 11:5, the
  `norm2` f64 return) — the rest of the file needs Phase F.

Bug found while verifying M (pre-existing Ferra-compiler bug,
not a v1.1 gap): any `ir_ast_ty`-rejected type (f64, f32,
`Vec<Vec<i32>>`, ...) in a *method* signature or body made the
compiler panic with `index out of bounds` (exit 101) instead of
reporting the error — while the same type in a free fn errored
cleanly. Root cause (known B3 gap, already worked around in
`bc_node_file`): expand never extended `node_files` for the
nodes it creates, so `program_item_file` indexing the generated
fn's root went out of bounds when reporting the error. Fix:
expand now pushes the `impl`'s file index for each generated
fn node, and `tc_fail` / `program_item_file` /
`program_item_module` got the same bounds guard `bc_node_file`
uses (file 0 fallback) for the rewrite-created expression
nodes. All five ICE probes now report clean, located errors
(e.g. `type 'f64' ... at probe-fe.fer:2:5`).

## Phase T — real traits (v1.1 P4)

Status: DONE, verified 2026-12-09.

Plan (mirrors Rust `src/traits.rs` / `src/expand.rs` /
`src/typecheck.rs` / `src/borrowck.rs` / `src/ir.rs`, static
dispatch via monomorphization, no vtables):

- Parser: bounds `fn f<T: Trait>` / `T: A + B`. Type-param
  children layout becomes interleaved — per parameter
  `[name, n_bounds, b1, ...]` (bounds are trait-name `strs`
  indices); `tp_len` still counts parameters. Struct type
  params use the same layout with `n_bounds` always 0 (bounds
  are not parsed for structs, matching Rust). Readers updated:
  `tc_build_tp_list`, `ir_lower_generic_call`, `ast_print`
  (prints a bounded param as `"T: Show + Doubled"`).
- `types_ty.fer`: new `TC_DEF_TRAIT = 4`; new `ty_mangle_erased`
  (Ty -> erased mangle: every int width -> `i32`, every float
  -> `f64`, mirroring the existing erased mono names — the IR
  erases int width, so the trait fn name must too; the only
  divergence from Rust is the internal name for a non-`i32`
  int / `f32` target, invisible in program output).
- `modules_loader.fer`: `Program.trait_impls: Vec<i32>` — flat
  records per impl `[trait_str_idx, mangled_str_idx,
  n_methods, m1_str_idx, ...]` where `mangled_str_idx` is the
  erased mangle of the target (a `strs` entry). All three
  passes (typecheck, borrowck, IR) resolve by comparing their
  own erased mangle against the record.
- Expand: trait decls are KEPT (not dropped); trait impls
  validated (unknown trait, target check, duplicate impl,
  IR-collision for types sharing a machine representation,
  missing/extra methods, signature match after `Self`
  substitution, inherent/trait name collision, mangled-name
  collision) and desugared to `__trait_{Trait}_{mangle}_{method}`
  free fns with `Self` substituted by the target; impls
  recorded in `trait_impls` (carried over on re-expand for
  idempotence). Trait methods may not be builtin names.
- Typecheck: `tc_register_trait` (pass 2b, before fn
  signatures); bounds validated (`unknown trait ... in bound
  of type parameter ...`); bounds stored in fn-def slot 7 as a
  flat `[n_bounds, b1, ...]` list per type param; `Self` /
  `__Self` resolves via a new `TC_CK_SELF_TY` slot during
  trait-signature resolution; `tc_try_trait_call` in
  `tc_infer_call` before the final "no method" error (concrete
  via impls, type-param via bounds, self-kind checks, generic
  trait-method inference from non-receiver args). Reborrow
  collapsing in `Ref`/`RefMut` inference.
- Borrowck: `bc_resolve_trait_call` (base Move/Read/Write by
  self kind, args Move) + trait return type in `bc_expr_ty`
  (needed for chained calls like `x.doubled().show()`).
- IR: `ir_base_ir_ty` (type of a base expr without lowering;
  Ident/Field/Index/Deref, -1 otherwise) + `ir_try_lower_trait_call`
  (expr path, plus the lowered-temp fallback path for complex
  receivers; `&mut self` on a fallback receiver is an error,
  as in Rust) + call-from-temps for generic trait methods.
  Reborrow collapsing in `lower_ref`.

### Expand segfault — fixed 2026-12-09

Any trait impl with 2+ methods segfaulted (exit 139) at the
drop of the expanded `Program`, even though expand printed
success. Bisected with a Rust-built probe (`probe_expand.fer`,
removed after): load-only exits 0; 1-method impls clean;
2-method inherent impls clean; two 1-method impls of one
trait clean; missing/extra-method (error) paths clean.
`strace` showed `munmap` then `SIGSEGV` on the just-freed
page — a double free. Clearing `expanded.strs` did not help;
clearing `vis_names` did not help; the crash moved into
clearing `vis_modules`. Root cause: in the trait-impl branch
`modpath` was hoisted outside the per-method loop and
`vis_modules2.push(modpath)` MOVED the same `String` on every
iteration — the second push reused a moved value (the Ferra
borrow checker does not catch a moved `String` re-pushed in a
later loop iteration), so the buffer was freed twice at drop.
Fix: `vis_modules2.push(format!("{}", modpath))` (a copy per
method). The inherent path computes `modpath` fresh per
method and was never affected. After the fix all probes
(t13/t14/t15) and `tests/traits.fer` reach typechecking with
the expected "trait item reached the type checker" error
(typecheck registration not done yet), exit 1, no segfault.

### Typecheck — in progress 2026-12-09

- New ck slot `TC_CK_SELF_TY` (12, Ty index, -1 unset;
  `TC_CK_NSLOTS` 12 -> 13). `tc_resolve_type` Named arm:
  `Self` / `__Self` resolves to it when set (trait
  signatures only); otherwise `Self` is still an unknown type.
- `tc_build_tp_list` walks the interleaved tp layout
  (`[name, n_bounds, b1, ...]` per parameter); new
  `tc_build_tp_bounds` builds the flat `[n_bounds, b1, ...]`
  list per type param, stored in fn-def slot 7 by
  `tc_register_fn`. Bounds validated by
  `tc_check_fn_bounds` against the `TC_DEF_TRAIT` defs
  (`unknown trait ... in bound of type parameter ...`).
- `tc_register_trait` (pass 2b, before fn signatures):
  duplicate-method and self-kind checks, param/ret types
  resolved with `Self` -> dummy `i32` (errors only);
  `TC_DEF_TRAIT` def recorded. Pass 1 now allows
  `AST_ITEM_TRAIT` (only `AST_ITEM_IMPL` is still an
  internal error).
- `tc_try_trait_call` in `tc_infer_call` before the final
  "no method" error: concrete receiver via `trait_impls`
  (erased mangle from `ty_mangle_erased`) with the Rust
  ambiguity error; type-parameter receiver via the current
  fn's bounds (fn-def slot 7, walked by
  `tc_cur_tp_bounds`); self-kind checks (by-value receiver
  must not be a ref, `&mut self` needs a mutable place);
  signature resolved with `Self` -> receiver type; generic
  trait methods infer their type params from non-receiver
  args via `tc_unify_param` (`cannot infer type parameter
  ... for method ...` when missing).
- Reborrow collapsing in `tc_infer` `Ref` / `RefMut` arms
  (`&r` where `r: &T` is `&T`; `&mut r` where `r: &mut T`
  is `&mut T`, where `r: &T` is an error) and in
  `tc_check_mutable_place` (a variable whose type is
  `&mut T` is a mutable place, so `&mut self` methods can
  call other `&mut self` methods on `self`).

### IR — done 2026-12-09

- `ir_lower.fer`: `ir_base_ir_ty` / `ir_call_ir_ty` (type of
  an expr / call return type without lowering; -1 when
  unknown), `ir_lower_generic_call_temps` /
  `ir_lower_call_from_temps` (call by name from
  already-lowered temps, with `&Vec<T>` -> `&[T]`
  coercion), `ir_try_lower_trait_call` (expr path, plus the
  lowered-temp fallback path for complex receivers; `&mut
  self` on a fallback receiver is an error, as in Rust),
  hooked into `ir_lower_call`'s Field arm before the final
  "no method" error. Tp-walk fixes for the interleaved
  layout in `ir_lower_generic_call` and the mono-drain walk
  in `ir_lower`. `ir_lower_ref` Ptr reborrow arm.
- IR flaw found while inserting (fixed before first build):
  `ir_ast_ty` needs the lowering state (`st`, `errs`) for
  its own errors, which the type queries did not carry.
  Fixed by threading `st`/`errs` through `ir_base_ir_ty`
  / `ir_call_ir_ty` (15 + 1 call sites), adding
  `ir_ast_ty_noerr` (saves/restores `IR_ST_ERR`, truncates
  `errs` back via `ir_trunc_str`, returns -1 on failure),
  calling `ir_unify_arg` directly instead of a nonexistent
  `ir_unify_arg_noerr`, deleting the placeholder
  `ir_call_ir_ty_ret`, and using `fmeta[fi * 9 + 6] / 2`
  instead of a nonexistent `ir_fn_nparams`.
- Two Rust-behaviour gaps found by `tests/traits.fer`
  end-to-end (fixed, mirroring `src/ir.rs`):
  - `.to_string()` on `&i32` / `&bool` (e.g.
    `self.to_string()` in a `&self` method): the Ferra
    arm handled only `Ptr(String)`. Added the
    load-through-pointer case (`IR_LOAD` then
    `ferra_int_to_string` / `ferra_bool_to_string`).
  - Borrowing a temporary (`x.doubled().show()` borrows
    the inner call's result for the outer `&self` method):
    `ir_lower_ref` had no catch-all and errored "only
    variables can be borrowed". Added the Rust catch-all:
    lower the expr as a value, then `String` -> itself
    (`&str`), `Vec` -> slice view (or `AddrOf` when a
    `&Vec<T>` is expected), array -> `SliceOfArray`, else
    `AddrOf` -> `Ptr(ty)`.

### Borrowck — done 2026-12-09

- `types_typecheck.fer`: new pub accessor
  `tc_info_fn_tp_bounds(info, f, tp_name)` (bounds of a
  type parameter from fn-def slot 7, walked in parallel
  with the tp names in slots 5/6). First version had two
  `return out;` and was rejected by the Ferra borrow
  checker ("use of moved value `out`") — same trap as
  `tc_cur_tp_bounds`; rewritten with a single return and
  a `done` flag.
- `borrowck_borrowck.fer`: `bc_ast_ty_str_self` (AST type
  -> string with `Self` / `__Self` replaced by the
  receiver type string), `bc_trait_method_for` (resolves a
  method call to its trait method node, or -1; type-param
  receiver via the current fn's bounds, concrete receiver
  via erased mangle + `trait_impls`; ambiguity swallowed
  — the type checker already rejected it; no-impl-target
  types return -1), `bc_resolve_trait_call` (self kind
  0/1/2 or -1), `bc_trait_ret_ty` (trait method return
  type, for chained calls).
- `bc_check_call` Field arm: trait calls resolve by self
  kind — args always Move; by-value receiver Move,
  `&self` receiver Read, `&mut self` receiver Read +
  `bc_resolve_place` + `bc_check_place_intermediates` +
  `bc_check_place_roots` with `BC_USE_WRITE` (as for
  `.push_str()`). Falls through to the read treatment
  when it is not a trait call.
- `bc_expr_ty_call` Field arm: trait return type via
  `bc_trait_ret_ty` with `fname = ""` (concrete receivers
  only — no fn name is in scope in a type query, so a
  type-parameter receiver needs the current fn's bounds
  and stays unknown there; this only makes chained calls
  on type parameters imprecise, never a false error).

### Verification — 2026-12-09

- `/tmp/port-stage1` rebuilt (2,036,851 bytes, 2026-12-09
  05:05). `tests/traits.fer` builds and runs under it,
  output `21, (3, 4), 42, (6, 8), 42, (2, 4), HELLO, 2,
  10` — byte-identical to the same file built by the Rust
  compiler (`diff` clean).
- Error cases, messages byte-identical to Rust: missing
  method (`impl of trait ... does not implement method
  ...`), ambiguous method, unknown trait, IR-collision
  (i32+i64), unknown bound. One location difference:
  the ambiguity error is reported at the call site
  (5:39) while Rust reports the statement line, col 1
  (5:1) — message identical.
- Borrowck probes that the pre-fix port wrongly accepted:
  use-after-move through a by-value trait method now
  errors `use of moved value 'p' (moved at line 12)` at
  13:5 (Rust: 13:1); `&mut self` call while borrowed now
  errors `cannot assign to 'c' because it is borrowed`
  at 10:5 (Rust: 10:1). Column difference only — the
  Ferra checker reports the real column, Rust always
  col 1 (documented driver convention).
- Driver tests added (all pass under port-stage1):
  loader/expand 47/47 (was 44; +3 trait-impl error
  needles; the 2 stale v1.0 tests — trait-dropped and
  trait-impl-rejected — were updated to the v1.1
  expectations: trait kept, impl desugars to
  `__trait_Greet_i32_greet`), typecheck 63/63 (was 60;
  +valid-traits, +ambiguous, +unknown-bound), borrowck
  53/53 (was 50; +valid-traits, +use-after-move,
  +mut-while-borrowed). New fixtures:
  `ferra-src/loader_cases/expand_trait_missing.fer`,
  `expand_trait_unknown.fer`,
  `expand_trait_collision.fer`;
  `ferra-src/borrowck_cases/trait_use_after_move.fer`,
  `trait_mut_while_borrowed.fer`;
  `ferra-src/typecheck_cases/trait_ambiguous.fer`,
  `trait_unknown_bound.fer`.
- Other drivers re-run under the same port-stage1 build:
  lexer 13/13, parser 32/32, IR 20 + 1 documented
  difference, codegen-smoke 4/4, codegen 19 + 1
  documented difference, driver 56/56 — all match the
  clean-rebuild baseline. Total: 307 pass + 2 documented
  differences. (Baseline record states 293 + 2, but its
  own per-driver counts sum to 297 — a 4-count discrepancy
  in the baseline record itself. The +10 vs the baseline
  per-driver counts are the new Phase M/T tests: loader
  +4, typecheck +3, borrowck +3.)

## Phase F — floats (v1.1 P2)

Status: DONE 2026-12-09 (F1: IR + codegen only, no re-bootstrap).

What was ported into `ferra-src-clean/` (stage-1 at
`/tmp/port-stage1-float`, 2,074,755 bytes, built from
`main.fer` with the Rust compiler):

- IR: `Float` type (`IR_TY_FLOAT`), `FloatConst` /
  `FAdd` / `FSub` / `FMul` / `FDiv` / `FEq` / `FNe` /
  `FLt` / `FLe` / `FGt` / `FGe`, `IntToFloat` /
  `FloatToInt` / `FloatToFloat`, `NegFloat`.
- Lowering (`ir_lower.fer`): float literals, arithmetic,
  comparisons, unary negation (`-0.0` stays `-0.0`),
  casts (`as f64` / `as f32` / `as i32`), compound
  assignment (`+=` `-=` `*=` `/=`; `%=` is an error),
  printing / `format!` / `.to_string()` via the prelude,
  `Vec<f64>` / struct / tuple / `Option<f64>` /
  `Result<f64, String>` / `HashMap<String, f64>` /
  `[f64; N]` / `&[f64]` payloads, generic fns over floats
  (`idf(4.5)`), `f64` methods (`impl f64::doubled`).
  `Some`/`Ok`/`Err` payload checks now accept floats.
- Codegen (`codegen_x86.fer`, `codegen_codegen.fer`):
  SSE emission (`movsd`, `cvtsi2sd`, `cvttsd2si`,
  `cvtss2sd`/`cvtsd2ss`, `ucomisd` + `setcc`).
- Prelude: `expand_program` injects
  `__ferra_f64_to_string` (parsed from the Ferra source
  generated from `src/prelude.rs`, after the method
  rewrite, idempotently — a user fn of the same name
  wins). `loader_merge` is now public for that call.
- Typecheck: `HashMap<String, f64>` values allowed.
- Optimiser: float binops are never constant-folded.

Verified 2026-12-09 under the new stage-1 (all outputs
byte-identical to the Rust compiler):

- `tests/floats.fer`: stdout + stderr identical
  (3.75, `pi=3.14159`, NaN, `inf`/`-inf`, f32 artifact
  `0.10000000149011612`, `1e-9`, `-0`, `12.56636`).
- `tests/v11_methods.fer`: identical (incl. `norm2` = 25).
- `tests/traits.fer`: unchanged
  (`21, (3, 4), 42, (6, 8), 42, (2, 4), HELLO, 2, 10`).
- `tests/v11_dogfood.fer`: exit 7, stdout/stderr identical.
- Gates: `cargo test` 190 passed, 0 failed; fib = 55;
  `examples/wc.fer` = `4 13 75`; grep / wordfreq work.
- Ferra test drivers under the new stage-1: **308 passed
  + 2 documented differences, 0 failed** (baseline Phase T:
  307 + 2). Per driver: lexer 13, parser 32,
  loader/expand 47, typecheck 63, borrowck 53, IR 21 + 1
  diff (hashmap), codegen-smoke 4, codegen 19 + 1 diff,
  driver 56. The +1 IR pass is a new `float-lower` test
  (FAdd/FMul/IntToFloat/FGt/FEq + prelude call in
  `tests/floats.fer`). Driver expectations were updated
  for the injected prelude item (item counts/names,
  `dump-ast-impl-item-count-10`); the 18 IR oracles in
  `ferra-src/ir_oracle/` were regenerated from the
  current Rust compiler, and `test_ir.fer` /
  `test_driver.fer` strip the prelude fn from both sides
  of the oracle comparison (see below).

NOT ported (deliberate, with reason):

- **Exactly-rounded float literals** (>18 significant
  digits): `ir_parse_float_lit` keeps at most 18
  significant digits (trailing zeros stripped first);
  longer digit runs are truncated, so such literals can
  be a few ulps off (the Rust compiler parses them
  exactly). Short literals are bit-exact.
- **Float literals as IR `FloatConst` bit patterns**:
  the Ferra compiler has no float-to-bits operation, so
  literals are constructed at runtime (`mantissa as f64`
  scaled by powers of ten). Same values for short
  literals; the printed IR therefore differs from the
  Rust `--dump-ir` inside the prelude fn only.
- Nothing else: no float feature in `tests/floats.fer`
  or `tests/v11_methods.fer` was left unported.

## Re-bootstrap (ported compiler)

Status: DONE, verified 2026-12-09. All three stage binaries KEPT in
`ferra-src-clean/` (`/tmp/port-stage1` and `/tmp/port-stage1-float`
untouched).

| Binary | Built by | Wall time | Size (bytes) | `--version` |
|---|---|---|---|---|
| `port-stage1` | Rust compiler (`cargo run -q -- build ferra-src-clean/main.fer`) | 1.8 s | 2,074,755 | `ferra 1.0.0` |
| `port-stage2` | `port-stage1` | 2m14 s | 2,076,145 | `ferra 1.0.0` |
| `port-stage3` | `port-stage2` | 26.8 s | 2,076,145 | `ferra 1.0.0` |

Notes:

- `port-stage1` is byte-identical to `/tmp/port-stage1-float`
  (`cmp` exit 0) — the Phase F stage-1 rebuilt from the same source.
- `cmp port-stage2 port-stage3`: exit 0, byte-identical.
- `port-stage2` vs pre-port `clean-stage2` (1,823,882 bytes):
  differ, first differing byte 97; port-stage2 is **252,263 bytes
  larger** — expected (the ported compiler carries traits, floats,
  generic methods and the float prelude). No identity forced.
- fib built by port-stage2 vs port-stage3: `cmp` exit 0,
  byte-identical; both output `55`.

Fixtures, built and run under port-stage2 AND port-stage3
(all outputs byte-identical to the same file built by the Rust
compiler unless noted):

- `examples/hello.fer` = `hello, ferra`; `tests/fib.fer` = `55`;
  `tests/fizzbuzz.fer` = 100 lines; `examples/wc.fer` =
  `4 13 75` (built binary takes the file path directly, no `--`).
- `tests/traits.fer`: one value per line
  (`21`, `(3, 4)`, `42`, `(6, 8)`, `42`, `(2, 4)`, `HELLO`, `2`,
  `10`) — byte-identical to Rust.
- `tests/floats.fer`: stdout AND stderr byte-identical to Rust
  (3.75, `pi=3.14159`, NaN, `inf`/`-inf`, f32 artifact
  `0.10000000149011612`, `1e-9`, `-0`, `12.56636`).
- `tests/v11_methods.fer`: byte-identical to Rust (incl. `norm2` = 25).
- `tests/v11_dogfood.fer`: exit 7, stdout AND stderr
  byte-identical to Rust.
- `examples/grep.fer`: `-c ferra` = 1, `-i ferra` = 5 lines.
  `examples/wordfreq.fer`: top 3 = `5 is`, `4 and`, `3 ferra`.

Gates:

- `cargo test`: **190 passed, 0 failed**.
- Ferra test drivers under port-stage2 (binaries built by
  port-stage2, run from the repo root): lexer 13, parser 32,
  loader/expand 47, typecheck 63, borrowck 53, IR 21 + 1
  documented difference, codegen-smoke 4, codegen 19 + 1
  documented difference, driver 56. Total **308 passed + 2
  documented differences, 0 failed — exactly the Phase F1
  baseline** (the 2 diffs are the same HashMap djb2 vs FNV-1a
  `--dump-ir` difference). Build times 0–37 s per driver
  (test_ir 37 s, test_codegen 23 s, test_driver 23 s).

Note (not a gate): the old v1.0 shell harness
`ferra-src/check_driver_outputs.sh` reports 13 matched / 9
mismatched, but all 9 failures are the frozen v1.0 binary
`ferra-src/stage1-ferra` vs the Rust v1.1 CLI — the `check`
ok line now says "parsed 2 items" (float prelude injected)
vs v1.0's "parsed 1 items", `--dump-ir` / `--dump-ast` now
include the prelude, and the v1.0 stage-1-built `test_driver`
fails its two `dump-ir` oracle tests against the regenerated
v1.1 oracles. The harness's 3 `driver_out` checks — binaries
built by the port-stage2-built driver — all MATCH. Its
`s1-dump-tokens` FAIL is a harness artifact: the identical
command run manually (bash and sh) produces the correct
13-line output, and `port-stage2 --dump-tokens` matches the
Rust `test_lexer` output exactly. The harness is stale for
v1.1 and was not updated; no ported-compiler gate depends
on it.

## NOT ported (deliberate, with reason)

- (none yet)
