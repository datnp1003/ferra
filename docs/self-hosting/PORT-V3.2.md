# Port v3.2.0 (concurrency, complete) into the Ferra-written compiler

> Status: **done and verified** (2026-12-10).
> Base lineage: `ferra-src-clean/` (v3.1.0 port, local HEAD `40e5c6a` at
> start; see §8).
> Rust compiler: v3.2.0 feature-complete (design doc
> `docs/design/V3.2.md`; `cargo test` 474/474).
> All docs in English. Nothing pushed to GitHub.
>
> The Ferra-written compiler emits Linux x86-64 direct ELF only — no
> `--emit-asm`, no `--target` macOS/Windows/ARM64 (`driver.fer` header:
> "`--emit-asm` is not supported: direct ELF is the only backend"). So
> this port covers only the Linux x86-64 direct-ELF path; the
> macOS/Windows/ARM64 work in the Rust compiler (atomics, sleep/yield,
> select on x86-64; gating on macOS ARM64) has no Ferra counterpart.
> The port gate is the same as v3.1 (§10.3 of the v3.1 port doc):
> re-bootstrap stage-2 vs stage-3 byte-identical, fixtures
> byte-identical under the Rust compiler and port-stage3, negative
> tests producing the same errors under both compilers.

## 0. Baseline and outcome (measured in this run)

| Check | Result |
|---|---|
| `cargo test` | **474/474 pass** (458 unit + 7 http_e2e + 9 lsp_sessions) |
| Local HEAD at start | `40e5c6a` (v3.1.0 released; `cargo test` 454/454) |
| Local HEAD at end | `1f5be34` + this doc (see §8) |
| Re-bootstrap | port-stage1 (4,231,640 bytes, built by Rust compiler) → port-stage2 (4,231,583 bytes) → port-stage3 (4,231,583 bytes); **stage-2 vs stage-3 byte-identical** (`cmp` exit 0), both `ferra 3.1.0`; stage-3 kept at `/tmp/port32/stage3` for this run |
| fib / wc | 55 / 4 13 75 under port-stage3 |
| threads spawn / mutex | 5050 / 4000 under port-stage3 |
| channels mpsc / pipeline | 1000 / 110 under port-stage3 |
| threads_alloc | `22000 22000` under port-stage3 (3 runs) |
| package wc | 4 13 75 under port-stage3 (project mode) |
| v3.2 fixtures | All 11 byte-identical stdout under Rust and port-stage3: atomics_basic `43 1 0 99`, atomics_threads `1000`, thread_sleep `slept yielded`, channels_try `1 0 1 -1`, channels_unbounded `1000`, channels_unbounded_threads `1000`, channels_select `1 42 0 -1`, mutex_try_lock `1 0 1 0`, scope_basic `5 1 hello`, scope_string `10 4 42 42`, mutex_contended `4000` |
| Scoped-thread negatives | Same message text under both compilers on all 8 (t1–t8: owned arg, owned-param fn, borrowed return, moved value, out-of-scope block local, borrow of temporary, conflicting `&mut`, double `try_lock`) |
| net_http_smoke | `ok` × 3 under port-stage3 (and under the Rust compiler); http_parse + http_json fixtures byte-identical under port-stage3 |
| Contended-mutex benchmark | **0 ms CPU over ~1006 ms wall** under port-stage3 (futex wait; gate < 5% of one core) |
| Test drivers under port-stage3 | parser 33/33, borrowck 53/53, typecheck 63/63, ir 22 + 1 documented diff, codegen 16/16 compare, codegen smoke 4/4, driver 94/94 + compare harness 22/22, manifest 43/43, resolve 26/26, loader-project 26/26, fmt 228/228, json 79/79, analysis 31/31, lexer 13/13, loader-expand 47/47 |
| E2E harness (`check_port_e2e.sh`) | **59/59** under port-stage3 |
| LSP harness (`check_lsp.sh`) | **60/60** under port-stage3 |
| `ferra fmt --check` | Clean on all v3.2 fixtures + `net_http_smoke` under the Rust compiler |
| B2 (write_all slice-box leak) | **Subsumed by B4** — no Ferra site existed; the Ferra `write_all` lowering was written with the fix built in from day one (§2) |
| B4 (port `std::net`) | **Done, TCP minimum** — `bind`/`accept`/`connect`/`read_up_to`/`write_all`/`write_all_str`/`from_utf8`/drop-close (§3–§6). UDP remains (§7) |
| Q7/B8 (send-on-closed) | **Still open, Dat decides** — unchanged from the design doc; panic kept in v3.2 |

## 1. What the port covered

| Area (docs/design/V3.2.md) | Rust side | Ferra side |
|---|---|---|
| Runtime: futex Mutex (24-byte box, poison word), `try_lock`/`is_poisoned`, atomics, `sleep`/`yield_now`, unbounded/try channels, `select2` | `src/elf.rs`, `src/codegen.rs` (commit `ff88dd9`) | `codegen_runtime.fer`, `codegen_x86.fer` (`X86_R15`), `codegen_codegen.fer` rodata (commit `b3613a3`) |
| IR: atomic + socket IrTy kinds, `lock` → poison-checking entry, `try_lock`/`try_send`/`try_recv`/atomics/`scope`/net lowering | `src/ir.rs` (commit `3b3a775`) | `ir_ir.fer`, `ir_lower.fer` (commits `a10fcb8`, `9b1d8e8`) |
| Typechecker + borrowck: atomics, scope, try/select/unbounded, `try_lock`, net | `src/typecheck.rs`, `src/borrowck.rs` (commit `3b3a775`) | `types_ty.fer`, `types_typecheck.fer`, `borrowck_borrowck.fer`, `borrowck_liveness.fer` (commits `e7b2d72`, `9b1d8e8`) |
| ARM64/macOS/Windows emitters | `src/arm64_emit.rs`, `src/arm64_macho.rs` (commit `3b3a775`) | **No counterpart** — the Ferra compiler emits Linux x86-64 only |
| Fixtures + e2e tests (both emitters, Rust side) | `tests/*.fer`, `src/main.rs` (commit `8db0788`) | Verified under port-stage3 (§0); no separate `*_asm.fer` files — asm parity is the same fixture with `emit_asm: true` |
| `std::net` runtime (B4, TCP only) | `src/elf.rs` (pre-existing, v2.0) | `codegen_runtime.fer`, `codegen_codegen.fer` (commit `db92f68`, fixes in `e5143d0`) |
| `std::net` frontend (B4, TCP only) | `src/typecheck.rs`, `src/ir.rs`, `src/borrowck.rs` (pre-existing, v2.0) | `types_ty.fer`, `types_typecheck.fer`, `ir_ir.fer`, `ir_lower.fer`, `borrowck_borrowck.fer` (commit `9b1d8e8`) |

**Bootstrap constraint (held throughout):** the Ferra compiler's own source
must be compilable by the pre-port stage-1, so port code is written in
plain v3.1 Ferra only — it implements v3.2 features but never uses them.
Two Ferra language pitfalls hit while porting (both now in the port
notes): `&mut Vec<String>` does not coerce to `&Vec<String>` (reborrow
with `&*vnames`); nested `&mut *tys` / `&mut *irt` calls in one
expression are a double-mutable-borrow error (use temporaries).

## 2. B2 subsumed by B4 — no Ferra site

B2 is the `write_all` slice-box leak fixed in the Rust compiler by
commit `b47d5f7` (`lower_net_data_arg` in `src/ir.rs`: a whole-`&Vec<u8>`
borrow reads `(data, len)` straight from the Vec with no slice box; any
other fresh box is dropped via `DropKind::Slice` after the call on both
the Ok and Err paths; leak repro 500k calls: direct 33.4 MB → 21.5 MB,
asm 34.3–35.0 MB → 24.6 MB peak RSS).

The Ferra compiler had **no `std::net` lowering at all** before this
port (no `write_all`, no `TcpListener`/`TcpStream`/`UdpSocket` anywhere
in `ferra-src-clean/*.fer` except the freestanding-gate message and a
driver help string). So there was nothing to patch: the Ferra
`ir_lower_net_data_arg` (`ir_lower.fer`, just before `ir_lower_call`)
was written with the B2 semantics from day one — fast path for a
whole-`&Vec<u8>` borrow (`IR_VECDATA`/`IR_VECLEN` straight from the var
temp, slice box `-1`), fresh-box scan for `IR_SLICENEW`/`IR_SLICEOFARRAY`
emitted since the arg was lowered, drop after the call. The leak never
existed in the Ferra compiler. ROADMAP §8 should record B2 as closed
via B4, not as a separate port.

## 3. Bug fixed: `loader_remap` never remapped `let (a, b)` names (commit `056e430`)

**Symptom.** `net_http_smoke` failed under the Ferra stage-1 with
"unknown variable `tx`" at the `spawn(serve, tx)` line in `main`.
Bisected to: **any** library dependency breaks tuple destructuring —
even `let (a, b) = (1, 2);` fails in a package with a dep, while plain
`let` works in the same package and standalone single-file builds work.

**Root cause.** `loader_remap` Pass 2 in `modules_loader.fer` dispatches
on the owning node kind to remap children-list entries, but
`AST_STMT_LET_TUPLE` was in no branch. Its names list holds **strs
indices** (the parser stores `parse_expect_ident` results, which are
string-table indices), which need `+ soff` when the file is merged with
offsets — but they were never remapped, so after a merge the destructure
declared garbage names and the real names were unknown. Pass 1 *does*
remap the node's `lst` (the list start) and `a`/`b` (node indices) for
LET_TUPLE — only the Pass 2 entries were missing. Dependencies merge
first, main last, so main's destructure broke. Pre-existing since the
v2.0 package manager; never exercised because no v2.0/v2.1/v3.1 fixture
destructured a tuple inside a package with a dependency.

**Fix.** An `AST_STMT_LET_TUPLE` branch in Pass 2 (`+ soff` per entry),
plus the case added to the Pass 2 header comment. The Rust loader needs
no equivalent (owned `String` names — `src/modules.rs:1488` just clones
them).

**Audit.** Pass 2 was checked against every `ast_node_new` call site in
`parser_parser.fer` for other kinds whose lists hold strs indices: the
only other strs-index lists are the ASM options (handled separately) and
fn type params (handled by `loader_remap_type_params`). No other gap
found.

## 4. Bug fixed: `tc_check_block_stmts` never returned `Never` (commit `9b1d8e8`)

**Symptom.** The smoke fixture's `serve` failed under the Ferra stage-1
with "`match` arms have different types: `TcpListener` vs `()`" — its
`Err(e)` arm ends in bare `return;`, so the match should unify via
Never.

**Root cause.** `tc_check_block_stmts` (`types_typecheck.fer`) initialised
`tail = unit` and never yielded Never for a block ending in `return;`,
even though the `tc_block_always_returns` helper existed (used only for
fn bodies) and the match-arm code already handled Never arms. Pre-existing
Ferra gap, not v3.2-specific.

**Fix.** After the statement loop: `if tc_block_always_returns(p, start,
len) { return ty_never(&mut *tys); }` — mirrors Rust `check_block_stmts`
(`src/typecheck.rs:2081-2085`, v1.1 DOGFOOD item 7).

## 5. Guard bugs: method-dispatch name lists (commit `9b1d8e8`)

Two places dispatch on method name through a shared outer guard that
lists only some methods; the inner arms listed more methods than the
guard let through, so those arms were dead code:

- `bc_expr_ty_call` (`borrowck_borrowck.fer` ~line 2306): the guard
  listed only `lock`/`join`/`send`/`recv`/`clone`, so the `try_send`/
  `try_recv`/`try_lock`/`is_poisoned`/`load`/`store`/`compare_exchange`
  arms — and the new net arms — never executed (call type stayed -1).
  Harmless in practice for the v3.2 features (bool/() results need no
  move tracking; `try_lock` liveness keys on tc_info types), but wrong,
  and it matters for net: `accept`'s result type must be known so a
  `TcpStream` moved into `spawn` is tracked as moved. Guard extended
  with a comment explaining why.
- `ir_lower_call` (`ir_lower.fer` ~line 7170): the same shape — the outer
  `if` listed only the v3.2 concurrency methods, so `accept`/
  `read_up_to`/`write_all`/`write_all_str` fell through to the "no
  method" error (`http/src/lib.fer:239` `read_up_to`). Guard extended.

The typechecker's method dispatch has no shared guard (individual `if
mname == ...` blocks), so it was unaffected.

## 6. Net runtime port issues found by the smoke test (commit `e5143d0`)

Three bugs in the B4 runtime port (`codegen_runtime.fer`), all found by
running the smoke test under the Ferra stage-1 (the Rust compiler's
identical programs passed throughout):

1. **`x86_movzbq_indexed` hardcodes REX.R.** Its destination must be
   r8–r15; `runtime_net_parse_addr` used `%rcx` for the indexed byte
   loads, so the byte silently landed in `%r9` instead and every address
   failed to parse ("invalid address" for `127.0.0.1` and `localhost`
   alike). Fixed by using `%r11` (new `X86_R11` const in
   `codegen_x86.fer` — it was the one register constant missing from
   the set). All other `x86_movzbq_indexed` uses were audited: every
   other call site already uses r8/r9/r10. The disp-form `movzbq`
   (`x86_mem_base` with opcodes 15/182) is *not* affected — it computes
   the REX.R bit from the destination register.
2. **Wrong hand-computed hex for "loca"/"lhos".** The localhost
   immediates were `1633772908` / `1933728108` ("leaa"/garbage); the
   correct little-endian u32 values are `1633906540` (`0x61636f6c`) and
   `1936681068` (`0x736f686c`). Found by disassembling the emitted
   `ferra_net_parse_addr` and comparing against the Rust emitter. The
   constants now carry their hex in comments.
3. **Missing `IR_DROP_NET_SOCKET` arm in `runtime_drop_helper`.** A
   socket drop fell through to the default `ferra_drop_vec_string`,
   which read the fd as a Vec length and dropped garbage "strings" —
   segfault (address `0x8`) on the first socket drop after a
   `read_up_to`. Fixed to return `ferra_net_close`, like the Rust
   emitter (`src/elf.rs` `DropKind::NetSocket`): close the fd, zero the
   slot; the 8-byte box itself is arena memory and is not freed, exactly
   like Mutex boxes. Diagnosed with `strace` (Vec munmap, then the
   fault) — the read helper itself disassembles byte-faithful to Rust.

Also fixed in the same commit: the `try_lock` double-lock liveness gap
was fixed earlier in `e7b2d72` (`bc_live_check_block` extends a guard
variable's liveness to scope end for `Option<MutexGuard<T>>` as well as
bare `MutexGuard`); and a `ferra fmt` idempotency fix in `1f5be34`
(split the `from_utf8` type check out of its `if` condition — the
one-line form with a nested `ir_ty_a` call rewrapped differently on the
second fmt pass, failing `test_fmt` on `ir_lower.fer`).

## 7. What remains (not in v3.2)

- **UDP.** `UdpSocket::bind`, `send_to`, `recv_from`,
  `ferra_net_put_u32` are not ported (no Ferra arm anywhere; `bind`
  falls through to unknown-function). The runtime has no UDP helpers and
  the rodata has no `send failed` / `recv failed` strings. The TCP
  minimum is exactly what `net_http_smoke` + `packages/http` need.
  Documented in `docs/releases/RELEASE-v3.2.0.md` and ROADMAP §8.
- **Q7/B8 (send-on-closed).** Unchanged: `send`/`try_send` on a closed
  channel keep the panic in v3.2, pending Dat's decision (keep panic vs
  return `Result<(), T>`). See `docs/design/V3.2.md` §9.
- **Freestanding `String::from_utf8` latent issue (pre-existing).** The
  freestanding rodata entry `.Lferra_net_utf8_err` is bare bytes
  (`codegen_rodata_str`) while `ferra_string_from` reads a length
  prefix — the same latent shape as Rust's `build_rodata_freestanding`.
  Only reachable if a freestanding program calls `String::from_utf8`
  with invalid UTF-8. Left as-is.
- **`ferra-src-clean/clean-stage1` is stale.** It reports `ferra 2.0.0`
  (Dec 9) and is what `check_clean_driver_outputs.sh` hardcodes as S1;
  run against it the harness shows 4 mismatches (version, 2× dump-ir,
  dump-tokens). Against port-stage3 the same harness is **22/22**.
  The stale binary should be rebuilt or the harness repointed; not done
  in this milestone (the script is not part of the deliverable).
- **Poisoning is unreachable in v3.2.** The word, checks, and API exist,
  but no path can poison a mutex because any panic exits the whole
  process (exit 101, no unwinding). See `docs/design/V3.2.md` §5.

## 8. Commits (local only, not pushed)

| Commit | What |
|---|---|
| `ff88dd9` | v3.2: design doc + Rust runtime for atomics, sleep/yield, unbounded/try channels, select, futex Mutex |
| `3b3a775` | v3.2: Rust compiler — atomics, sleep/yield, scope, try/select/unbounded, try_lock (IR/typecheck/borrowck + ARM64 + macOS fixes) |
| `8db0788` | v3.2: fixtures + e2e tests (11 fixtures, 20 new e2e tests, scope negatives) |
| `b3613a3` | v3.2: Ferra compiler — concurrency runtime port |
| `a10fcb8` | v3.2: Ferra compiler — IR types + lowering for atomics, sleep/yield, scope, try/select/unbounded, try_lock |
| `e7b2d72` | v3.2: Ferra compiler — typechecker + borrowck for the concurrency features (incl. the `Option<MutexGuard>` liveness fix) |
| `db92f68` | v3.2: Ferra compiler — `std::net` runtime port (B4, TCP only) |
| `056e430` | v3.2: Ferra compiler — remap let-tuple names in loader merge (§3) |
| `9b1d8e8` | v3.2: Ferra compiler — `std::net` frontend port (B4, TCP only) + Never-block fix (§4) + dispatch-guard fixes (§5) |
| `e5143d0` | v3.2: Ferra compiler — fix net port issues found by the smoke test (§6) |
| `1f5be34` | v3.2: Ferra compiler — split from_utf8 type check for fmt idempotency (§6) |
| (this doc) | `docs/self-hosting/PORT-V3.2.md` + version bump + release notes (§9) |

## 9. Version bump and release

After verification (§0), version bumped 3.1.0 → 3.2.0 (`Cargo.toml`,
SPEC header, README, Ferra driver version strings, VS Code extension,
FAQ status line, `.agents/plan.md`) and `docs/releases/RELEASE-v3.2.0.md`
written. Tagging and creating the GitHub release are Dat's manual steps,
as in v3.1.0.
