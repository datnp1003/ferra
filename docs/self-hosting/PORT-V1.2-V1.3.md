# Port v1.2 (threads) + v1.3 (channels) into the Ferra-written compiler

> Status: **implemented — phases P1–P7 done and verified 2026-12-09** (see
> §0.4). Gap assessment below is unchanged; the implementation notes in §0.4
> record what was built, the verified numbers, and the deviations.
> Base lineage: `ferra-src-clean/` (clean rebuild, v1.1 port).
> Rust compiler: v1.3.0 feature-complete (`src/typecheck.rs`, `src/borrowck.rs`,
> `src/ir.rs`, `src/elf.rs`, `src/codegen.rs`).
> All docs in English. Nothing pushed to GitHub. `ferra-logo-final.png` untouched.
> `Cargo.toml`, `ferra.toml`/manifest code and v2.0 files were not touched.
> Nothing committed yet — the coordinator commits after re-bootstrap (P8).

## 0. Baseline (measured in this run)

| Check | Result |
|---|---|
| `ferra-src-clean/clean-stage2 --version` | `ferra 1.2.0` |
| `clean-stage2 check tests/threads_spawn.fer` | `error: unknown function 'std::thread::spawn' at tests/threads_spawn.fer:12:13`, exit 1 |
| `clean-stage2 check tests/channels_basic.fer` | `error: expected identifier, found '(' at tests/channels_basic.fer:13:9`, exit 1 |
| `cargo test` / `cargo build` in this working tree | **FAIL to compile** — see §0.1 |

The two Ferra-side rejections were re-verified by running `clean-stage2` directly;
they match the brief exactly. The first failure is a *type-checker* rejection
(`spawn` is parsed fine — it is a path call — but unknown); the second is a
*parser* rejection (`let (` has no tuple-pattern branch yet).

### 0.1 The Rust gates cannot currently be re-verified — parallel v2.0 tree does not compile

`cargo build` and `cargo test` both fail with the same three errors, all in
`src/modules.rs` (not in thread/channel code):

```
error[E0063]: missing fields `display_names`, `package_names` and `pkg_deps`
  in initializer of `ast::Program`            --> src/modules.rs:38
error[E0063]: missing field `package` in initializer of `ast::ItemVis`
                                              --> src/modules.rs:111, 125
```

Cause: the parallel v2.0 coordinator's uncommitted changes to `src/ast.rs`
added fields to `Program` (`display_names`, `package_names`, `pkg_deps`) and
to `ItemVis` (`package`) without updating the struct literals in
`src/modules.rs`. (`git status` also shows uncommitted `src/expand.rs`,
`src/main.rs`, `src/parser.rs` and untracked `docs/design/V2.0.md`, `src/lockfile.rs`,
`src/manifest.rs`, `src/resolve.rs`.) The brief's "cargo test 237/237" figure
is therefore **stale relative to the tree as found**; the last committed state
was 220/220 (`.agents/plan.md`). The port implementer must re-establish the
Rust gates (`cargo test`, fib 55, wc `4 13 75`, threads_spawn 5050,
threads_mutex 4000, all §7 channel fixtures) from a compiling tree before
treating any Rust behaviour as ground truth, and must not touch the v2.0
files to do it — that is the v2.0 coordinator's tree to fix.

### 0.2 Method

For every feature below: (a) what the Rust compiler does, with file +
function + exact error strings; (b) what the Ferra-written compiler does
today, verified by reading the Ferra source (a `grep` returning only the
English words "channel" (first-error channel) and "threaded" (locals threaded
as `&mut` params) counts as **absent**); (c) the exact Ferra files/functions
that must change. Gaps are labelled `G01…` and indexed in Appendix A.

Headline result: **the Ferra-written compiler has zero thread/channel
support.** No `spawn`/`Mutex`/`channel` name exists anywhere in
`ferra-src-clean/*.fer` as a language feature. The parse of
`std::thread::spawn(...)` works (it is an ordinary path call); everything
after parsing is missing. The port is therefore a full vertical slice through
all five compiler layers (parser → typecheck → borrowck → IR → codegen),
plus runtime helpers and the driver version string.

### 0.3 What is NOT needed

- No lexer change. `std::thread::spawn`, `Mutex::new`, `channel`, `lock`,
  `join`, `send`, `recv`, `clone` are all ordinary identifiers/paths the
  lexer and parser already handle.
- No `expand` change for threads/channels themselves (only the `LetTuple`
  value-rewrite arm, G27). Method desugaring already walks call values.
- No prelude injection (unlike floats in PORT-V1.1 Phase F): no helper
  function needs to be injected as Ferra source.
- No `--emit-asm` mirror: the Ferra driver rejects `--emit-asm`
  (`driver.fer:336-337`, "direct ELF is the only backend"), so the Rust
  `src/codegen.rs` mirror (libc `malloc`/`free` helpers, Windows
  `CreateThread`/`SRWLOCK`/`CONDITION_VARIABLE`) has **no Ferra counterpart**.
  Only the direct-ELF path is ported.
- No Windows target: the Ferra compiler has no `--target` flag at all.
  Windows threads/channels stay Rust-compiler-only.
- No `src/*.rs` change: the Rust side is complete for v1.2+v1.3.
- No change to the compiler's own language subset: the Ferra compiler source
  is compiled by the Rust compiler into stage-1, so it may use any v1.3
  feature; it just does not need to (it uses no threads/channels itself).

### 0.4 Implementation status — phases P1–P7 done, 2026-12-09

Worked in `ferra-src-clean/*.fer` only (plus `docs/self-hosting/PORT-V1.2-V1.3.md` itself).
Stage-1: `/tmp/port12-stage1`, **2,234,731 bytes**, `--version` reports
`ferra 1.3.0`. `cargo test` **274/274** pass. (The §0.1 note about the
parallel v2.0 tree not compiling is stale — the v2.0 coordinator has since
fixed it; the Rust gates were re-verified from a compiling tree.)

- **P1 — predicates** (`types_ty.fer`, `types_typecheck.fer`): `ty_is_copy`
  now returns true for `Mutex` only; new `ty_is_single_slot` and
  `ty_mutex_inner_ok`; `tc_ty_is_send` / `tc_ty_is_sync` (struct/enum-aware,
  generic-struct substitution via `ty_subst`, recursion depth-capped at 16)
  and `tc_payload_error` with a context flag (0 = spawn arg, 1 = spawn
  return, 2 = channel payload) returning the exact Rust message or `""`.
- **P2 — typecheck arms** (`types_typecheck.fer`): `tc_resolve_type` arms for
  `Mutex`/`MutexGuard`/`JoinHandle`/`Sender`/`Receiver`; `tc_infer_call`
  Ident arms for `Mutex::new`, `std::sync::mpsc::channel`,
  `std::thread::spawn`; Field arms for `lock`/`join`/`send`/`recv`, and
  `clone` extended to `Sender<T>`; DEREF arm for `MutexGuard<T>` (returns
  the protected type).
- **P3 — tuple destructuring** (`ast_ast.fer`, `parser_parser.fer`,
  `ast_print.fer`, `expand_expand.fer`, `modules_loader.fer`,
  `types_typecheck.fer`): `AST_STMT_LET_TUPLE` (names in `children`,
  `a` = value, `b` = annotation or -1); trailing comma in the pattern
  allowed; empty `()` rejected; exact Rust error messages.
- **P4 — borrow checker** (`borrowck_borrowck.fer`, `borrowck_liveness.fer`):
  `MutexGuard` deref arm (move-out of `*g` rejected unless inner is Copy);
  `spawn` checks only arg 1 as Move; `lock` creates a mutable loan in Check
  mode, and guard liveness is extended to scope end; `join` moves the
  handle; `send` moves the value; `channel` cap is Read-only; LetTuple
  declares all names before checking the value.
- **P5 — IR** (`ir_ir.fer`, `ir_lower.fer`, `codegen_codegen.fer`,
  `codegen_x86.fer`): `IR_TY_MUTEX`/`GUARD`/`HANDLE`/`SENDER`/`RECEIVER`
  (17–21), drop kinds `IR_DROP_GUARD`/`SENDER`/`RECEIVER` (6–8),
  `IR_FNADDR` (44) with `x86_lea_rip_code` (code-symbol fixup); `send`
  lowers to a bare `ferra_channel_send` call plus a const-0 unit temp,
  matching the Rust IR. The optimiser (`ir_opt.fer`) is kind-generic:
  `IR_FNADDR` falls through to the "dest unknown" arm and passes through
  unchanged; drop kinds are not inspected by it.
- **P6 — runtime** (`codegen_runtime.fer`, `codegen_codegen.fer`,
  `codegen_x86.fer`): `ferra_futex_wait`/`wake`, `ferra_mutex_new`/`lock`
  (spin + `pause`)/`unlock`, `ferra_thread_spawn` (clone flags `0x50F00`,
  8 MiB stack, trampoline stores result, sets `done`, futex-wakes, `exit`
  60 — the only place `exit` 60 survives), `ferra_thread_join`
  (FUTEX_WAIT loop, frees stack + handle), `ferra_channel_new` (layout
  `72 + 8*cap`, every header word and ring slot initialised explicitly),
  `ferra_channel_send`/`recv`/`clone_sender`/`sender_drop`/`receiver_drop`,
  panic strings `send on closed channel` (23 bytes) and `channel capacity
  must be positive` (34 bytes), exit 101. `_start` and panic paths use
  `exit_group` (231). `x86_mem_base` fixed for r13/rbp with disp 0
  (modrm(1) + disp8 0, mirroring Rust `elf.rs:346`).
- **P7 — version sync + verification**: `driver.fer` reports `ferra 1.3.0`
  / `Ferra 1.3.0`; `test_driver.fer` assertions updated.

Verified under the fresh stage-1 (each fixture rebuilt with it, then run):

| Test | Result |
|---|---|
| `tests/threads_spawn.fer` | `5050`, exit 0 |
| `tests/threads_parallel.fer` | `5050`, exit 0 |
| `tests/threads_mutex.fer` | `4000`, exit 0 |
| `tests/threads_detach.fer` | `main done`, exit 0 |
| `tests/channels_basic.fer` | `15`, exit 0 |
| `tests/channels_strings.fer` | `hello` / `ferra`, exit 0 |
| `tests/channels_mpsc.fer` | `1000`, exit 0 |
| `tests/channels_close.fer` | `10` / `20` / `30` / `done` / `none`, exit 0 |
| `tests/channels_bounded.fer` | `6`, exit 0 |
| `tests/channels_pipeline.fer` | `110`, exit 0 |
| `tests/channels_nested.fer` (stretch) | `42`, exit 0 |
| `tests/channels_vec.fer` (stretch) | `3` / `6`, exit 0 |
| Flake loops | `channels_mpsc` 20/20 (`1000`), `channels_pipeline` 20/20 (`110`), `threads_mutex` 20/20 (`4000`) |
| Panic probes (vs Rust-built binaries, byte-identical stderr) | `channel(0)` / `channel(-1)` → exit 101, `channel capacity must be positive`; send on closed channel → exit 101, `send on closed channel`, stdout empty |
| Regression gates | fib `55`, wc `4 13 75`, traits output matches Rust (`21`, `(3, 4)`, `42`, `(6, 8)`, `42`, `(2, 4)`, `HELLO`, `2`, `10`), floats stdout/stderr byte-identical to Rust-built, grep `-c ferra` = `1`, grep `-i ferra` = 5 lines, wordfreq top 3 `5 is` / `4 and` / `3 ferra` |
| `--dump-ir` (user functions) | `channels_basic` `producer`/`main` and `threads_mutex` byte-identical to Rust; remaining diff is the pre-existing float-constant-folding divergence in `__ferra_f64_to_string`, not thread/channel code |
| Negative tests (stage-1 `check` vs Rust `check`) | 9/9 message texts byte-identical: double lock, double join, use-after-send, borrowed spawn arg, `recv` on Sender, `clone` on Receiver, `send` on Receiver, move-out of `*g`, unknown thread fn |
| Ferra test drivers | `ferra-src-clean/check_clean_driver_outputs.sh` run with stage-1 = `/tmp/port12-stage1`: **19 matched, 3 mismatched** — all 3 pre-existing, not port regressions: (1) `s1-version` — the Rust compiler now reports `ferra 2.0.0` (parallel v2.0 work bumped `Cargo.toml`) while stage-1 reports `ferra 1.3.0`; frozen `clean-stage1` (`1.2.0`) would fail the same check. (2–3) `s1-dump-ir` for `hello`/`fib` — Rust vs frozen `clean-stage1` differs by the same 1046 lines (float constant folding in `__ferra_f64_to_string`, a pre-existing Ferra/Rust divergence); `clean-stage1` vs the new stage-1 dump-ir is **0 lines different**, so the port changed no IR for these fixtures. `s1-test-driver-56-56` matched. |

Deviations from the Rust compiler (all else matches):

1. **Error columns differ by design** (already documented in
   `ferra-src-clean/check_clean_driver_outputs.sh` §4): the Ferra compiler
   reports the real expression column (e.g. `4:5`, `6:13`) where Rust
   reports column 1 for statement-level type/borrow errors. Message text,
   line numbers and moved-at lines match byte-identically.
2. **Send/Sync recursion depth cap**: `tc_ty_is_send_d` / `tc_ty_is_sync_d`
   return true beyond depth 16 so recursive structs behind `Box` terminate
   instead of looping; Rust has no such guard (untested there).
3. **Panic string lengths** (fixed during verification): the first port
   passed 25/33 bytes for the two channel panic strings; the correct
   lengths are 23 (`send on closed channel\n`) and 34 (`channel capacity
   must be positive\n`) — the stage-1 binary leaked `ch` (the start of the
   next rodata string) after the closed-channel message until fixed.
4. **Clone flags**: the first port wrote the flags immediate as `330240`
   (`0x50A00`); correct is `331520` (`0x50F00`,
   `CLONE_VM|CLONE_FS|CLONE_FILES|CLONE_SIGHAND|CLONE_THREAD|CLONE_SYSVSEM`).

Open / out of scope: V1.3 Q7 (panic vs `Result` on send to a
closed channel) is still Dat's open call; the port implements the panic.

### 0.5 Re-bootstrap — phase P8 done, 2026-12-09 (coordinator-verified)

All numbers below were measured independently by the coordinator, not
taken from the implementer's report.

| Binary | Built by | Wall time | Size (bytes) | `--version` |
|---|---|---|---|---|
| `port-stage1` (`/tmp/port12-stage1`, rebuilt as `/tmp/port12-stage1b`) | Rust compiler (`cargo run -q -- build ferra-src-clean/main.fer`) | 2.1 s | 2,234,731 | `ferra 1.3.0` |
| `port-stage2` (`ferra-src-clean/port-stage2`) | port-stage1 | 14.3 s | 2,236,272 | `ferra 1.3.0` |
| `port-stage3` (`ferra-src-clean/port-stage3`, kept) | port-stage2 | 14.4 s | 2,236,272 | `ferra 1.3.0` |

- Rebuilt stage-1 is byte-identical to the implementer's `/tmp/port12-stage1`
  (`cmp` exit 0).
- `cmp port-stage2 port-stage3`: exit 0, **byte-identical**.
- fib built by port-stage2 vs port-stage3: `cmp` exit 0, byte-identical;
  both output `55`.
- wc built by port-stage2 and port-stage3: both `4 13 75`.
- Fixtures under port-stage2 (rebuilt + run by the coordinator): threads_spawn
  `5050`, threads_parallel `5050`, threads_mutex `4000`, channels_basic `15`,
  channels_mpsc `1000`, channels_pipeline `110`, channels_close
  `10/20/30/done/none`, channels_bounded `6`, channels_strings
  `hello`/`ferra`, channels_nested `42`, channels_vec `3`/`6`, traits
  `21, (3, 4), 42, (6, 8), 42, (2, 4), HELLO, 2, 10`, floats (first values
  `3.75`, f32 artifact `0.100000001490116…`).
- Floats under port-stage3: stdout/stderr byte-identical to port-stage2
  (`cmp` exit 0 on both streams). threads_mutex `4000`, channels_mpsc `1000`,
  channels_pipeline `110` also re-verified under port-stage3.
- Ferra test drivers under port-stage2 (binaries built by port-stage2, run
  from the repo root): lexer 13, parser 32, loader/expand 47, typecheck 63,
  borrowck 53, IR 21 + 1 documented difference, codegen-smoke 4, codegen 19
  + 1 documented difference, driver 56. Total **308 passed + 2 documented
  differences, 0 failed** — exactly the v1.1 port baseline (docs/self-hosting/PORT-V1.1.md).
  The 2 diffs are the same HashMap djb2 vs FNV-1a `--dump-ir` difference.
- Stage-2 build is 14.3 s (was 2m14 s in the v1.1 port) thanks to the RAM
  optimisation (slab/arena + freelist); stage-3 is 14.4 s.
- `cargo test`: **274/274 pass** (Rust compiler, re-run by the coordinator).
- Nothing pushed to GitHub. Stage binaries are git-ignored and kept on disk
  in `ferra-src-clean/` (`port-stage2`, `port-stage3`); `/tmp/port12-stage1`
  is scratch and may be lost.

---

## 1. `std::thread::spawn` + `JoinHandle::join`

### Rust behaviour

- **Type checker** — `src/typecheck.rs`, `infer_call`, `std::thread::spawn`
  arm (~3436–3516): arity must be exactly 2
  (`` `std::thread::spawn` takes 2 arguments, got {} ``); arg 0 must be an
  `Ident` (`` `std::thread::spawn` expects a function name as its first
  argument ``); the name must resolve in `self.fns`
  (`thread function '{fname}' not found`); it must not be generic
  (`thread function '{fname}' is generic; generic thread functions are not
  supported in v1.2`); it must take exactly 1 parameter
  (`thread function '{fname}' must take exactly 1 argument, got {}`); arg 1
  is inferred against the parameter type
  (`argument to thread function '{fname}' has wrong type: expected
  '{param_ty}', found '{at}'`); then, **in order**, the argument type is
  checked for references (`cannot send a borrowed value to another thread:
  type '{at}' contains a reference`), `Send` (`type '{at}' is not Send and
  cannot be sent to another thread`), single-slot (`type '{at}' cannot be
  sent to another thread: only single-slot values can cross a thread
  boundary`); the return type gets the same three checks with "returned from
  a thread" wording (`cannot return a borrowed value from a thread…`,
  `type '{ret_ty}' is not Send and cannot be returned from a thread`,
  `type '{ret_ty}' cannot be returned from a thread: only single-slot values
  can cross a thread boundary`). Result type: `JoinHandle<T>`.
  `resolve_type` (~1366) accepts `JoinHandle<T>` (1 arg) and rejects a
  multi-slot `T` (`type 'JoinHandle<{inner}>' is not supported in v1.2: only
  single-slot values can cross a thread boundary`).
- **Method dispatch** — `infer_call` Field arm, `join` (~3593): base must be
  `JoinHandle<T>`, 0 args, returns `T`; anything else is
  `` type `{bt}` has no method `join()` ``. (A defensive
  `cannot join a value of type 'i32': only JoinHandle<T> can be joined` is
  specified in docs/design/V1.2.md §2.4 but the type checker normally reports the
  "no method" form first.)
- **Borrow checker** — `src/borrowck.rs`: `check_call` `spawn` arm
  (~3171): arg 0 is **not checked as a value at all** (it is a name); arg 1
  is `Ctx::Move` into `Dest::Transient` (use-after-spawn is use-after-move).
  `join` arm (~3330): base is `Ctx::Move`, so a second `join()` is
  `use of moved value 'h' (moved at line N)`. `expr_ty` `spawn` arm
  (~813): returns `JoinHandle<sig.ret>` from `info.fns`, `Ty::Error` when
  unknown; `join` arm (~905): `JoinHandle<T>` → `T`.
- **IR** — `src/ir.rs`: `IrTy::Handle(Box<IrTy>)` (~100), `Display`
  `JoinHandle<T>` (~166); `resolve_ty` `JoinHandle` arm (~1182, defence in
  depth against struct/tuple/array payloads); `lower_call` `spawn` arm
  (~8932): arity 2, arg 0 must be `Ident`, return type from `self.sigs`,
  emits `IrInstr::FnAddr { dest, name }` (~8963) then
  `Call ferra_thread_spawn(fn_temp, arg_temp)` with the argument lowered
  `UseCtx::Move`; result type `IrTy::Handle(ret)`. `join` method arm
  (~7975): base lowered `UseCtx::Move`, `Call ferra_thread_join`, result is
  the inner type. `slot_count` (~195) is 1 for `Handle` (default arm).
  `ir_ty_to_ast` round-trips `Handle` → `JoinHandle` (~1594).
- **Runtime** — `src/elf.rs`: `emit_thread_spawn` (~2372, `clone` syscall 56,
  flags `0x50F00`, 8 MiB `ferra_alloc` stack, trampoline stores result, sets
  `done`, futex-wakes, `exit` 60 for the child) and `emit_thread_join`
  (~2510, `FUTEX_WAIT` loop on the handle's `done` word, then reads `result`,
  unmaps the stack, frees the handle box). Handle box layout:
  `[done:8][stack_ptr:8][result:8]`. Dropping a handle without joining
  detaches (no `DropKind` for `Handle` — it is not a heap type in
  `is_heap_ty`, ~2226).

### Ferra compiler today — absent

- `tc_resolve_type` (`types_typecheck.fer:953`) has arms only for
  `Vec`/`Box`/`Option`/`Result`/`HashMap`/structs/enums/type parameters;
  `JoinHandle<T>` falls through to `unknown type 'JoinHandle'` (~1196).
- `tc_infer_call` (`types_typecheck.fer:4193`) has no `spawn` arm; the call
  falls through to the generic free-function lookup and fails with
  `unknown function 'std::thread::spawn'` (verified live, §0).
- `bc_expr_ty_call` (`borrowck_borrowck.fer:2032`) and `bc_check_call`
  (`borrowck_borrowck.fer:3444`) have no `spawn` arm.
- `ir_ast_ty` (`ir_lower.fer:749`) has no `JoinHandle` arm; it would report
  `unknown type 'JoinHandle'` (tail ~line 940).
- `ir_lower_call` (`ir_lower.fer:6005`) has no `spawn` arm; it would report
  `unknown function 'std::thread::spawn'` (`ir_lower.fer:6373`).
- `ir_ir.fer` has no `IR_TY_HANDLE` (kinds 0–16, §1.3) and no `FnAddr`
  instruction (kinds 0–43, §6.3).

### Gaps

- **G01** — `types_typecheck.fer`, `tc_resolve_type`: add the `JoinHandle`
  arm (1 type arg; reject struct/tuple/array inner with the Rust message).
- **G02** — `types_typecheck.fer`, `tc_infer_call` (near the `Vec::new` arm,
  ~4288): add the `std::thread::spawn` arm with the full check order and
  exact messages above. Needs the function-signature table (`fns`/`defs`
  lookup for the named function, its parameter/return types, and whether it
  is generic) and the three predicates (G19–G21).
- **G03** — `borrowck_borrowck.fer`, `bc_expr_ty_call`: add the `spawn` arm
  (`JoinHandle<ret>` from the callee's signature via the `ProgramInfo`
  function table; `Ty::Error` when unknown) and the `join` arm
  (`JoinHandle<T>` → `T`).
- **G04** — `borrowck_borrowck.fer`, `bc_check_call` Ident arm: add the
  `spawn` arm — check **only** arg 1, as `BC_CTX_MOVE` /
  `BC_DEST_TRANSIENT`. This must come before the generic fallthrough (which
  checks *all* args as `Move`): the fallthrough would treat the thread
  function *name* as a moved variable. Add the `join` arm in the Field
  section: base as `BC_CTX_MOVE`.
- **G05** — `ir_ir.fer` + `ir_lower.fer`, `ir_ast_ty`: add `IR_TY_HANDLE`
  (new kind 17–21 block, see G31) with constructor `ir_ty_handle`,
  `ir_ty_to_string` arm (`JoinHandle<T>`), and the `JoinHandle` arm in
  `ir_ast_ty` (1 arg; struct/tuple/array inner rejected with the Rust
  defence-in-depth message).
- **G06** — `ir_lower.fer`, `ir_lower_call`: add the `spawn` arm — arity 2,
  arg 0 must be an identifier, return type from the function meta table,
  emit `IR_FNADDR` (G39) then `Call ferra_thread_spawn`, argument lowered
  as a move; result type `IR_TY_HANDLE(ret)`. Add the `join` method arm in
  the Field dispatch: base lowered as a move, `Call ferra_thread_join`,
  result is the inner type.

## 2. `Mutex<T>` / `MutexGuard<T>`

### Rust behaviour

- **Type checker** — `resolve_type` (~1340): `Mutex<T>`/`MutexGuard<T>` take
  1 arg; the inner type must satisfy `ty_mutex_inner_ok` (`src/typecheck.rs`
  ~542: int, `bool`, `char`, `f32`/`f64`, `String` only), else
  `` type `{name}<{inner}>` is not supported in v1.2: a mutex can only
  protect an integer, `bool`, `char`, `f32`/`f64` or `String` value ``.
  `Mutex::new` in `infer_call` (~3170): 1 arg; the inner type comes from the
  expected type (`Mutex<T>` annotation/parameter/return) else is inferred
  from the value; result `Mutex<T>`. `is_copy` (~578): **`Mutex<T>` is
  `Copy`, `MutexGuard<T>` is `Move`**. `lock` method arm (~3571): base
  `Mutex<T>`, 0 args → `MutexGuard<T>`, else
  `` type `{bt}` has no method `lock()` ``.
- **Borrow checker** — `guard_vars: HashSet<VarId>` (`src/borrowck.rs`
  ~275): variables holding a guard. `check_call` `lock` arm (~3278): base is
  a **write** use (like `push`); the destination variable is recorded in
  `guard_vars`; in `Check` mode it creates a **mutable loan of the mutex**
  via `create_borrow`, so a second `lock()` while the guard is live is a
  borrow error (`cannot lock mutex 'm' because it is already locked by 'g'`
  family — docs/design/V1.2.md §3.2; the exact wording is fixed by the Rust tests) and
  the mutex cannot be moved while locked. `pop_scope` (~614): a guard
  variable's loan is extended to the end of its scope (the IR unlocks at
  scope end, not at last use) by bumping its `last_use` in `Analyze` mode.
  `transfer_loans` (~2888): a moved guard's loan moves with it. Deref arm
  (~2978): `*guard` is a read; moving a non-`Copy` value out of `*guard` is
  `cannot move out of a mutex guard; the protected value stays in the
  mutex`. `expr_ty` Deref arm (~695): `MutexGuard<T>` dereferences to `T`;
  `expr_ty` call arms (~805 `Mutex::new` → `Mutex<T>`, ~891 `lock` →
  `MutexGuard<T>`).
- **IR** — `IrTy::Mutex` / `IrTy::Guard` (`src/ir.rs` ~92–99); `Mutex` is
  **not** a heap type in `is_heap_ty` (dropping a `Mutex` never frees the
  box — the box leaks by design), `Guard` **is** (`~2230`);
  `emit_drop_value` `Guard` arm (~2351) emits `DropKind::MutexGuard`;
  `DropKind::MutexGuard` (~294) maps to `ferra_mutex_unlock` in both
  emitters (`elf.rs:1461`, `codegen.rs:515`). `resolve_ty` `Mutex`/`Guard`
  arms (~1153, inner restricted to int/`bool`/`String`/float).
  `Mutex::new` lowering (~8753): expected-type inner, `Call ferra_mutex_new`,
  result `IrTy::Mutex(inner)`; other inner types are the "not supported"
  error. `lock` lowering (~7957): `Call ferra_mutex_lock`, result
  `IrTy::Guard(inner)`. Guard deref: read is `LoadOff` at box offset 8
  (~3454, ~3798); write/compound-assign stores through offset 8, dropping a
  heap protected value first (~3337). Mutex box layout: `[lock:8][value:8]`.
- **Runtime** — `elf.rs`: `emit_mutex_new` (~2295, `ferra_alloc` 16 bytes),
  `emit_mutex_lock` (~2314, `lock xchg` spin + `pause`), `emit_mutex_unlock`
  (~2350, locked exchange of 0; null-safe — a moved-from/zeroed slot is a
  no-op).

### Ferra compiler today — absent

- `tc_resolve_type`: `Mutex<T>` → `unknown type 'Mutex'`.
- `tc_infer_call`: `Mutex::new` → `unknown function 'Mutex::new'`; `.lock()`
  → the generic `type '…' has no method 'lock()'` fallback
  (`types_typecheck.fer:4808` is the generic `{}()` fallback shape).
- `ty_is_copy` (`types_ty.fer:653`): the `TY_NAMED` arm returns `false` for
  **every** named type — there is no `Mutex` exception, so even if the name
  resolved, `Mutex<T>` would be `Move`, not `Copy` (G22).
- `borrowck_borrowck.fer`: no `guard_vars` equivalent, no `lock` arm in
  `bc_check_call` (the Field section only handles `push_str`/`push`/
  `insert`/`remove`/`get`/`contains` + trait calls + a read fallthrough), no
  guard handling in `bc_expr_ty`/`bc_expr_ty_call`, no loan extension in
  `bc_pop_scope` (`borrowck_borrowck.fer:2424`).
- `ir_ast_ty`: no `Mutex`/`MutexGuard` arm → `unknown type 'Mutex'`.
- `ir_lower_call`: no `Mutex::new` or `lock` arm; the Field dispatch ends in
  `type '…' has no method '…' in codegen v0.1` (`ir_lower.fer:4871, 5000`).
- `ir_ir.fer`: no `IR_TY_MUTEX`/`IR_TY_GUARD`, no `IR_DROP_GUARD`
  (drop kinds 0–5 only); `ir_ty_is_heap` (`ir_ir.fer:547`) and
  `ir_ty_drop_kind` (`ir_ir.fer:570`) know nothing about guards.

### Gaps

- **G07** — `types_typecheck.fer`, `tc_resolve_type`: add `Mutex` /
  `MutexGuard` arms (1 arg; inner restricted by G23 with the Rust message).
- **G08** — `types_typecheck.fer`, `tc_infer_call`: add the `Mutex::new`
  arm (1 arg; inner from expected `Mutex<T>` else inferred from the value).
- **G09** — `types_typecheck.fer`, `tc_infer_call` Field dispatch (before
  the generic `has no method` fallback at ~4808/4872): add the `lock` arm
  (`Mutex<T>` → `MutexGuard<T>`).
- **G10** — `borrowck_borrowck.fer`, `bc_expr_ty_call`: add `Mutex::new`
  (`Mutex<T>` from the arg type) and `lock` (`Mutex<T>` → `MutexGuard<T>`)
  arms; and in `bc_expr_ty` Deref handling, add the `MutexGuard<T>` → `T`
  arm (touch points: the `AST_UN_DEREF` branches at ~1160/1484/1694).
- **G11** — `borrowck_borrowck.fer`, `bc_check_call` Field section: add the
  `lock` arm — base as a **write** use (`bc_resolve_place` +
  `bc_check_place_intermediates` + `bc_check_place_roots` with
  `BC_USE_WRITE`, mirroring the `push` arm), then create a **mutable loan**
  of the mutex via `bc_create_borrow` (~870) with the guard destination
  variable as borrower.
- **G12** — `borrowck_borrowck.fer`: add the guard-loan machinery — a
  `guard_vars` equivalent (a `Vec<i32>` of var ids in the `bc` state, same
  pattern as the existing loan vectors), recording in the `lock` arm;
  `bc_pop_scope` must extend a dying guard variable's last use to the
  current statement (so `bc_kill_dead_loans`, ~581, keeps the loan alive to
  scope end); `bc_transfer_loans` (~641) must move a guard's loan when the
  guard itself is moved.
- **G13** — `borrowck_borrowck.fer`, `bc_check_expr` Deref arm: moving a
  non-`Copy` value out of `*guard` is an error (`cannot move out of a mutex
  guard; the protected value stays in the mutex`); `Copy` values may be
  copied out (check via `tc_info_ty_is_copy`).
- **G14** — `ir_ir.fer` + `ir_lower.fer`, `ir_ast_ty`: add `IR_TY_MUTEX` /
  `IR_TY_GUARD` (+ constructors, `ir_ty_to_string` arms) and the
  `Mutex`/`MutexGuard` arms in `ir_ast_ty` (1 arg; inner restricted to
  int/`bool`/`String`/float, Rust defence-in-depth message).
- **G15** — `ir_lower.fer`, `ir_lower_call`: add the `Mutex::new` arm
  (expected-type inner, `Call ferra_mutex_new`, result `IR_TY_MUTEX`) and
  the `lock` method arm (`Call ferra_mutex_lock`, result `IR_TY_GUARD`).
- **G16** — `ir_lower.fer`, Deref lowering (read, write, compound assign):
  add the `Guard` arms — read is `IR_LOADOFF` at byte offset 8; write is
  `IR_STOREOFF` at offset 8, dropping a heap protected value first when
  overwriting (mirrors `ir.rs` ~3337/3454/3798; Ferra already has
  `IR_LOADOFF`/`IR_STOREOFF`, kinds 7/8).
- **G17** — `ir_ir.fer`, `ir_ty_is_heap` (~547) + `ir_ty_drop_kind` (~570),
  and `ir_lower.fer`, `ir_emit_drop_value` (~1325): `Guard` is a heap type
  whose drop kind is the new `IR_DROP_GUARD` (G40); `Mutex` is **not** a
  heap type (its drop is a no-op — the box leaks by design). Scope-end
  drops flow through `ir_drop_scopes_above` (~1492), which keys off
  `ir_ty_is_heap`, so this gap is what makes guards unlock at scope end.
  Struct/tuple field drops recurse through `ir_emit_drop_value`, so a guard
  in a struct field is covered by the same arm.

## 3. `Send` / `Sync` predicates

### Rust behaviour

- `src/typecheck.rs`: `ty_is_send` (~367) — scalars/`bool`/`char`/`String`/
  `()` always; `Vec`/`Box`/`HashMap`/`Option`/`Result` iff inner `Send`;
  `Mutex`/`JoinHandle`/`Sender`/`Receiver` iff `T: Send`; structs/enums iff
  every field/variant payload is `Send` (with generic-struct substitution);
  references and slices never; `MutexGuard` never; bare type parameter never
  (falls through to `false`); `Never`/`Error` count as `Send` (no cascade).
  `ty_is_sync` (~430, `#[allow(dead_code)]` — no enforcement site in v1.2)
  — same shape, except `Mutex<T>` is `Sync` iff `T: Send`, `&T`/`&mut T`
  iff `T: Sync`, and `MutexGuard`/`JoinHandle`/`Sender`/`Receiver` never.
  `ty_is_single_slot` (~494) — scalars/`String`/`Vec`/`Box`/`&`/`&[T]` are
  single-slot; named single-slot set is `Option`/`Result`/`HashMap`/
  `Mutex`/`MutexGuard`/`JoinHandle`/`Sender`/`Receiver`; structs, tuples,
  arrays, user enums are multi-slot. `ty_mutex_inner_ok` (~542).
  `contains_ref` (~340) — `&T`/`&mut T`/`&[T]` at any depth.
  Enforcement sites: `spawn` (argument + return), `Mutex` annotation,
  `JoinHandle` annotation, `channel()` call, `Sender`/`Receiver`
  annotations (all via the helpers above).

### Ferra compiler today — partially present

- `ty_contains_ref` exists (`types_ty.fer:701`) and already recurses into
  `TY_NAMED` args, `Vec`/`Box`/tuple/array — reusable as-is.
- `ty_is_copy` exists (`types_ty.fer:653`) but see G22.
- **`ty_is_send`, `ty_is_sync`, `ty_is_single_slot`, `ty_mutex_inner_ok`
  do not exist** anywhere in `ferra-src-clean/`.

### Gaps

- **G18** — `types_ty.fer`: add `ty_is_send` (pure helper over the
  `tys`/`tych`/`ss` arenas, mirroring `typecheck.rs` ~367). Struct/enum
  fields must be resolved — the Ferra `Ty` representation stores named
  types by name index only, so the helper needs struct/enum definitions
  passed in (or it lives in `types_typecheck.fer` where `defs`/`tnames`
  are in scope; the PORT-V1.1 precedent puts cross-table lookups in
  `types_typecheck.fer` accessors — decide at implementation time, do not
  smuggle defs into `types_ty.fer` silently).
- **G19** — `types_ty.fer` (or `types_typecheck.fer`, same decision as
  G18): add `ty_is_sync` with the Rust table, including the
  `Mutex<T>: Sync iff T: Send` rule and the never-`Sync` set. No
  enforcement site in v1.2/v1.3 — add it for completeness and so a future
  scoped-thread feature has the rule (Rust marks it `#[allow(dead_code)]`
  for the same reason).
- **G20** — `types_ty.fer`: add `ty_is_single_slot` (named set:
  `Option`/`Result`/`HashMap`/`Mutex`/`MutexGuard`/`JoinHandle`/`Sender`/
  `Receiver`; everything else struct/tuple/array/enum/user-named is
  multi-slot). Note the Ferra `Ty` has no separate "user struct" kind —
  structs are `TY_NAMED` resolved via `defs` — so the helper must
  distinguish known single-slot names from user struct/enum names via the
  definitions table, like G18.
- **G21** — `types_ty.fer` (or `types_typecheck.fer`): add
  `ty_mutex_inner_ok` (int/`bool`/`char`/float/`String`).
- **G22** — `types_ty.fer`, `ty_is_copy` `TY_NAMED` arm: it currently
  returns `false` for **all** named types (`Option`/`Result` arm, then a
  bare `return false`). Add the `Mutex` → `true` exception
  (`MutexGuard`/`JoinHandle`/`Sender`/`Receiver` stay `false` via the
  fallthrough — make that explicit, not accidental). This is load-bearing
  for §2: a `Mutex` that is `Move` cannot be shared with N threads by
  `spawn` without being moved away from the spawner.
- **G23** — `types_typecheck.fer`: add the shared `channel_payload_error`
  helper (order: reference → `Send` → single-slot, exact messages in §4)
  used by both the `Sender`/`Receiver` annotation site and the `channel()`
  call site, mirroring `typecheck.rs` ~519. (Placed here rather than in
  `types_ty.fer` because it needs the struct-aware `ty_is_send`.)

## 4. `std::sync::mpsc::channel` + `Sender<T>` / `Receiver<T>`

### Rust behaviour

- **Type checker** — `resolve_type` `Sender`/`Receiver` arms (~1387): 1
  arg; `T` validated by `channel_payload_error` in the order reference →
  `Send` → single-slot, with messages:
  `cannot send a borrowed value through a channel: type '{inner}' contains
  a reference`; `type '{inner}' is not Send and cannot be sent through a
  channel`; `type '{inner}' cannot be sent through a channel: only
  single-slot values can be sent through a channel`. (The annotation-site
  message for a multi-slot `T` is the fourth form:
  `` type 'Sender<Point>' is not supported in v1.3: only single-slot values
  can be sent through a channel `` — see `ir.rs` ~1204; the type checker
  reports the `channel_payload_error` form.)
  `channel()` in `infer_call` (~3378): arity 1
  (`` `std::sync::mpsc::channel` takes 1 argument, got {} ``); `cap` must
  be `i32` (`argument to 'std::sync::mpsc::channel' has wrong type:
  expected 'i32', found '{cap_ty}'`); `T` comes from the expected
  `(Sender<T>, Receiver<T>)` tuple, else defaults to `i32`; validated by
  `channel_payload_error`; returns the 2-tuple. `send` method arm (~3602):
  base `Sender<T>`, exactly 1 arg, moved, type must match `T`
  (`argument to 'send' has wrong type: expected '{T}', found '{at}'`),
  returns `()`. `recv` (~3636): base `Receiver<T>`, 0 args → `Option<T>`.
  `clone` (~3946): base `Sender<T>` → `Sender<T>`; a `Receiver` falls
  through to `` type 'Receiver<T>' has no method 'clone()' ``; a `Sender`
  asked for `recv` gets `` type 'Sender<T>' has no method 'recv()' `` and
  vice versa (method-name-first dispatch). `is_copy` (~578): both are
  `Move` (not `Copy`).
- **Borrow checker** — `check_call` `channel` arm (~3180): `cap` is `Read`
  only. `send` arm (~3340): args `Move`, base `Read` (handle stays live).
  `recv`/`clone` arms: base `Read` (a move use would make the second `recv`
  in a loop a use-after-move error). No loans. `expr_ty` `channel` arm
  (~829): returns `(Sender<Error>, Receiver<Error>)` — the payload is
  unknowable without the expected type, `Ty::Error` as placeholder (like
  `Vec::new`); `send` → `()`; `recv` → `Option<T>`; `clone` on `Sender` →
  `Sender<T>`.
- **IR** — `IrTy::Sender`/`IrTy::Receiver` (`ir.rs` ~105–113); both are heap
  types (`is_heap_ty` ~2231) with `DropKind::Sender`/`DropKind::Receiver`
  (~299–304) → `ferra_channel_sender_drop` / `ferra_channel_receiver_drop`
  (null-safe). `resolve_ty` arms (~1199, defence in depth).
  `channel()` lowering (~8784): 1 arg, inner from expected
  `(Sender<T>, Receiver<T>)` else `Int`; one `Call ferra_channel_new(cap)`;
  build the 2-slot tuple with **both slots holding the same box pointer**
  (`Copy` into slot 0 and slot 1). `send` lowering (~7997): value lowered
  `UseCtx::Move`, `Call ferra_channel_send(box, v)`, no destination, result
  `()` (a fresh `Const 0` temp). `recv` lowering (~8022): `Call
  ferra_channel_recv(box)`, result **is** the `Option<T>` box
  (`[tag:8][payload:8]`, built by the helper via `ferra_enum_new`). `clone`
  lowering (~8474): `Call ferra_channel_clone_sender(box)` → `Sender<T>`.
  Scope-end drop of locals (incl. the pipeline case — a stage's local `tx`
  must drop *before* the thread returns, else `main`'s drain blocks
  forever) falls out of `emit_drop_value` + `drop_scopes_above`.
  Channel box layout (§5.1 of docs/design/V1.3.md): `[lock:8][cap:8][head:8][tail:8]
  [len:8][senders:8][closed:8][empty_seq:8][full_seq:8][ring: cap × 8]`,
  `72 + 8 * cap` bytes; queued values are **not** dropped when the box is
  freed (documented leak — drain before you drop).
- **Runtime** — `elf.rs`: `emit_channel_new` (~2575, `cap <= 0` panics
  `ferra_panic_chan_cap`), `emit_channel_send` (~2634),
  `emit_channel_recv` (~2728), `emit_channel_clone_sender` (~2826),
  `emit_channel_sender_drop` (~2843), `emit_channel_receiver_drop`
  (~2908); all box transitions under the spinlock, futex wait on
  `empty_seq` (box+56) / `full_seq` (box+64), wake 1 on send/recv, wake-all
  (`0x7fffffff`) on receiver drop. Panic strings: `send on closed channel\n`
  and `channel capacity must be positive\n` (exit 101 via `exit_group`).

### Ferra compiler today — absent

- `tc_resolve_type`: `Sender<T>`/`Receiver<T>` → `unknown type 'Sender'`.
- `tc_infer_call`: `channel()` → `unknown function 'std::sync::mpsc::channel'`;
  `.send()`/`.recv()`/`.clone()` on a handle → the generic "has no method"
  fallback (the existing `clone` arm at `types_typecheck.fer:4968` handles
  `String` only).
- `ty_is_copy` `TY_NAMED` arm already returns `false` for all named types,
  which is accidentally correct for `Sender`/`Receiver` (both `Move`) —
  but it must be verified explicitly once the names resolve, not left to
  the fallthrough.
- `bc_expr_ty_call` / `bc_check_call`: no channel/send/recv/clone arms.
  The generic `bc_check_call` fallthrough checks all Ident-call args as
  `Move` (wrong for `cap`, which is `Read`) and the Field fallthrough
  treats method bases as `Read` (wrong for `send`'s value, which is
  `Move` — use-after-send would not be caught).
- `ir_ast_ty`: no `Sender`/`Receiver` arm → `unknown type 'Sender'`.
- `ir_lower_call`: no `channel`/`send`/`recv`/`clone`-on-`Sender` arms.
- `ir_ir.fer`: no `IR_TY_SENDER`/`IR_TY_RECEIVER`, no
  `IR_DROP_SENDER`/`IR_DROP_RECEIVER`.

### Gaps

- **G24** — `types_typecheck.fer`, `tc_resolve_type`: add `Sender` /
  `Receiver` arms (1 arg; `T` validated by G23 in the reference →
  `Send` → single-slot order).
- **G25** — `types_typecheck.fer`, `tc_infer_call`: add the
  `std::sync::mpsc::channel` arm (arity 1; `cap: i32`; `T` from the
  expected `(Sender<T>, Receiver<T>)` tuple else default `i32`; validated
  by G23; returns the 2-tuple). The Ferra `tc_infer_call` already threads
  an `expected` type index — verify it reaches this arm (the `Vec::new`
  arm at ~4288 is the pattern to follow).
- **G26** — `types_typecheck.fer`, `tc_infer_call` Field dispatch (before
  the generic fallback): add `send` (`Sender<T>`, 1 arg, moved, type must
  match `T`, returns `()`), `recv` (`Receiver<T>`, 0 args → `Option<T>`),
  and extend the `clone` arm (~4968) with the `Sender<T>` → `Sender<T>`
  case (`Receiver` must fall through to the "has no method `clone()`"
  error). Method-name-first dispatch matters: `tx.recv()` must report the
  `send`-family "has no method `recv()`", not a generic error.
- **G27** — `borrowck_borrowck.fer`, `bc_expr_ty_call`: add the `channel`
  arm (returns the `(Sender<Error>, Receiver<Error>)` placeholder tuple —
  payload unknowable without expected types), the `send` arm (`()`), the
  `recv` arm (`Option<T>` from a `Receiver<T>` base), and the `clone` arm
  (`Sender<T>` → `Sender<T>`). Note the Ferra borrow checker types are
  indices into `info.tys` looked up by string (`tc_info_find_ty`, e.g.
  `"Vec<String>"`); constructing `Sender<T>`/`Receiver<T>`/`Option<T>`
  for an arbitrary `T` needs a find-or-build named-type accessor — verify
  one exists or add it (do not string-format types ad hoc).
- **G28** — `borrowck_borrowck.fer`, `bc_check_call`: add the `channel`
  arm (all args `BC_CTX_READ`), the `send` arm (args `BC_CTX_MOVE`, base
  `BC_CTX_READ`), and the `recv`/`clone` arms (base `BC_CTX_READ`). No
  loans. These must precede the generic fallthroughs.
- **G29** — `ir_ir.fer` + `ir_lower.fer`, `ir_ast_ty`: add
  `IR_TY_SENDER`/`IR_TY_RECEIVER` (+ constructors, `ir_ty_to_string` arms)
  and the `Sender`/`Receiver` arms in `ir_ast_ty` (1 arg; struct/tuple/
  array inner rejected with the v1.3 defence-in-depth message).
- **G30** — `ir_lower.fer`, `ir_lower_call`: add the `channel()` arm (1
  arg; inner from the expected `(Sender<T>, Receiver<T>)` tuple else
  `IR_TY_INT`; `Call ferra_channel_new`; build the 2-slot tuple with both
  slots = the box pointer via two `IR_COPY`s) and the `send` / `recv` /
  `clone` method arms (send: value as move, `Call ferra_channel_send`,
  result unit; recv: `Call ferra_channel_recv`, result `IR_TY_OPTION(T)`;
  clone: `Call ferra_channel_clone_sender`, result `IR_TY_SENDER(T)`).
- **G31** — `ir_ir.fer`, `ir_ty_is_heap` (~547) + `ir_ty_drop_kind` (~570),
  and `ir_lower.fer`, `ir_emit_drop_value` (~1325): `Sender`/`Receiver`
  are heap types with new drop kinds `IR_DROP_SENDER`/`IR_DROP_RECEIVER`
  (G40). This is what makes close-on-drop work, including struct/tuple
  field drops (which recurse through `ir_emit_drop_value`) and the
  pipeline drop-before-return order (verify `ir_drop_scopes_above` runs
  before the return value leaves the function — docs/design/V1.3.md §7.1 pipeline
  note; if the Ferra epilogue drops locals after moving the return value,
  the drain hangs).
- **G32** — new `IR_TY_*` kind numbering (shared by G05/G14/G29): the
  Ferra IR type kinds run 0–16 (`ir_ir.fer:80–98`, `IR_TY_FLOAT = 16`).
  Add `IR_TY_MUTEX = 17`, `IR_TY_GUARD = 18`, `IR_TY_HANDLE = 19`,
  `IR_TY_SENDER = 20`, `IR_TY_RECEIVER = 21`, with constructors
  (`ir_ty_mutex` etc.), `ir_ty_to_string` arms, and `slot_count` behaviour
  (all five are single-slot — the default 1-slot path covers them, but
  verify no `ir_ty_*` helper switches exhaustively on kind and would
  reject 17–21).

## 5. Tuple destructuring `let (a, b) = expr;`

### Why this is required, not optional

docs/design/V1.3.md §9 Q1 (spike result): moving two `Move` fields out of a tuple
(`let tx = ends.0; let rx = ends.1;`) is a **compile error** in the Rust
compiler — the borrow checker marks the whole tuple moved on the first
field move. All v1.3 §7.1 test programs therefore use `let (tx, rx) =
std::sync::mpsc::channel(n);`. The Ferra compiler must support the same
syntax or **none** of the channel tests can even parse (verified: the
current parser fails `tests/channels_basic.fer` at 13:9). This is also a
standalone language feature (usable for any 2-tuple), and it is the only
parser change in the whole port.

### Rust behaviour

- `src/parser.rs` ~867–915: after `let` [`mut`], a `(` starts a pattern:
  one or more identifiers separated by `,`, then `)`; empty pattern is an
  error (`tuple pattern 'let () = ...' is empty; bind at least one name`);
  missing `=` is `expected '=' in 'let (a, b) = ...'`; optional `: Type`
  annotation on the **whole tuple**; `Stmt::LetTuple { names, mutable, ty,
  value, line }` (`src/ast.rs` ~215).
- `src/typecheck.rs` ~1629: annotation (if any) must be a tuple of exactly
  `names.len()` elements (`mismatched types in 'let (a, b)': expected a
  tuple of {} element(s), found '{a}'`); the value is inferred against the
  annotation; value type must match (`mismatched types in 'let (a, b)':
  expected '{a}', found '{vt}'`); each name is declared with its element
  type (shadowing allowed); `mutable` applies to all names.
- `src/borrowck.rs` ~2199 (`check_stmt`): value checked as `Move` into the
  tuple, each name bound with its element type/origins.
- `src/expand.rs` ~708: rewrite the value only.
- `src/ir.rs` ~2893 (`lower_stmt`): lower the value, bind each name to
  `base + slot` temps with the element types (each element's drop follows
  its own type); ~1756/2787: statement-type/line handling.
- The `ends.0`/`ends.1` field-move pattern stays a compile error in both
  compilers (docs/design/V1.3.md §6, "destructuring-free field moves out of tuples" is
  explicitly not in v1.3) — do **not** "fix" field moves as part of this
  port.

### Ferra compiler today — absent

- `ast_ast.fer:221–226`: statement kinds are `AST_STMT_LET = 100`,
  `RETURN = 101`, `BREAK = 102`, `CONTINUE = 103`, `EXPR = 104`,
  `ASSIGN = 105`. No `LET_TUPLE`.
- `parser_parser.fer:1327` (`parse_stmt`): the `let` branch (token code
  11, `mut` code 12) calls `parse_expect_ident` immediately — `(` fails
  with `expected identifier, found '('` (verified live).
- `types_typecheck.fer:1786`, `borrowck_borrowck.fer:2541`,
  `borrowck_liveness.fer:516`, `expand_expand.fer:927`,
  `ir_lower.fer:1961/1965`, `ast_print.fer:395`, `modules_loader.fer:420,
  431` all switch on `AST_STMT_LET` only.

### Gaps

- **G33** — `ast_ast.fer`: add `AST_STMT_LET_TUPLE = 106` and decide the
  node layout. The Ferra AST is flat `i32` rows + a `children` vec; the
  names (a `Vec<String>` in Rust) must be interned as `ss` indices in a
  children list, with the value node and optional annotation node
  reachable from the row (follow the existing `AST_STMT_LET` row layout:
  name/mutable/value/ty slots — the tuple variant needs a names-list
  start/len pair instead of a single name slot).
- **G34** — `parser_parser.fer`, `parse_stmt` (let branch, ~1337): after
  `let` [`mut`], if the next token is `(`, parse the pattern (≥1
  identifier, `,`-separated), then the optional `: Type`, then `=`,
  then the value expression and `;`, producing the `AST_STMT_LET_TUPLE`
  node with the Rust error messages above.
- **G35** — `types_typecheck.fer`, statement checker (Let arm ~1786):
  add the `LetTuple` arm — annotation arity check, value inference
  against the annotation, element-type binding per name, Rust messages.
- **G36** — `borrowck_borrowck.fer`, `bc_check_stmt` (~2535, Let arm
  ~2541): add the `LetTuple` arm — value as `Move`, bind each name with
  its element type. Also check `bc_stmt_preamble` (~2409) and
  `borrowck_liveness.fer` (~516, `AST_STMT_LET` arm): if liveness treats
  unknown statement kinds by skipping them, the tuple value's liveness
  must still be recorded — verify, do not assume.
- **G37** — `ir_lower.fer`, statement lowering (~1961/1965): add the
  `LetTuple` arm — lower the value once, bind each name to `base + slot`
  temps with element types (each element's scope-end drop follows its own
  type — this is what makes `(Sender, Receiver)` drop correctly).
- **G38** — `ast_print.fer` (~395), `expand_expand.fer` (~927),
  `modules_loader.fer` (~420/431): add `LetTuple` arms — print the pattern
  for `--dump-ast` parity; rewrite the value in expand (method rewrite);
  include the kind in the loader's statement-kind lists (verify what
  those two lists gate before adding blindly).

## 6. Runtime helpers + process exit

### Rust behaviour

Direct-ELF emitter (`src/elf.rs`, `emit_runtime` ~1700–1790) and asm emitter
(`src/codegen.rs`, helpers ~1832–2250) both emit, with the same names and
semantics:

| Helper | Rust site | Semantics |
|---|---|---|
| `ferra_mutex_new(v)` | `elf.rs:2295` | `ferra_alloc` 16 B → `[0, v]` |
| `ferra_mutex_lock(box)` | `elf.rs:2314` | `lock xchg` spin + `pause` |
| `ferra_mutex_unlock(box)` | `elf.rs:2350` | locked exchange of 0; null-safe |
| `ferra_thread_spawn(fn, arg)` | `elf.rs:2372` | `clone` 56, flags `0x50F00`, 8 MiB stack; child runs `ferra_thread_trampoline` |
| `ferra_thread_trampoline` | `elf.rs:2261` | calls fn(arg), stores result, sets `done`, futex-wakes, `exit` 60 (child only) |
| `ferra_thread_join(handle)` | `elf.rs:2510` | `FUTEX_WAIT` loop on `done`, read result, unmap stack, free box |
| `ferra_futex_wait(box, off, exp)` | `elf.rs:2082` | syscall 202, `FUTEX_WAIT` (0) |
| `ferra_futex_wake(box, off, count)` | `elf.rs:2114` | syscall 202, `FUTEX_WAKE` (1) |
| `ferra_channel_new(cap)` | `elf.rs:2575` | `cap <= 0` → `ferra_panic_chan_cap`; one alloc `72 + 8*cap`, explicit header init |
| `ferra_channel_send(box, v)` | `elf.rs:2634` | closed → panic; full → futex-wait on `full_seq`; else enqueue + wake 1 |
| `ferra_channel_recv(box)` | `elf.rs:2728` | drain-before-close check; empty + senders>0 → futex-wait on `empty_seq`; returns `Option` box via `ferra_enum_new` |
| `ferra_channel_clone_sender(box)` | `elf.rs:2826` | `senders += 1` under lock |
| `ferra_channel_sender_drop(box)` | `elf.rs:2843` | `senders -= 1`; last → wake receiver; `(0, closed)` → free; null-safe |
| `ferra_channel_receiver_drop(box)` | `elf.rs:2908` | `closed = 1`; wake **all** senders; `(0, closed)` → free; null-safe |
| `ferra_panic_chan_closed` | `elf.rs:~1769` | writes `send on closed channel\n`, exits 101 |
| `ferra_panic_chan_cap` | `elf.rs:~1774` | writes `channel capacity must be positive\n`, exits 101 |
| `ferra_exit` / `_start` / `IR_EXIT` | `elf.rs:1096, 2054`; `codegen.rs:68, 586` | **`exit_group` (231)**, not `exit` (60) — `main` returning or any panic ends **all** threads |

Windows variants exist only in the Rust compiler (`CreateThread`,
`SRWLOCK` + `CONDITION_VARIABLE`, `ExitProcess`) — out of scope here (§0.3).

### Ferra compiler today — absent, with two traps

- `codegen_runtime.fer`, `runtime_emit` (~1429): emits alloc/free/realloc,
  write/str helpers, `ferra_panic_divzero` / `ferra_panic_index` /
  `ferra_panic_oom`, string/vec/slice/enum helpers, args/read helpers.
  **No** mutex/thread/channel/futex/trampoline helper exists. The header
  comment at `codegen_runtime.fer:109` even states "Single-threaded
  programs only (Ferra has no threads)" — that comment must be updated.
- **Trap 1 — exit is 60, not 231.** `codegen_codegen.fer:828` (`IR_EXIT`
  arm) and `:990` (`_start`, after `call main`) both do
  `x86_mov_imm32_reg(RAX, 60)`. `runtime_panic` (`codegen_runtime.fer:506`)
  also ends with syscall 60, exit code 101. In a multithreaded program
  that means: `main` returning exits only the main thread (detached
  workers keep the process alive / hang the harness), and a panic in a
  worker thread exits only that thread while a joiner blocks forever.
  Single-threaded behaviour is identical either way, which is why this
  has never been observed.
- **Trap 2 — the arena allocator does not zero reused memory.**
  `runtime_alloc` (`codegen_runtime.fer:120`) serves small blocks from a
  slab/arena (`ferra_arena_cur`/`ferra_arena_end`) and a freelist
  (`ferra_freelist`/`ferra_fecount`); a reused arena/freelist block is
  **not** zeroed (unlike the Rust direct-ELF `ferra_alloc`, which returns
  zeroed `mmap` pages). Any channel/mutex helper that relies on zeroed
  memory will read stale header words from a previous allocation. Every
  header word and every ring slot must be stored explicitly.
- `runtime_drop_helper` (`codegen_runtime.fer:62`) maps the six existing
  drop kinds to helpers and **falls through to `ferra_drop_vec_string`**
  for any unknown kind — a new drop kind without a helper arm would
  silently call the wrong helper (see G40).
- `codegen_codegen.fer:734` (`IR_DROP` arm): calls the helper, then zeroes
  the slot (`x86_mem_rbp … 0`) — this already gives the moved-from-slot
  drops-as-no-op semantics the Rust drops rely on.
- `ir_ir.fer`: instruction kinds 0–43 (`IR_DROP = 29`, `IR_CALL = 30`,
  `IR_EXIT = 39`, `IR_FLOATCONST = 40` … `43`). No `FnAddr`.

### Gaps

- **G39** — `ir_ir.fer` + `codegen_codegen.fer`: add `IR_FNADDR = 44`
  (a = callee-name index, mirroring the `IR_CALL`/`call_names` parallel-
  `Vec<String>` convention — decide whether `FnAddr` reuses `call_names`
  or gets its own name table; the IR printer in `ir_ir.fer` must handle
  the new kind), emit it in the `spawn` lowering arm (G06), and handle it
  in `codegen_emit_instr` (`lea <fn>(%rip), %reg` into the destination
  slot, resolved by the existing symbol fixups — the same machinery
  `x86_call_sym`/`x86_jcc_code` use). Verify `codegen_emit`'s up-front
  kind validation (`codegen_codegen.fer:917` comment) accepts the new
  kind.
- **G40** — `ir_ir.fer:145–150` + `codegen_runtime.fer:62`: add
  `IR_DROP_GUARD = 6`, `IR_DROP_SENDER = 7`, `IR_DROP_RECEIVER = 8`, and
  arms in `runtime_drop_helper` mapping them to `ferra_mutex_unlock`,
  `ferra_channel_sender_drop`, `ferra_channel_receiver_drop`. Do **not**
  rely on the `ferra_drop_vec_string` fallthrough — it would free the
  handle box as if it were a `Vec<String>`.
- **G41** — `codegen_runtime.fer`, `runtime_emit` (~1429): add
  `ferra_futex_wait` and `ferra_futex_wake` (syscall 202; the `x86_*`
  builder already has `x86_mov_imm32_reg` + `x86_syscall`, so this is
  assembly, not new infrastructure).
- **G42** — `codegen_runtime.fer`: add `runtime_mutex_new` /
  `runtime_mutex_lock` / `runtime_mutex_unlock` (16-byte box
  `[lock:8][value:8]`; `lock xchg` + `pause` spin; null-safe unlock),
  written with the `x86_*` builder API (not raw bytes — the Rust versions
  in `elf.rs` are byte emitters and must be *translated*, not copied).
- **G43** — `codegen_runtime.fer`: add `runtime_thread_spawn` /
  `runtime_thread_trampoline` / `runtime_thread_join` — `clone` (56,
  flags `0x50F00`), 8 MiB `ferra_alloc` stack, handle box
  `[done:8][stack_ptr:8][result:8]`, child stores result → sets `done` →
  futex-wakes → `exit` (60, child only). Preserve the callee-saved
  registers across `clone` exactly as `elf.rs:2372` does (`rbx`/`r12–r14`
  hold the fn/stack/handle across the syscall — the Rust comment at
  ~2383 documents why). The trampoline must be emitted as its own code
  symbol in `runtime_emit`, like the other helpers.
- **G44** — `codegen_runtime.fer`: add the six channel helpers
  (`runtime_channel_new` / `runtime_channel_send` /
  `runtime_channel_recv` / `runtime_channel_clone_sender` /
  `runtime_channel_sender_drop` / `runtime_channel_receiver_drop`) per
  docs/design/V1.3.md §5.1–§5.2, **with explicit initialisation of every header word
  and every ring slot** (Trap 2 — the arena/freelist reuses memory), 64-bit
  `72 + 8 * cap` size computation, `cap <= 0` → `ferra_panic_chan_cap`,
  check orders load-bearing (`recv`: `len > 0` before `senders == 0`;
  `send`: `closed == 1` before `len < cap`), wake counts load-bearing
  (1 on send/recv, `0x7fffffff` on receiver drop), `recv` returns the
  `Option` box via the existing `runtime_enum_new` (`ferra_enum_new`
  equivalent, 16-byte `[tag:8][payload:8]`).
- **G45** — `codegen_codegen.fer:828` (`IR_EXIT` arm) and `:990` (`_start`)
  and `codegen_runtime.fer:506` (`runtime_panic` tail): change syscall 60
  (`exit`) to 231 (`exit_group`) in all three places, so `main` returning
  and any panic end the whole process. Single-threaded behaviour is
  unchanged (same exit code). Note the trampoline (G43) is the **only**
  place that must keep `exit` (60) — it ends one thread, not the process.
- **G46** — `codegen_runtime.fer`, `runtime_emit`: add the two panic
  helpers `ferra_panic_chan_closed` (`send on closed channel\n`, 25
  bytes) and `ferra_panic_chan_cap` (`channel capacity must be positive\n`,
  33 bytes) via the existing `runtime_panic` constructor (same shape as
  the `ferra_panic_divzero` call at ~1445), and update the stale
  "Single-threaded programs only" comment (`codegen_runtime.fer:109`).
- **G47** — `codegen_x86.fer`: verify (do not assume) that the `x86_*`
  builder has every primitive the new helpers need — `lock xchg`
  (atomic op with `lock` prefix), `pause` (`0xF3 0x90`), `syscall`,
  64-bit `shl`/remainder for ring indexing (`head % cap` / `tail % cap`
  — `cap` is a runtime value, so this is a real `div`, not a shift),
  and RIP-relative `lea` for the `FnAddr` arm (G39). If a primitive is
  missing, add the `x86_*` builder function first; the runtime helpers
  depend on it.

## 7. Driver version string sync

### Rust behaviour

`Cargo.toml` version is `1.3.0`; the Rust driver's `--version` reports
`ferra 1.3.0`.

### Ferra compiler today — stale

- `driver.fer:98`: `driver_version()` returns `"ferra 1.2.0"`.
- `driver.fer:102`: help text says `Ferra 1.2.0 — …`.
- `test_driver.fer:414,419` asserts the help contains `Ferra 1.2.0` and
  `driver_version() == "ferra 1.2.0"` — so the version sync requires a
  test-expectation update too, or the driver suite goes red.
- This is the known symptom in `.agents/plan.md` ("Ferra driver reports
  `ferra 1.2.0`, Rust compiler `ferra 1.3.0` (version strings not yet
  synced; `s1-version` harness check fails)").

### Gaps

- **G48** — `driver.fer:98,102`: `ferra 1.2.0` → `ferra 1.3.0` in both
  strings. (Also check `main.fer` and any other `1.2.0` literal — the
  grep in §0 found only these two.)
- **G49** — `ferra-src-clean/test_driver.fer:414,419`: update the version
  assertions to `1.3.0` (and the `check_clean_driver_outputs.sh` harness
  expectations if they pin the version string).

## 8. Other gaps

- **G50** — Test-driver coverage is zero for these features today. No
  `test_*.fer` file mentions threads, mutexes, channels, `Send`, or
  destructuring (verified by grep). Add, following the PORT-V1.1 pattern
  (new fixtures under `ferra-src/{typecheck,borrowck}_cases/`, driver
  counts updated):
  - `test_parser.fer`: `let (a, b) = (1, 2);`, annotated
    `let (x, y): (i32, String) = …;`, empty-pattern and missing-`=` errors.
  - `test_typecheck.fer`: valid `spawn`/`Mutex`/`channel` programs +
    the negative needles — docs/design/V1.2.md §7 (borrowed arg, `MutexGuard` arg,
    struct arg, unknown fn, double join is borrowck) and docs/design/V1.3.md §7.3
    (10 channel negatives, exact §4.4 messages).
  - `test_borrowck.fer`: double `lock()`, double `join()`, use of moved
    spawn arg, use-after-send, moved `Sender` after `spawn`, move-out of
    `*guard` (non-`Copy`).
  - `test_ir.fer`: new `IR_TY_*` / `IR_DROP_*` / `IR_FNADDR` oracle rows
    (the 18 oracles in `ferra-src/ir_oracle/` were regenerated for v1.1;
    the same regeneration step applies).
  - `test_codegen_smoke.fer` / `test_codegen.fer`: runtime-helper
    presence (`ferra_thread_spawn`, `ferra_channel_new`, … in emitted
    code) and the `exit_group` (231) bytes in `_start` / `IR_EXIT`.
  - `test_driver.fer`: version `1.3.0` (G49).
- **G51** — End-to-end fixtures: the Rust-side fixtures already exist and
  must be built + run under the ported compiler with byte-identical output
  to the Rust compiler:
  `tests/threads_spawn.fer` (5050), `tests/threads_parallel.fer` (5050),
  `tests/threads_mutex.fer` (4000), `tests/threads_detach.fer`
  (`main done`, exit 0), `tests/channels_basic.fer` (15),
  `tests/channels_strings.fer` (`hello`/`ferra`),
  `tests/channels_mpsc.fer` (1000), `tests/channels_close.fer`
  (`10/20/30/done/none`), `tests/channels_bounded.fer` (6),
  `tests/channels_pipeline.fer` (110), `tests/channels_nested.fer` (42),
  `tests/channels_vec.fer` (`3, 6`) — plus `--emit-asm` parity is
  **not** applicable (no asm backend, §0.3). Flake loop: `channels_mpsc`
  and `channels_pipeline` 20× each (docs/design/V1.3.md §7.4). Panic probes: exit 101
  + stderr needles `channel capacity must be positive` and
  `send on closed channel`.
- **G52** — `ir_opt.fer`: verify the optimiser does not need a new arm —
  it walks IR instructions; `FnAddr` and the new `Drop` kinds must at
  least pass through unchanged (constant folding must never fold across
  a `Call ferra_thread_spawn` / `ferra_channel_*` boundary). If the
  optimiser switches exhaustively on instruction kind, add the arm.
- **G53** — `--dump-ir` / `--dump-ast` parity: new `IR_TY_*` names must
  print as `Mutex<T>` / `MutexGuard<T>` / `JoinHandle<T>` / `Sender<T>` /
  `Receiver<T>` (G32) and `LetTuple` must print (G38), or the `test_ir` /
  `test_driver` oracle comparisons go red. The known HashMap djb2 vs
  FNV-1a `--dump-ir` difference is unaffected.
- **G54** — Bootstrap re-verification (after the port): rebuild
  stage-1 (Rust) → stage-2 → stage-3 from `ferra-src-clean/main.fer`;
  gate is stage-2 vs stage-3 byte-identical (`cmp` exit 0, keep the
  stage-3 file), fib 55 from both stage-2/3-built binaries, wc
  `4 13 75`, and the full Ferra driver suite green under port-stage2
  (current baseline: 308 pass + 2 documented differences — lexer 13,
  parser 32, loader/expand 47, typecheck 63, borrowck 53, IR 21+1,
  codegen-smoke 4, codegen 19+1, driver 56). Expect stage binaries to
  grow (v1.1 port added ~252 KB); record the sizes. Watch build RSS/time
  (clean-stage2 build was ~117 s / ~2.3 GB pre-RAM-opt; the RAM-opt slab
  allocator now in both emitters should keep it near 213 MB for the
  driver `check` — re-measure, do not assume).
- **G55** — Docs (implementer step, not this assessment): update
  `.agents/plan.md` (remove "Ferra-written compiler does not yet support
  v1.2 threads / v1.3 channels" and the version-sync line), `docs/INDEX.md`
  if a doc is added, and the SPEC §8/§10 entries are already written for
  the Rust side — add one line noting the Ferra-written compiler now
  supports v1.2/v1.3. No SPEC semantics change: the port implements the
  existing spec, it does not redesign it.

## 9. Phased implementation order

Phases are ordered by dependency; do not start a later phase until the
earlier one's gates are green. Each phase ends with `cargo test` (once the
tree compiles again, §0.1) + the Ferra driver suite under a fresh stage-1
built from `ferra-src-clean/main.fer`.

| Phase | Work | Gaps | Depends on | Gate |
|---|---|---|---|---|
| **P0** | Re-establish the Rust baseline. Confirm `cargo test` compiles and the §7 fixtures pass from a clean tree (v2.0 coordinator's fix, §0.1). Do not start port work on a red baseline. | — | v2.0 tree fix | `cargo test` green; fib 55; threads 5050/4000; channels 15/1000/110 |
| **P1** | Predicates + `Copy` + payload-error helper. Pure functions, no callers yet — unit-testable through the drivers. | G18–G23 | P0 | New driver tests for the predicates (via annotation checks) |
| **P2** | Type resolution + `spawn`/`Mutex::new`/`channel()` + method arms (`lock`/`join`/`send`/`recv`/`clone`) + `LetTuple` in the type checker. | G01, G02, G07–G09, G24–G26, G35 | P1 | `check` accepts the §7 positive fixtures (still fails at borrowck/IR — expected); all negative needles exact |
| **P3** | Tuple destructuring everywhere else: parser, AST print, expand, loader lists, borrowck, IR lowering. (Parser first within the phase — nothing downstream can be tested without it.) | G33, G34, G36–G38 | P2 (typecheck arm) | `channels_basic.fer` parses + typechecks; parser/typecheck driver tests green |
| **P4** | Borrow checker: `expr_ty`/`check_call` arms, guard loans, move-out ban, `LetTuple` binding. | G03, G04, G10–G13, G27, G28 | P2 | Double-lock / double-join / use-after-send rejected with exact messages; valid programs pass borrowck |
| **P5** | IR types + lowering: new `IR_TY_*`, `ir_ast_ty` arms, `Mutex::new`/`channel`/`spawn`/`lock`/`join`/`send`/`recv`/`clone` arms, guard deref, drop kinds, `FnAddr` instruction. | G05, G06, G14–G17, G29–G32 | P2, P4 | `--dump-ir` for the §7 fixtures matches the Rust compiler (modulo the known HashMap hash difference) |
| **P6** | Runtime: futex helpers, mutex helpers, thread spawn/join + trampoline, six channel helpers, two panic strings, `exit_group` in all three places. | G39–G47 (except G39 codegen half is P5) | P5 | `threads_spawn` = 5050, `threads_mutex` = 4000, `channels_basic` = 15 under a fresh stage-1 |
| **P7** | Version sync + driver tests + e2e fixtures + flake loop. | G48–G51 | P6 | All 12 §7 fixtures byte-identical to Rust; mpsc + pipeline 20× each; panic probes exit 101 |
| **P8** | Re-bootstrap stage-1 → 2 → 3, full driver suite under port-stage2, docs. | G52–G55 | P7 | Stage-2 vs stage-3 byte-identical; drivers 308+new green; `.agents/plan.md` updated |

Notes on the order:

- **P1 before P2** because every checker arm in P2 calls the predicates;
  writing the arms first means compiling against helpers that do not exist.
- **P3 (parser) is split out of P2 deliberately**: the parser change is
  small and unblocks every channel test, but the typecheck arm (G35) can
  be written against the AST layout before the parser produces it.
- **P4 before P5**: the borrow checker is the soundness gate — lowering
  code that has not been borrow-checked will miscompile silently (e.g. a
  double `lock()` that the IR happily lowers into a deadlock).
- **P6 is the only phase that writes machine code.** Keep it last among
  the compiler phases so that a runtime bug is debugged against a
  checker/IR that is already known-good. Within P6, do mutexes first,
  then threads, then channels (channels reuse the mutex spinlock + futex
  helpers).
- **P7's flake loop is a gate, not a nicety**: a flaky `channels_mpsc`
  is a real bug in the futex/wake logic (docs/design/V1.3.md §7.4). Do not "fix" it
  by re-running once.

## 10. Risks (ranked)

1. **Guard-loan semantics in the Ferra borrow checker (G11–G13).** The
   Ferra borrow checker is a from-scratch reimplementation over flat
   `Vec<i32>` state (loans, paths, origins as strided arrays), not a port
   of the Rust borrow checker's data structures. Adding a new loan kind
   (guard holds a mutable loan of its mutex), extending its liveness to
   scope end in `bc_pop_scope`, and transferring it on guard moves must
   interact correctly with the existing `bc_kill_dead_loans` /
   `bc_transfer_loans` machinery. Failure modes are both directions:
   a missed loan silently accepts a double `lock()` (deadlock at runtime,
   not a compile error), and an over-eager loan falsely rejects valid
   programs and breaks existing driver tests. Mitigation: port the
   `guard_vars` + `create_borrow` pattern exactly (P4), with dedicated
   negative tests *before* the IR phase.
2. **Runtime helpers translated to the Ferra `x86_*` builder (G42–G44,
   G47).** The Rust helpers are byte emitters; the Ferra versions must be
   rewritten against the `x86_*` builder API, including `lock xchg`,
   `pause`, raw syscalls (`clone` 56, `futex` 202, `exit_group` 231),
   callee-saved register discipline across `clone`, and 64-bit ring
   arithmetic (`head % cap` is a real division). A bug here is a hang or
   a segfault in a *compiled program*, not a compiler error, and the
   failure is timing-dependent. Mitigation: mutexes first (smallest
   helper set), then one-thread spawn/join, then channels; run the 20×
   flake loop (P7) before calling P6 done. The v1.3 implementer already
   found one such bug in the Rust emitter (`CC_JE` vs `CC_JNE` in
   `emit_channel_sender_drop`) — expect at least one equivalent in the
   Ferra translation.
3. **Arena/freelist memory is not zeroed (G44, Trap 2).** The Rust channel
   design leans on `mmap`-zeroed pages in the direct-ELF path; the Ferra
   runtime's slab/arena + freelist reuses memory. If `ferra_channel_new`
   (or `ferra_mutex_new`) leaves any header word or ring slot unstated,
   a channel can observe a stale `closed = 1` / `senders = 0` / nonzero
   `len` from a previous allocation — a flaky, allocation-history-
   dependent failure. Mitigation: explicit stores for every word in the
   helper; a dedicated test that allocates, frees, and reallocates
   channels in a loop.
4. **`FnAddr` is a new IR instruction kind through the whole backend
   (G39).** The Ferra IR has no function-address instruction; adding one
   touches the IR constants, the printer, the lowerer, the optimiser
   walk, and codegen's symbol fixups. If any layer drops or mis-handles
   the new kind, `spawn` either fails to compile or calls the wrong
   address (a jump into arbitrary code). Mitigation: add the kind early
   in P5 with a dedicated codegen-smoke test that the emitted bytes
   contain a RIP-relative `lea` of the thread function.
5. **Scope-end drop ordering for the pipeline test (G31).** The
   `channels_pipeline` fixture hangs (not fails) if a stage's local `tx`
   drops *after* the thread's return value leaves the function. The
   Ferra epilogue (`ir_drop_scopes_above` + return lowering) must drop
   locals before the return — verify this ordering explicitly; a hang
   here looks like a runtime bug but is an IR bug.
6. **Baseline instability from the parallel v2.0 work (§0.1).** The Rust
   compiler does not build in this tree right now, so the port's ground
   truth (exact messages, fixture outputs) cannot be re-measured until
   the v2.0 coordinator's tree compiles. The port itself touches
   `ferra-src-clean/` + `tests/` + docs only, so there is no direct
   merge conflict — but any verification step that shells out to `cargo
   test` or a fresh Rust-built stage-1 is blocked until P0. Do not work
   around this by vendoring a stale Rust binary; fix the tree, then
   verify.
7. **Silent wrong-helper fallthrough (G40).** `runtime_drop_helper`
   returns `ferra_drop_vec_string` for any unknown drop kind. A missing
   arm for `IR_DROP_GUARD`/`SENDER`/`RECEIVER` would not error — it
   would free a mutex/channel box as a `Vec<String>`. Mitigation: add
   the arms together with the constants in the same commit, and add a
   codegen-smoke test asserting the helper names appear in emitted code.

## Appendix A — Gap index (55 gaps)

| Gap | Area | Ferra file(s) | Change |
|---|---|---|---|
| G01 | `JoinHandle` type | `types_typecheck.fer` (`tc_resolve_type`) | New arm, single-slot check |
| G02 | `spawn` typecheck | `types_typecheck.fer` (`tc_infer_call`) | New arm, full check order + messages |
| G03 | `spawn`/`join` bc types | `borrowck_borrowck.fer` (`bc_expr_ty_call`) | New arms |
| G04 | `spawn`/`join` bc uses | `borrowck_borrowck.fer` (`bc_check_call`) | Arg 1 Move only; `join` base Move |
| G05 | `JoinHandle` IR type | `ir_ir.fer`, `ir_lower.fer` (`ir_ast_ty`) | `IR_TY_HANDLE` + arm |
| G06 | `spawn`/`join` lowering | `ir_lower.fer` (`ir_lower_call`) | `FnAddr` + `ferra_thread_spawn`; `join` arm |
| G07 | `Mutex`/`Guard` types | `types_typecheck.fer` (`tc_resolve_type`) | New arms, inner restriction |
| G08 | `Mutex::new` | `types_typecheck.fer` (`tc_infer_call`) | New arm, expected-type inner |
| G09 | `lock` | `types_typecheck.fer` (`tc_infer_call`) | Method arm |
| G10 | `Mutex` bc types | `borrowck_borrowck.fer` (`bc_expr_ty_call`, `bc_expr_ty`) | `Mutex::new`/`lock`/deref arms |
| G11 | `lock` bc uses | `borrowck_borrowck.fer` (`bc_check_call`) | Write use + mutable loan |
| G12 | Guard loans | `borrowck_borrowck.fer` (`bc_pop_scope`, `bc_transfer_loans`) | `guard_vars` + scope-end extension |
| G13 | Guard move-out ban | `borrowck_borrowck.fer` (`bc_check_expr` Deref) | Non-`Copy` move-out error |
| G14 | `Mutex` IR types | `ir_ir.fer`, `ir_lower.fer` (`ir_ast_ty`) | `IR_TY_MUTEX`/`GUARD` + arms |
| G15 | `Mutex::new`/`lock` lowering | `ir_lower.fer` (`ir_lower_call`) | `ferra_mutex_new`/`lock` calls |
| G16 | Guard deref | `ir_lower.fer` (Deref lowering) | `LoadOff`/`StoreOff` offset 8 |
| G17 | Guard drop | `ir_ir.fer`, `ir_lower.fer` (`ir_emit_drop_value`) | Heap type + `IR_DROP_GUARD` |
| G18 | `ty_is_send` | `types_ty.fer` / `types_typecheck.fer` | New predicate (struct-aware) |
| G19 | `ty_is_sync` | `types_ty.fer` / `types_typecheck.fer` | New predicate, no enforcement site |
| G20 | `ty_is_single_slot` | `types_ty.fer` | New predicate |
| G21 | `ty_mutex_inner_ok` | `types_ty.fer` | New predicate |
| G22 | `Mutex: Copy` | `types_ty.fer` (`ty_is_copy`) | `TY_NAMED` `Mutex` exception |
| G23 | Payload-error helper | `types_typecheck.fer` | `channel_payload_error`, ordered checks |
| G24 | `Sender`/`Receiver` types | `types_typecheck.fer` (`tc_resolve_type`) | New arms via G23 |
| G25 | `channel()` | `types_typecheck.fer` (`tc_infer_call`) | New arm, expected-type `T`, default `i32` |
| G26 | `send`/`recv`/`clone` | `types_typecheck.fer` (`tc_infer_call`) | Method arms, name-first dispatch |
| G27 | Channel bc types | `borrowck_borrowck.fer` (`bc_expr_ty_call`) | `channel`/`send`/`recv`/`clone` arms |
| G28 | Channel bc uses | `borrowck_borrowck.fer` (`bc_check_call`) | `cap` Read; value Move; handles Read |
| G29 | `Sender` IR types | `ir_ir.fer`, `ir_lower.fer` (`ir_ast_ty`) | `IR_TY_SENDER`/`RECEIVER` + arms |
| G30 | Channel lowering | `ir_lower.fer` (`ir_lower_call`) | `channel` tuple build; `send`/`recv`/`clone` |
| G31 | `Sender` drop | `ir_ir.fer`, `ir_lower.fer` | Heap types + `IR_DROP_SENDER`/`RECEIVER` |
| G32 | IR type kind numbers | `ir_ir.fer` | Kinds 17–21 + constructors + printing |
| G33 | `LetTuple` AST | `ast_ast.fer` | `AST_STMT_LET_TUPLE = 106` + layout |
| G34 | `LetTuple` parser | `parser_parser.fer` (`parse_stmt`) | `(` pattern branch |
| G35 | `LetTuple` typecheck | `types_typecheck.fer` (stmt checker) | Annotation/value/element binding |
| G36 | `LetTuple` borrowck | `borrowck_borrowck.fer`, `borrowck_liveness.fer` | Bind arm + liveness |
| G37 | `LetTuple` IR | `ir_lower.fer` (stmt lowering) | Bind names to tuple slots |
| G38 | `LetTuple` aux | `ast_print.fer`, `expand_expand.fer`, `modules_loader.fer` | Print / rewrite / loader lists |
| G39 | `FnAddr` instruction | `ir_ir.fer`, `ir_lower.fer`, `codegen_codegen.fer` | `IR_FNADDR = 44` end to end |
| G40 | Drop-kind helpers | `ir_ir.fer`, `codegen_runtime.fer` (`runtime_drop_helper`) | Kinds 6–8 + helper arms |
| G41 | Futex helpers | `codegen_runtime.fer` (`runtime_emit`) | `ferra_futex_wait`/`wake` |
| G42 | Mutex runtime | `codegen_runtime.fer` | `ferra_mutex_new`/`lock`/`unlock` |
| G43 | Thread runtime | `codegen_runtime.fer` | `spawn`/`trampoline`/`join` |
| G44 | Channel runtime | `codegen_runtime.fer` | Six `ferra_channel_*` helpers, explicit init |
| G45 | `exit_group` | `codegen_codegen.fer`, `codegen_runtime.fer` | 60 → 231 in `_start`, `IR_EXIT`, `runtime_panic` |
| G46 | Channel panics | `codegen_runtime.fer` (`runtime_emit`) | `ferra_panic_chan_closed`/`_cap` |
| G47 | x86 primitives | `codegen_x86.fer` | Verify `lock xchg`/`pause`/`div`/RIP `lea` exist |
| G48 | Version strings | `driver.fer` | `1.2.0` → `1.3.0` (2 sites) |
| G49 | Version test | `ferra-src-clean/test_driver.fer` | Update assertions |
| G50 | Driver coverage | `ferra-src-clean/test_*.fer` + `ferra-src/*_cases/` | Parser/typecheck/borrowck/IR/codegen tests |
| G51 | E2E fixtures | `tests/threads_*.fer`, `tests/channels_*.fer` | Build + run under port-stage2/3 |
| G52 | Optimiser | `ir_opt.fer` | `FnAddr`/new drops pass through |
| G53 | Dump parity | `ir_ir.fer`, `ast_print.fer` | New type/stmt printing |
| G54 | Re-bootstrap | (verification only) | Stage-1→2→3 byte-identity + drivers |
| G55 | Docs | `.agents/plan.md`, `docs/INDEX.md` | Mark port done; SPEC one-liner |

## Appendix B — Exact error messages to replicate (Rust wording, byte-identical)

Spawn: `` `std::thread::spawn` takes 2 arguments, got {} ``;
`` `std::thread::spawn` expects a function name as its first argument ``;
`thread function '{f}' not found`;
`thread function '{f}' is generic; generic thread functions are not supported in v1.2`;
`thread function '{f}' must take exactly 1 argument, got {}`;
`argument to thread function '{f}' has wrong type: expected '{p}', found '{a}'`;
`cannot send a borrowed value to another thread: type '{t}' contains a reference`;
`type '{t}' is not Send and cannot be sent to another thread`;
`type '{t}' cannot be sent to another thread: only single-slot values can cross a thread boundary`;
same three with "returned from a thread" for the return type.
`Mutex`: `` type `Mutex<{t}>` is not supported in v1.2: a mutex can only protect an integer, `bool`, `char`, `f32`/`f64` or `String` value ``;
`` type `JoinHandle<{t}>` is not supported in v1.2: only single-slot values can cross a thread boundary ``.
Methods: `` type `{t}` has no method `lock()` `` / `` `join()` `` /
`` `send()` `` / `` `recv()` `` / `` `clone()` ``.
Channels: `` `std::sync::mpsc::channel` takes 1 argument, got {} ``;
`argument to 'std::sync::mpsc::channel' has wrong type: expected 'i32', found '{t}'`;
`cannot send a borrowed value through a channel: type '{t}' contains a reference`;
`type '{t}' is not Send and cannot be sent through a channel`;
`type '{t}' cannot be sent through a channel: only single-slot values can be sent through a channel`;
`argument to 'send' has wrong type: expected '{t}', found '{a}'`;
`` `send` takes 1 argument, got {} ``; `` `recv` takes 0 arguments, got {} ``.
Destructuring: `tuple pattern 'let () = ...' is empty; bind at least one name`;
`expected '=' in 'let (a, b) = ...'`;
`mismatched types in 'let ({names})': expected a tuple of {n} element(s), found '{t}'`;
`mismatched types in 'let ({names})': expected '{a}', found '{v}'`.
Borrowck: `use of moved value '{v}' (moved at line {n})` (double join,
use-after-spawn, use-after-send); double-lock family per docs/design/V1.2.md §3.2;
`cannot move out of a mutex guard; the protected value stays in the mutex`.
Runtime panics (exit 101, stderr): `send on closed channel`;
`channel capacity must be positive`.
