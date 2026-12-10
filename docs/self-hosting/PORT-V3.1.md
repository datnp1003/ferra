# Port v3.1.0 (freestanding, raw pointers, inline asm, `volatile`) into the Ferra-written compiler

> Status: **done and verified** (2026-12-10).
> Base lineage: `ferra-src-clean/` (v2.1.0 port, commit `13391af`).
> Rust compiler: v3.1.0 feature-complete (`13391af`; docs/SPEC.md v3.1;
> docs/design/V3.1.md §14 records the as-built deviations — this port matches the
> **as-built** behaviour, not the original design text, where they differ).
> All docs in English. Nothing pushed to GitHub; originally numbered
> v3.0.0, re-versioned to v3.1.0 after Dat published v3.0.0 from a tree
> without these features; `ferra-logo-final.png` untouched.
>
> The Ferra-written compiler **emits** freestanding code; it never runs
> freestanding itself (docs/design/V3.1.md §10). The port gate is §10.3: re-bootstrap
> stage-2 vs stage-3 byte-identical, freestanding fixtures byte-identical
> under the Rust compiler and port-stage3, negative tests producing the
> same errors under both compilers.

## 0. Baseline and outcome (measured in this run)

| Check | Result |
|---|---|
| `cargo test` | **454/454 pass** (438 unit + 7 http_e2e + 9 lsp_sessions) |
| Local HEAD at start | `13391af` (v3.1.0 Rust compiler, version still 2.1.0) |
| Local HEAD at end | `60d4a90` + this doc (see §7) |
| Re-bootstrap | port-stage1 (3,994,460 bytes, built by Rust compiler, 3.2 s) → port-stage2 (3,991,701 bytes, 27.1 s) → port-stage3 (3,991,701 bytes, 27.6 s); **stage-2 vs stage-3 byte-identical** (`cmp` exit 0), both `ferra 3.1.0`; stage-3 kept. Re-run 2026-12-10 after the v3.1.0 re-versioning (driver.fer version strings + doc-path comments changed); sizes differ slightly from the first port run (3,994,356 / 3,991,597) because the version strings changed. |
| fib / wc | 55 / 4 13 75 under port-stage3 (and under stage-1) |
| threads spawn / mutex | 5050 / 4000 under port-stage3 |
| channels mpsc / pipeline | 1000 / 110 under port-stage3 |
| threads_alloc | `22000 22000` under port-stage3 |
| package wc | 4 13 75 under port-stage3 (project mode) |
| v3.1.0 hosted fixtures | rawptr_basic, volatile_basic, asm_basic, freestanding_heap_hosted: byte-identical stdout under Rust and port-stage3 |
| Freestanding ELFs (Rust vs port-stage3) | **hello, VGA and heap all byte-identical** (13,219 / 12,987 / 13,531 bytes; see §5); Multiboot2 header + checksum, no `syscall`/`int 0x80` in `.text`, `.bss` NOBITS, all six runtime symbols present (§5). Sizes differ from the first port run (13,267 / 13,043 / 13,579) — the version bump changed the emitted runtime strings; the old release binary produces the same new sizes, so this is not a regression. |
| Negative fixtures | Same message text under both compilers on all 17 (locations differ only by the documented real-column convention, G04) |
| Test drivers under port-stage3 | parser 33/33, borrowck 53/53, typecheck 63/63, ir 22 + 1 documented diff, codegen 19 + 1 documented diff, codegen smoke 4/4, driver 94/94, manifest 43/43, resolve 26/26, loader-project 26/26, fmt 217/217, json 79/79, analysis 31/31, lexer 13/13, loader-expand 47/47 |
| E2E harness (`check_port_e2e.sh`) | **59/59** under port-stage3 |
| LSP harness (`check_lsp.sh`) | **60/60** under port-stage3 |
| `ferra fmt --check` | Clean on all v3.1.0 fixtures (`tests/freestanding_*.fer`, `tests/rawptr_*.fer`, `tests/volatile_*.fer`, `tests/asm_*.fer`, `tests/ir_fold_cases.fer`) under both compilers |
| QEMU boot | **Not verified** — QEMU is not installed on this host (docs/design/V3.1.md §9.1); that gate stays Dat's manual step (G03) |

## 1. Inherited work vs finished work

A previous port agent errored out mid-task (output token cap) and left
uncommitted work: 23 modified files under `ferra-src-clean/` (+4,422/−272
lines) plus new `ferra-src-clean/codegen_asm.fer`, no docs/self-hosting/PORT-V3.1.md, no
commit. That work was **kept, not restarted**: it was committed as-is
(`85d7890`, "Port v3.1.0 to the Ferra-written compiler (previous attempt,
inherited uncommitted)") and then assessed piece by piece. What it
contained, and what this attempt finished:

| Area (docs/design/V3.1.md §10.1) | Inherited state | This attempt |
|---|---|---|
| Parser: `*const`/`*mut` types, `&raw const`/`&mut`, `unsafe fn`, `asm!` macro + operands/options | Complete and working | Verified only |
| Type checker + borrow checker: §2.4 unsafe-only rules, safe-fn-returns-raw-borrow ban, raw pointers neither Send nor Sync, §4.2 rule-5 mixing check, freestanding hosted-item errors | Complete and working | Verified only (all 17 negative fixtures match on message text) |
| Codegen: raw-pointer ops, volatile ops, `asm!` whitelist encoder, spill rule | Complete and working, **except one bug** | Fixed the `IR_PRINTLIT` string-remap bug (§2) |
| Runtime emission: generated `_start`, bump allocator, `.bss`, panic → halt, panic-info/boot-info slots, Multiboot2 header | Complete and working | Verified only (structural audit §5 + byte-identical ELFs) |
| CLI: `--target freestanding-x86_64`, `--boot`, `--linker-script` (restricted form), `freestanding = true`, `ferra new --freestanding` | Complete and working | Verified only (scaffold byte-identical to Rust's) |
| `ferra fmt` + LSP on the new syntax | Complete and working | Verified only (fmt clean, LSP 60/60) |
| Constant folding of `\|`/`&`/`^`/`<<`/`>>` | **Broken (pre-existing, §3)** — exposed by the VGA fixture | Fixed (§3); VGA ELF now byte-identical |
| Test drivers | `test_driver.fer` did not build (missed `asm_strs` arg); parser/borrowck expectations stale (§4) | Fixed (§4); all drivers green |
| docs/self-hosting/PORT-V3.1.md, re-bootstrap, final verification | Not done | Done (this doc; §0, §5) |

No inherited file was thrown away or rewritten. The only files this
attempt changed beyond the inherited tree are `ferra-src-clean/ir_ir.fer`
(§2), `ferra-src-clean/ir_lower.fer` (§3), `ferra-src-clean/test_ir.fer`
(§2, §3), `ferra-src-clean/test_parser.fer`, `ferra-src-clean/test_borrowck.fer`,
`ferra-src-clean/test_driver.fer` (§4), `tests/ir_fold_cases.fer` (§3),
plus this doc and the plan/INDEX entries (§7).

## 2. Bug fixed: `IR_PRINTLIT` not remapped by `ir_split_asm_strs` (commit `92ca5c1`)

**Symptom.** Any `println!` after an `asm!` printed the wrong string:
`asm!("nop"); println!("done");` printed `NaN` under stage-1 (and
`tests/asm_basic.fer` printed `-0` instead of `done`).

**Root cause.** The port splits `asm!` template/register/option strings
out of the program string table at the end of lowering
(`ir_split_asm_strs`, `ferra-src-clean/ir_ir.fer`): asm-only entries move
to `asm_strs`, program strings shift down. The split remapped
`IR_STRCONST` and `IR_ASM` references, but `IR_PRINTLIT` also holds its
string index in field `a` (`ir_emit(ins, IR_PRINTLIT, -1, lab, stderr,
-1, -1)` in `ir_lower_print` / `ir_format_walk`) and was neither marked
program-referenced nor remapped — so a literal after an asm template
pointed one slot too far (`.Lstr1` "NaN" instead of `.Lstr0` "done").
Confirmed with `--dump-ir` (stage-1 showed `print[stdout] lit .Lstr1`,
Rust showed `.Lstr0`) and by disassembly (the write pointed at the
"NaN" rodata slot).

**Fix.** Mark and remap `IR_PRINTLIT` in `ir_split_asm_strs` exactly like
`IR_STRCONST` (passes 1 and 3). Audit of the other `ir_intern` call
sites: every other one feeds `IR_STRCONST` or `IR_ASM` operands, so
`PRINTLIT` was the only miss.

**Regression test.** `test_ir.fer` gains an asm-split check: lower
`tests/asm_basic.fer` and assert the printed IR contains
`str .Lstr0 = "done"`, `print[stdout] lit .Lstr0`, and `asm! str0`
(commit `78688b3`; test_ir 22 passed, 1 documented difference).

## 3. Bug fixed: AST/IR binop-code confusion in the lowering const fold (commit `54b07e6`)

**Symptom.** `1792 | 65` compiled by the Ferra compiler printed `3584`
(`1792 << 65`, shift count masked); `(7 << 8) | 65` likewise. The
freestanding VGA ELF differed from the Rust compiler's by 40 bytes
(dead `mov $7` / `mov $8` loads: the shift was not folded at lowering,
so the operands survived as dead constants).

**Root cause — pre-existing, not introduced by the v3.1.0 port.**
`ir_lower_binary` folds literal binary ops by passing the **AST** binop
code to `ir_opt_const_binop`, which expects **IR** binop codes. The
tables disagree past 10: AST has logical `AND`/`OR` at 11/12, so
`AST_BIN_BITAND` = 13, `AST_BIN_BITOR` = 14, `AST_BIN_BITXOR` = 15,
`AST_BIN_SHL` = 16, `AST_BIN_SHR` = 17, while IR has `BITAND` = 11,
`BITOR` = 12, `BITXOR` = 13, `SHL` = 14, `SHR` = 15. So `|` folded as
`<<`, `&` folded as `^`, `^` folded as `>>`, and `<<`/`>>` silently did
not fold (they hit the `STREQ`/`STRNE` "do not fold" branch).
`ir_const_eval` (the other const evaluator) has its own correct AST
if-chain and was not affected; `ir_opt_const_binop` itself is correct
(verified by direct call: `ir_opt_const_binop(IR_BIN_BITOR, 1792, 65)`
= 1857); the optimizer's own call site passes IR codes and was not
affected. Reproduced under the pre-v3.1.0 `port-stage2` (also 3584), and
under stage-1 for `&`/`^`/`<<`/`>>` as well as `|`.

**Fix.** Translate the five differing ops (BITAND/BITOR/BITXOR/SHL/SHR)
from AST codes to IR codes in the fold block of `ir_lower_binary`
(`ferra-src-clean/ir_lower.fer`) before calling
`ir_opt_binop_foldable` / `ir_opt_const_binop`. ADD..GTEQ share their
codes, and logical `AND`/`OR` (0/1 operands, where `&`/`|` agree with
`&&`/`||`) need no translation. Shift folding uses Ferra `<<`/`>>`,
which matches the runtime codegen's masking, as in the Rust compiler's
`wrapping_shl`/`wrapping_shr`.

**Effect.** All constant bitwise/shift folds now match the Rust compiler
(`1792|65` = 1857, `1792&65` = 0, `1792^65` = 1857, `7<<8` = 1792,
`256>>4` = 16), and the VGA freestanding ELF became byte-identical to
the Rust compiler's (§5).

**Regression test.** `tests/ir_fold_cases.fer` gains the five constant
folds; `test_ir.fer`'s const-fold check asserts `= 1857`, `= 1792`,
`= 16` appear and `= 3584` does not.

## 4. Stale test expectations fixed (commit `60d4a90`)

Three driver failures were stale expectations, not port regressions —
all three reproduce identically under the pre-v3.1.0 `port-stage2`, and
in each case the Ferra compiler already agrees with the **current**
Rust compiler:

- `test_parser.fer`: the v1.0 error case "raw pointers (`*const T` /
  `*mut T`) are not supported in v1.0" is now valid v3.1.0 syntax.
  Replaced with positive parse cases: a `*const i32` binding plus an
  `unsafe fn`, and an `asm!("nop")` inside `unsafe`. Parser 33/33.
- `test_borrowck.fer`: three oracle expectations were stale. The Rust
  compiler reports `slice_use_after_move` as "moved at line 8" at 9:1
  (was: line 5, 6:1), `use_after_move_call` as "moved at line 5" at 6:1
  (was: line 4, 5:1), and `return_slice_of_vec` at 2:1 (was: 1:1).
  Expectations updated to the current Rust oracle values. Borrowck 53/53.
- `test_driver.fer`: `empty_program()` still called `ir_program_new`
  with 11 arguments after the v3.1.0 `asm_strs` parameter was added, so
  the driver did not build at all. Passed the empty asm table. Driver
  94/94.

## 5. Freestanding verification (port-stage3)

Structural audit (own Python check on the port-stage3 ELFs; same checks
the Rust suite performs in `src/main.rs`):

| Check | hello | VGA | heap |
|---|---|---|---|
| Byte-identical to Rust compiler's ELF | yes (13,267 B) | yes (13,043 B) | yes |
| Multiboot2 magic `0xE85250D6` first in `.text`, checksum ≡ 0 mod 2³² | yes | yes | yes |
| No `syscall` (`0F 05`) / `int 0x80` in `.text` | yes | yes | yes |
| `.bss` NOBITS, `.text` at `0x100000`, entry `0x10003c` | yes | yes | yes |
| Symbols `_start`, `__ferra_heap_start`, `__ferra_heap_end`, `__ferra_stack_top`, `__ferra_boot_info`, `__ferra_panic_info` | yes | yes | yes |

Other freestanding checks, Rust vs Ferra compiler (message text
identical; locations differ per G04):

- `--boot bogus`, unknown `--target`, `ferra run --target
  freestanding-x86_64`, `--boot none`, `--linker-script` with an
  ENTRY-only file, with the exact default-layout file, and with a
  `kernel_main` program + `ENTRY(kernel_main)`: all MATCH.
- `--linker-script` with any other script: both reject; the Ferra
  compiler with the §10.2 prescribed error ("this compiler build does
  not support --linker-script files; use the Rust compiler (ferra) for
  custom linker scripts"), documented in its `--help`.
- `ferra new --freestanding`: scaffold byte-identical to the Rust
  compiler's (`ferra.toml` with `freestanding = true`, `src/main.fer`
  serial hello, `linker.ld` default layout). A project with
  `freestanding = true` builds under the Ferra compiler (entry
  `0x100000`); `freestanding = true` + `--target linux-x86_64` is the
  same mismatch error under both compilers.
- `kernel_main`-only program builds freestanding under both compilers.
- `ferra_boot_info()` in hosted mode is the same error under both
  compilers; a freestanding program using it builds to a byte-identical
  ELF under both compilers.
- `asm!` whitelist encoder agrees exactly with Rust, including the
  docs/design/V3.1.md §14 deviation-6 cases (`sete` not whitelisted, `shl` with a
  register second operand is an error, `lock xchg` / `rdtsc` /
  `syscall` accepted, `wbinvd` rejected).
- `unsafe fn` called from safe code, `ferra_boot_info()` in hosted
  mode: same errors under both compilers.

## 6. Gaps (G01+) and divergences

### 6.1 Left Rust-only in v3.1.0, per docs/design/V3.1.md §10.2 (by design)

- **G01 — Full linker-script parser.** The Ferra compiler accepts only
  the built-in default layout (exact text) with an optional
  `ENTRY(...)` override, and rejects any other `--linker-script` file
  with the documented error (see §5). Custom scripts need the Rust
  compiler. The restriction is in the Ferra compiler's `--help`.
- **G02 — `--emit-asm` passthrough for `asm!`.** The Ferra-written
  compiler has no `--emit-asm` emitter at all (it rejects the flag:
  "unknown flag: --emit-asm (removed: direct ELF is the only backend;
  use --dump-ir to inspect codegen)"). Non-whitelisted instructions are
  therefore unavailable from the Ferra compiler; the §5.5 whitelist is
  the contract both compilers share.
- **G03 — QEMU harness / boot verification.** Test tooling lives in the
  Rust test suite; the Ferra compiler needs no harness. The QEMU boot
  gate itself (§9.1) is unverified on this host — QEMU is not
  installed — for both compilers. That gate is Dat's manual step.

### 6.2 Ported anyway (better than the §10.2 minimum)

- Multiboot2 header emission is ported: the hello/VGA/heap ELFs are
  byte-identical to the Rust compiler's, including the 60-byte header
  (docs/design/V3.1.md §14 deviation 2) and the checksum.
- `ferra new --freestanding` scaffolding is ported: output identical
  to the Rust compiler's.

### 6.3 Divergences (documented, not gaps to close)

- **G04 — Error locations.** The Rust compiler reports most errors at
  the enclosing item's start (e.g. `1:1`); the Ferra compiler reports
  the real call-site line/column (e.g. `8:25`). Message text is
  identical. This is the long-standing Ferra convention (docs/self-hosting/PORT-V2.0.md
  `check_port_e2e.sh`, `run_case_noloc`); the e2e harness compares
  message text with locations stripped where they differ.
- **G05 — `--dump-ir` asm spelling.** The Rust printer shows the asm
  template text (`asm! "nop" (0 operands, options [])`); the Ferra
  printer shows the asm-string-table index (`asm! str0 (0 operands)`),
  because the Ferra IR carries templates as `asm_strs` indices. Same
  instructions, same operands; only the display differs.
- **G06 — The Ferra compiler's own sources are not `ferra fmt --check`
  clean.** `ferra fmt --check` fails on `ferra-src-clean/*.fer`
  including files this port did not touch (e.g. `lexer_lexer.fer`,
  `fmt_fmt.fer`) — pre-existing, not a port regression. The gate that
  holds is `ferra fmt --check` clean on the new `.fer` files (§0).
- **G07 — As-built deviations carried over from docs/design/V3.1.md §14.** The port
  matches the Rust compiler's as-built behaviour: IR `RawPtr` spelling
  (`*raw(u8, 1)`-style in dumps), 60-byte Multiboot2 header, asm-path
  `load_addr`, stack-array layout (use `&raw mut arr[i]` per element),
  `as` precedence (`&x as *const i32` parses as `(&x) as *const i32`),
  contextual `&raw` (only special before `const`/`mut`), freestanding
  panic info recording only msg pointer/length (file/line left zero),
  `kernel_main` warning from the CLI.

### 6.4 Out of scope (not this port)

- The `write_all` slice-box leak fix (Rust commit `b47d5f7`) is still
  not ported to the Ferra compiler's lowering — recorded open in
  `.agents/plan.md`, needs a separate port + re-bootstrap.
- The Intel macOS `ferra_argc` bug (`.agents/plan.md`) is untouched.
- No version bump (P8 is a later step by another agent).

## 7. Commits (local only, not pushed)

| Commit | What |
|---|---|
| `85d7890` | Port v3.1.0 to the Ferra-written compiler (previous attempt, inherited uncommitted) — the 23 modified files + new `codegen_asm.fer`, committed as found |
| `92ca5c1` | Fix `IR_PRINTLIT` string remap in `ir_split_asm_strs` (§2) |
| `78688b3` | Add `test_ir` asm-split regression test (§2) |
| `54b07e6` | Fix AST/IR binop-code confusion in `ir_lower_binary` const fold (§3) + fold regression test |
| `60d4a90` | Fix stale test expectations exposed by the v3.1.0 port (§4) |
| (this doc) | `docs/self-hosting/PORT-V3.1.md` + plan/INDEX entries |

## Appendix A — Gap index

| Gap | What | Status |
|---|---|---|
| G01 | Full linker-script parser | Rust-only by design (§6.1) |
| G02 | `--emit-asm` passthrough for `asm!` | Rust-only by design (§6.1) |
| G03 | QEMU harness / QEMU boot gate | Rust-side tooling + Dat's manual step; QEMU not installed here (§6.1) |
| G04 | Error locations (real columns vs item start) | Documented convention (§6.3) |
| G05 | `--dump-ir` asm spelling (str index vs template text) | Display-only divergence (§6.3) |
| G06 | `ferra-src-clean/*.fer` not `ferra fmt --check` clean | Pre-existing (§6.3) |
| G07 | docs/design/V3.1.md §14 as-built deviations | Matched, not re-decided (§6.3) |
