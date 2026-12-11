# Port v4.0.0 ("A more expressive language") into the Ferra-written compiler

> Status: **done and verified** (2026-12-11).
> Base lineage: `ferra-src-clean/` (v3.4.0 port, local HEAD `cffcd47` at
> start; see §6).
> Rust compiler: v4.0.0 feature-complete (design doc
> `docs/design/V4.0.md`; `cargo test` 518/518).
> All docs in English. Nothing pushed to GitHub.
>
> The Ferra-written compiler emits Linux x86-64 direct ELF only — no
> `--emit-asm`, no `--target` macOS/Windows/ARM64 (`driver.fer` header).
> So this port covers only the Linux x86-64 direct-ELF path; the
> macOS/Windows/ARM64 work in the Rust compiler (dyn vtables and
> Condvar in all three emitters) has no Ferra counterpart. The port
> gate is the same as v3.1 (§10.3 of the v3.1 port doc): re-bootstrap
> stage-2 vs stage-3 byte-identical, fixtures byte-identical under the
> Rust compiler and port-stage3, negative tests producing the same
> errors under both compilers.

## 0. Baseline and outcome (measured in this run)

| Check | Result |
|---|---|
| `cargo test` | **518/518 pass** (495 unit + 7 http_e2e + 9 lsp_sessions + 7 registry_e2e) |
| Local HEAD at start | `cffcd47` (v3.4.0; `cargo test` 497/497) |
| Local HEAD at end | port chunks A–G (see §6) + this doc |
| Re-bootstrap | port-stage1 (4,785,238 bytes, 4.375 s, built by Rust compiler) → port-stage2 (4,785,542 bytes, 37.468 s) → port-stage3 (4,785,542 bytes, 3 m 26.701 s); **stage-2 vs stage-3 byte-identical** (`cmp` exit 0, SHA-256 `16011c4b542e335b8bdb485817bc05a7a357e7ec175159b3989b6765ff1bf6c4`), both `ferra 3.4.0` (version not bumped yet); stage-3 kept at `ferra-src-clean/port-stage3`. `clean-stage1` rebuilt too (4,785,238 bytes, `ferra 3.4.0`, byte-identical to port-stage1) |
| fib / wc | 55 / 4 13 75 under port-stage3; fib built by stage-2 vs stage-3 byte-identical |
| threads spawn / mutex | 5050 / 4000 under port-stage3 |
| channels mpsc / pipeline | 1000 / 110 under port-stage3 |
| threads_alloc | `22000 22000` under port-stage3 (ELF emitter); `22000 22000` under the Rust compiler with `--emit-asm` (the Ferra compiler has no `--emit-asm` by design) |
| package wc | 4 13 75 under port-stage3 (project mode, e2e `t3-p-wc`) |
| Test drivers under port-stage3 | parser 33/33, manifest 45/45, registry 11/11, resolve 32/32, loader-project 26/26, typecheck 63/63, borrowck 53/53, ir 22 + 1 documented diff, codegen 19 + 1 documented diff, driver 94/94, fmt 243/243, json 79/79, analysis 31/31, lexer 13/13, loader-expand 47/47 |
| E2E harness (`check_port_e2e.sh`) | **106/106** under port-stage3 (81 pre-existing + 25 new v4.0 cases); **106/106** under `clean-stage1` (default `FERRA_BIN`) |
| LSP harness (`check_lsp.sh`) | **60/60** under port-stage3 (invoked as `check_lsp.sh <binary> lsp` — the `lsp` subcommand is a required prefix arg; without it the binary runs as the plain CLI and the frame reader fails on its output) |
| `ferra fmt --check` | Clean on `examples/` + `tests/*.fer` under the Rust compiler |
| v4.0 fixtures under port-stage3 | All 10 build and run with the Rust-expected outputs: async_basic `40 42 7`, async_two `42`, async_sleep `slept zero`, dyn_basic `42 HELLO 7 7 42`, dyn_mut `1 2 2`, traits_assoc `0 1 2 none 100 10`, traits_default `hello, 42` / `hi, 7`, traits_generic_method `7 x`, condvar_basic `1 1 1`, impl_trait_basic `142` |
| v4.0 negatives under port-stage3 | All 18 Rust negative cases match (same error text; columns differ — the port convention strips locations in the e2e harness via `run_case_noloc`) |

## 1. What the port covered

| Area (docs/design/V4.0.md) | Rust side | Ferra side |
|---|---|---|
| AST kinds + parser: `async fn`, `.await`, `dyn Trait`, `impl Trait`, assoc types/consts, default bodies, generic trait methods | `src/ast.rs`, `src/parser.rs` (commits `527f65a`, `9ab49b1`) | `ast_ast.fer`, `parser_parser.fer` (commit `e48f54d`) |
| Expand: assoc validation, default-body synthesis, async fn rename to `__async_body_*`, `Concrete::NAME` substitution, trait-impl record extension | `src/expand.rs` (commit `527f65a`) | `expand_expand.fer`, `modules_loader.fer` (commit `4822f42`) |
| Typecheck: Ty kinds, resolve, `register_trait`, assoc subst, async/dyn/Condvar/impl Trait call sites | `src/typecheck.rs` (commits `527f65a`, `9ab49b1`) | `types_ty.fer`, `types_typecheck.fer`, `modules_loader.fer`, `driver.fer` (commits `2416c7c`, `c2d42fc`) |
| Borrowck + modules + analysis: Await arms, dyn/impl Trait type rewrite | `src/borrowck.rs`, `src/modules.rs`, `src/analysis.rs` (commit `9ab49b1`) | `borrowck_borrowck.fer`, `modules_loader.fer` (commit `7be889c`) |
| IR lowering: new IrTy kinds, dyn coercion, async calls, trait-call dyn intercept, assoc subst, impl Trait rets | `src/ir.rs` (commit `04a8242`) | `ir_ir.fer`, `ir_lower.fer`, `ir_opt.fer` (commit `52b9ad3`) |
| End-of-lowering synthesis: async trampolines, sleep body, dyn drop fns, vtables | `src/ir.rs` (commit `04a8242`) | `ir_lower.fer` (commit `9891794`) |
| Codegen: VTableAddr/DynCall instrs, vtable rodata + init, dyn drop, Condvar runtime (direct-ELF path) | `src/elf.rs`, `src/codegen.rs`, `src/arm64_emit.rs` (commit `04a8242`) | `codegen_codegen.fer`, `codegen_runtime.fer`, `ir_lower.fer` (commit `3c49545`) |
| E2E tests (Rust side) | `tests/*.fer` fixtures + 5 negative-test fns in `src/main.rs` (commit `80f864a`) | `ferra-src-clean/check_port_e2e.sh`, 25 new v4.0 cases (this chunk) |
| ARM64/macOS/Windows emitters | `src/arm64_emit.rs` (dyn + Condvar rejection), `src/elf.rs`, `src/codegen.rs` | **No counterpart** — the Ferra compiler emits Linux x86-64 only |

**Bootstrap constraint (held throughout):** the Ferra compiler's own source
must be compilable by the pre-port stage-1, so port code is written in
plain v3.4 Ferra only — it implements v4.0 features but never uses them.
Ferra language pitfalls hit while porting (all now in the port notes):
the const table holds i32 only; integer literals must fit i64; never
take `&` of a tuple field / struct field / match-bound variable (copy
out first); `Vec<String>` has no `is_empty()` (use `.len()`); the
borrow checker rejects two `&mut` reborrows of the same variable in
one `&&` condition or one call expression — bind to locals first; the
borrow checker needs a single return point for moved values (multiple
`return out;` of the same Vec is rejected — restructure with a
flag/wrapper `if`); **new in v4.0: an `if`/`else if` chain whose
condition borrows `&*x` and whose body borrows `&mut *x` is rejected —
use separate `if`s with a `done` flag** (hit in the IR Assign arm,
chunk E).

## 2. Bugs found during the port

### 2.1 Kind word loaded from the box, not the vtable (chunk F)

**Symptom.** After chunk F, `dyn_basic` under stage-1 printed `42`
then bus-errored on `print_it(String::from("hello"))`, and `dyn_mut`
printed its values then segfaulted on drop — the same two symptoms
the Rust side had shown before its kind-word fix, but for a different
reason.

**Diagnosis.** The vtable layout is `[kind, drop, method_0, ...]`
(kind 1 = `String`, 0 = everything else; see design doc §8.2).
`ir_try_lower_dyn_call` loaded the kind word with `LoadOff kind_t,
box_temp, 0` — but the box's slot 0 is the vtable pointer (a huge
address, never == 1), so a `String` receiver always took the kind-0
path (`box + 8`) and the method dereferenced garbage. The Rust
`--dump-ir` for the minimal case showed `t2 = *(t1 + 0)` where
`t1 = *t0` (the vtable) — the kind comes from the vtable, not the box.

**Fix (commit `3c49545`).** One line in `ir_lower.fer`: load the kind
from `vt` (`LoadOff kind_t, vt, 0`). After the fix all 10 fixtures
pass under stage-1. **Port rule added:** the kind word lives in the
vtable; the box holds only `[vtable_ptr, data]`.

### 2.2 Async name read from the wrong string arena (chunk C part 2)

**Symptom.** Stage-1 panicked with a bare "index out of bounds" (no
location) when checking a program with 3 plain async fns, or 2 async
fns using `sleep`; 2 plain async fns were fine. Main calling them or
not was irrelevant.

**Diagnosis.** `tc_register_fn` read the async name as
`ss[p.async_fns[ai]]`, but `Program.async_fns` stores indices into
`p.strs`, not `ss`. With enough async fns the strs index exceeded
`ss.len()` and the panic fired. Bisect: 2 plain async fns fine
(`ab13`), 3 plain async fns panic (`ab12`), 2 sleepers panic
(`ab11`).

**Fix (commit `c2d42fc`).** Read the name as
`p.strs[p.async_fns[ai]]`. **Port rule added:** `async_fns` pairs are
`[name_strs_idx, body_node_idx]` — never index `ss` with them.

### 2.3 Ferra-port Let arm declared variables with the value's type (chunk E)

The same latent bug the Rust side had (found by the fixtures, fixed in
`80f864a`): the IR Let arm declared the variable with the VALUE's
type, not the annotation's — so `let mut d: dyn Counter = 0;`
lowered `d` as `i32` and `d.inc()` resolved concretely, never
exercising the dyn path. Fixed in chunk E by the Let-arm dyn
coercion (commit `52b9ad3`): after the slice early-return and the
`ak == vk` adjustment, a Dyn annotation coerces the value and the
variable is declared Dyn. The same latent pattern may exist in other
lowering paths that re-derive types from values — e.g.
`ir_lower_call_from_temps` arg types come from the caller, which is
correct there.

## 3. Known divergences (asserted, not diffed vs Rust)

- **`attach_impl_concrete` is not ported.** The concrete type is
  recorded in `ProgramInfo.impl_trait_concrete` for IR lowering, and
  the checker falls back safely without it (conservative-false Send
  for impl Trait values, dummy i32 Self for trait calls on impl-Trait
  receivers). Threading the map through the whole `tc_infer` chain
  (~20 functions) was judged disproportionate; only
  `tc_check_program` / `tc_check_fn` needed the map.
- **`tc_unify_param` mirrors Rust's swapped-arg fallback.** A generic
  fn with a `dyn` param called with a concrete value is REJECTED by
  the Rust compiler too (verified 2026-12-11: `fn take<T>(x: T, d: dyn
  Show)` called as `take(1, 2)` → Rust error "argument has wrong
  type: expected `dyn Show`, found `i32`"); the Ferra behaviour
  matches.
- **No `resolve_ast_ty` equivalent in the Ferra borrowck.** Cast
  target types are never resolved to a Ty there — the Cast arms just
  return the inner's type / check the inner in Read ctx — so the
  Rust Dyn/ImplTrait-in-cast arm has nothing to mirror.
- **Analysis needs no change.** It reads flat AST nodes (children
  lists), and the v4.0 assoc items live in node slots
  (`a`/`b`/`c`/`d`/`i0`), not the children list.
- **Assign to a `dyn` struct field is not coerced** (Ident targets
  only). A concrete value assigned to a `dyn` struct field would
  store the raw value where a box pointer is expected. No fixture
  covers it.
- **`ir_add_assoc_subst` skips assoc defs it cannot resolve**
  (generic-impl edge case — the def may mention the impl's own type
  params, which the caller's subst cannot resolve; the use site then
  reports "unknown type 'T::Item'").
- **`call_names` is reused as the per-instruction string table for
  the VTableAddr trait name** (its "one entry per CALL row" doc
  invariant is now "one entry per CALL/FNADDR/VTABLEADDR row"); the
  vtable list itself is recovered at the end of lowering by scanning
  `ins` for `IR_VTABLEADDR` rows, and `called_async` /
  `used_future_sleep` by scanning `cnames` for `__async_tramp_`
  prefixes — this avoids threading new mutable state through the
  ~30-param lowering call chain.
- **Deterministic first-use/program order instead of Rust's sorted
  order in `ir_synth_v40`.** Trampolines are synthesized in program
  order, vtables and dyn drop fns in first-use order. Only
  determinism matters for the bootstrap gate.
- **Generic trait-method / generic free-fn call sites do NOT
  validate that the inferred type satisfies the method's bounds**
  (same as the Rust side — `unify_param` only records the
  substitution); a non-implementing inferred type fails later at
  monomorphization, not with a clean call-site error.
- **Project-mode assoc consts (`Concrete::NAME`):** the loader leaves
  the use-site ident unchanged and the impl target is mangled, so
  the expand substitution misses and typecheck reports an unknown
  variable — a clean error, not a miscompile; single-file mode works.
- **Tuple-element dyn coercion:** IR lowering handles it (per-element
  expected types), but the typechecker's LetTuple check uses
  `types_match_c` on the whole tuple, which does not recurse the dyn
  coercion into tuple elements — `let (a, b): (i32, dyn Show) =
  (1, 2);` is likely rejected by the typechecker. No §9 fixture
  covers it.
- **Condvar on macOS ARM64 is a compile error** in the Rust compiler
  (design §6.4); the Ferra compiler has no ARM64 target, so there is
  nothing to mirror.
- **Dyn on ARM64 is implemented in the Rust compiler** (`arm64_emit.rs`
  vtable init + drop + dyn call); the Ferra compiler has no ARM64
  target, so there is nothing to mirror.
- **The `clean-stage1` vs `port-stage1` pair are byte-identical builds
  of the same sources; `clean-stage*` is the canonical clean-rebuild
  lineage, `port-stage*` the per-version port lineage.**

## 4. Async mechanism (deliberate decision, carried from the design doc)

v4.0 futures are **eager thread-backed tasks**, NOT a state-machine /
cooperative executor (design doc §1.5). Calling an async fn spawns an
OS thread running the body via the v3.2 `spawn` machinery; `.await` /
`block_on` joins it. `block_on` is the single executor entry point.
Each live future costs one OS thread; 10k simultaneous connections
still need 10k threads. The state-machine transform is named future
work, explicitly deferred. The async-vs-threaded echo gate guards
against regression, since async uses the same threads underneath —
the measured numbers are in `docs/releases/RELEASE-v4.0.0.md`, not
here. Do not silently reframe async as cooperative in later docs.

## 5. What remains (not in v4.0)

- Async in freestanding/kernel code (compile error), generators /
  coroutines as a separate feature, multiple executors in std.
- `Box<dyn Trait>`, `&dyn Trait`, `dyn + Send`, `Vec<dyn Trait>`,
  downcasting, dyn with associated types, assoc-type defaults,
  non-i32 assoc consts, const generics, supertraits, trait aliases,
  qualified-call syntax, `impl Trait` in argument position,
  `Condvar::wait_timeout`, Mutex poisoning observability, thread
  pools, `fetch_add`, `[features]`.
- B8 (send-on-closed channel panics instead of returning `Result`)
  still open for Dat's decision.
- macOS Intel channel wait/wake bug (found in v3.3) still open.
- v3.2.0 / v3.3.0 / v3.4.0 remain unpublished; Dat decides publish
  order — the v4.0.0 release notes carry that decision point forward.

## 6. Commits (local only, not pushed)

| Commit | What |
|---|---|
| `527f65a` | v4.0: design doc + Rust frontend (async/dyn/assoc/defaults/generic trait methods/Condvar/impl Trait) |
| `9ab49b1` | v4.0: borrowck/modules/analysis frontend updates (await, dyn/impl Trait types) |
| `04a8242` | v4.0: IR lowering + codegen for async/dyn/assoc/Condvar/impl Trait (all three emitters) |
| `80f864a` | v4.0: fixtures + tests for every feature, and the bugs they found (incl. the dyn vtable kind word) |
| `e91eae4` | v4.0: async + threaded echo servers and the §9.5 measurement harness |
| `e48f54d` | v4.0 port chunk A: AST kinds + parser |
| `4822f42` | v4.0 port chunk B: expand (assoc types/consts, default bodies, generic trait methods, async fn rename) |
| `2416c7c` | v4.0 port chunk C (part 1): typecheck — Ty kinds, resolve, register_trait, assoc subst |
| `c2d42fc` | v4.0 port chunk C (part 2): typecheck — async/dyn/Condvar/impl Trait call sites (§2.2 fix) |
| `7be889c` | v4.0 port chunk D: borrowck Await arms + modules dyn/impl Trait rewrite |
| `52b9ad3` | v4.0 port chunk E: IR lowering (async/dyn/assoc/Condvar/impl Trait; §2.3 fix) |
| `9891794` | v4.0 port chunk E4: end-of-lowering synthesis (trampolines, sleep body, dyn drops, vtables) |
| `3c49545` | v4.0 port chunk F: codegen for dyn/Condvar (direct-ELF path; §2.1 fix) |
| (this chunk) | v4.0 port chunk G: e2e harness v4.0 cases (25) + re-bootstrap + this doc |

## 7. Version bump and release

Not done in this chunk: the version is still `3.4.0` everywhere
(`Cargo.toml`, SPEC header, README, Ferra driver version strings).
Bump to `4.0.0` only after this port verification (this doc), per the
version-work skill — then write `docs/releases/RELEASE-v4.0.0.md`.
