# Ferra Clean Rebuild — REBUILD.md (Phase A: audit and concrete rebuild plan)

> Phase A only. No compiler code is written in this phase.
> This document is the implementation plan for the clean rebuild of the
> Ferra compiler in Ferra itself, in a fresh directory.
> All documentation in English (project convention).

## Baseline verified before writing (2026-12-09, Luna's server, Rust 1.100.1)

- `cargo test` in `workspace/work/ferra-lang`: **175/175 pass** (0.31 s).
- `./ferra-src/stage1-ferra --version` → `ferra 1.0.0`.
- `./ferra-src/stage2-ferra --version` → `ferra 1.0.0`.
- Source inventory audited:
  - `ferra-src/*.fer`: **32 files, 33,570 lines** — 23 compiler files
    (~28,940 lines) + 9 test drivers (~4,630 lines).
  - `src/*.rs` (Rust compiler, frozen): **11 files, 25,751 lines**
    (`ast.rs` 347, `borrowck.rs` 3813, `codegen.rs` 1733, `elf.rs` 2335,
    `expand.rs` 478, `ir.rs` 9050, `lexer.rs` 486, `main.rs` 1180,
    `modules.rs` 272, `parser.rs` 1837, `typecheck.rs` 4220).
  - `SPEC.md` v1.0 (380 lines), `ferra-src/STRUCTURE.md` (741 lines,
    canonical structure = the target), `ferra-src/STAGE1.md`,
    `BOOTSTRAP.md` (B0a/B0b/B0c gap-fill appendices) — all read in full.
- B0 gap-fill claims were **re-verified by running small `.fer`
  programs** through the Rust compiler (`./target/debug/ferra run`,
  2026-12-09, `/tmp/gapverify/`), not taken on trust from
  `STRUCTURE.md` or `BOOTSTRAP.md`. Results are in §2.9. Two
  verifications are quoted verbatim there because they overturn
  `STRUCTURE.md` assumptions.

## Reading guide

- §1 — where the clean rebuild lives, entry point, stage binary names.
- §2 — the 25-file mapping: flat filename, exact `pub` exports, reuse
  source (existing Ferra file + line ranges / function names), and every
  deviation from `STRUCTURE.md` that B0 / B1–B9 already resolved.
  **§2.0 is the most important section: it states the representation
  the clean rebuild MUST use, which is not the representation
  `STRUCTURE.md` §1.4 describes.**
- §3 — interface contract table (exact stage interfaces as implemented).
- §4 — dependency-ordered build order (B0–B10 per `STRUCTURE.md` §5)
  with test inventory and pass criteria per step.
- §5 — known risks.
- §6 — checklist the implementation agents tick off file by file.
- Appendix A — exact `pub` inventory, generated mechanically from
  `ferra-src/*.fer` (`grep '^pub '`), so no export is transcribed by hand.

---

## 1. Location decision

### 1.1 Directory

```
workspace/work/ferra-lang/
  ferra-src/          # INCREMENTAL compiler — DO NOT TOUCH in the clean rebuild.
                      # (Read-only source of proven code to copy from.)
  ferra-src-clean/    # CLEAN REBUILD — this directory. All new work goes here.
    main.fer          # entry point (copy of ferra-src/main.fer, §2.1)
    driver.fer        # ... one flat file per §2 file, same flat names
    ...               # (23 compiler files; NO common_collections.fer,
                      #  NO common_strbuf.fer — see §2.5/§2.6)
    clean-stage1      # stage binaries (built artifacts, NOT committed)
    clean-stage2
    clean-stage3      # verification artifact only; removed after the
                      # byte-identity check (§4, B9)
    test_*.fer        # copies of the existing test drivers (see §1.4)
    check_clean_*.sh  # adapted harness scripts (see §1.4)
  src/*.rs            # Rust compiler — DO NOT TOUCH.
  ferra-logo-final.png # DO NOT TOUCH.
```

Rules:

1. **Fresh directory, flat layout.** `ferra-src-clean/` is a sibling of
   `ferra-src/`, not a subdirectory of it. Every compiler file lives
   directly in `ferra-src-clean/` with the flat name
   `<stage>_<module>.fer` (e.g. `lexer_token.fer`), exactly as
   `STRUCTURE.md` §1.1 prescribes for the buildable layout. No
   subdirectories for compiler sources: Ferra v1.0 `mod foo;` loads
   `foo.fer` from the declaring file's directory only (single
   identifier, no `mod lexer::token;`, no directory modules — verified
   still true in v1.0+B0; see §2.9, G10). The §1.2 tree in
   `STRUCTURE.md` stays documentation; the flat names are the real files.
2. **Copy-verbatim-first.** The clean rebuild is NOT a rewrite from
   scratch. The incremental compiler in `ferra-src/` is proven:
   stage-2 exists, is byte-identical to stage-3, runs the 56-case
   driver, and `cargo test` is 175/175. Each B-step (§4) copies the
   corresponding existing file(s) **verbatim** into `ferra-src-clean/`,
   then gets that step's tests green. Any cleanup (dead code, comment
   refresh, renaming) is a separate, explicitly listed follow-up AFTER
   the step is green — never mixed into the copy step. If a copy
   diverges from the original for any reason, the diff must be recorded
   in the step's notes with a reason.
3. **Do not touch in place.** Never edit `ferra-src/*.fer`, `src/*.rs`,
   `ferra-logo-final.png`, `STRUCTURE.md`, `STAGE1.md`, `BOOTSTRAP.md`,
   or `SPEC.md` during the clean rebuild. The only files the rebuild
   may write outside `ferra-src-clean/` are its own build outputs
   (binaries, `clean_out/` scratch) and this plan document.
4. **No new dependencies.** The clean rebuild uses only the Rust
   compiler (`cargo run` / `./target/debug/ferra`), the existing test
   drivers, the existing shell harnesses (adapted, §1.4), `python3`
   (oracle scripts), and standard shell tools. No new tool, no new
   language feature, no Rust change. If a step needs a language
   feature that does not exist, the step STOPS and the gap is reported
   — it is not worked around silently (§4, preamble).

### 1.2 Entry point

`ferra-src-clean/main.fer` — copy of `ferra-src/main.fer` (18 lines),
verbatim:

```ferra
mod driver;

fn main() -> i32 {
    let args = std::env::args();
    let code = driver_run(args);
    return code;
}
```

`main.fer` declares only `mod driver;`. Every other module is declared
by the file that uses it (`driver.fer` declares its 12 modules, each
other file declares its own dependencies — see the `mod` counts in
§2). The loader reaches the whole compiler from that one `mod` line.
`main.fer` contains no pipeline logic, no flag parsing, no file I/O.

### 1.3 Stage binaries — naming (must not clobber the existing stages)

| Binary | Built by | Build command (from repo root) | Notes |
|---|---|---|---|
| `ferra-src-clean/clean-stage1` | Rust compiler | `cargo run -q -- build ferra-src-clean/main.fer --output ferra-src-clean/clean-stage1` | ~1 s. The B4/B10 self-hosting milestone, clean copy. |
| `ferra-src-clean/clean-stage2` | `clean-stage1` | `./ferra-src-clean/clean-stage1 build ferra-src-clean/main.fer --output ferra-src-clean/clean-stage2` | Expect ~15–90 s (see §5, performance). Reports `ferra 1.0.0`. |
| `ferra-src-clean/clean-stage3` | `clean-stage2` | `./ferra-src-clean/clean-stage2 build ferra-src-clean/main.fer --output ferra-src-clean/clean-stage3` | Verification artifact only. **Must be byte-identical to `clean-stage2`** (`cmp` exit 0, §4 B9). Removed after the check. |

Naming rationale: the existing binaries are `ferra-src/stage1-ferra`
and `ferra-src/stage2-ferra`. The clean binaries are named
`clean-stage1/2/3` AND live in a different directory, so no build
command, harness, or script can ever overwrite or confuse the two
lineages. Never write a clean binary into `ferra-src/`, and never
write an incremental binary into `ferra-src-clean/`. Harness scripts
for the clean rebuild (`check_clean_*.sh`, §1.4) must use the
`clean-stage*` paths exclusively; a script that references
`ferra-src/stage1-ferra` is testing the wrong compiler.

Expected sizes (from the incremental lineage, for sanity checks):
stage-1 ~1,823,867 bytes, stage-2/3 1,823,882 bytes. A clean-stage1
that differs wildly in size (e.g. by more than a few KB) from
`ferra-src/stage1-ferra` indicates a copy error, not a different
compiler — stop and diff.

### 1.4 Tests and harnesses in the clean directory

- **Test drivers: copy verbatim.** Copy the 9 existing drivers into
  `ferra-src-clean/` unchanged at first:
  `test_lexer.fer`, `test_parser.fer`, `test_loader_expand.fer`,
  `test_typecheck.fer`, `test_borrowck.fer`, `test_ir.fer`,
  `test_codegen.fer`, `test_codegen_smoke.fer`, `test_driver.fer`.
  They declare `mod <flat-name>;` for the compiler files, and the
  flat names are identical in the clean directory, so the same files
  test the clean sources. Run them from the **repo root**
  (`cargo run -q -- run ferra-src-clean/test_lexer.fer`, etc.) — the
  drivers reference fixtures by repo-root-relative paths
  (`tests/fib.fer`, `examples/hello.fer`, …).
- **Fixture directories: do NOT copy at first.** Fixtures stay in
  `tests/`, `examples/`, `ferra-src/loader_cases/`,
  `ferra-src/driver_cases/`, `ferra-src/borrowck_cases/`,
  `ferra-src/typecheck_cases/`, `ferra-src/ir_oracle/` (referenced by
  path). On the first copy of each driver, verify its relative paths
  resolve from the repo root; if a driver references a path under
  `ferra-src/` that the clean run cannot reach (it can — same repo),
  record it. Only copy a fixture directory into `ferra-src-clean/`
  if a driver hard-codes a `ferra-src-clean/`-relative path, and
  record that copy in the step notes.
- **Shell harnesses: adapt, do not reuse in place.** Copy
  `ferra-src/check_driver_outputs.sh` → `ferra-src-clean/check_clean_driver_outputs.sh`
  and `ferra-src/check_codegen_outputs.sh` →
  `ferra-src-clean/check_clean_codegen_outputs.sh`, changing ONLY:
  `S1=./ferra-src-clean/clean-stage1`, `OUT=ferra-src-clean/clean_out`,
  `S1OUT=/tmp/clean_stage1_driver_out`, `FERRA_OUT=ferra-src-clean/clean_codegen_out`,
  and the `test_driver.fer` / `test_codegen.fer` paths to the clean
  copies. All pass/fail logic, counts, and comparisons stay identical.
  Copy `ferra-src/oracle_dump_ast.py` and `oracle_dump_ast_b3.py`
  unchanged (they are path-parameterised).
- **Build outputs go to clean scratch dirs only:**
  `ferra-src-clean/clean_out/` (driver binaries) and
  `ferra-src-clean/clean_codegen_out/` (codegen binaries). Never write
  into `ferra-src/driver_out/` or `ferra-src/codegen_out/` from a clean
  run — that would mix lineages and could overwrite the incremental
  lineage's evidence.

---

## 2. The 25-file mapping

### 2.0 READ FIRST — the representation the clean rebuild MUST use

`STRUCTURE.md` §1.4 describes the compiler as idiomatic Ferra:
recursive enums (`enum Expr { Binary { op, left: Expr, right: Expr } }`),
structs as values (`Program`, `Ty`, `IrInstr`, `CompileError` as
`Result` payloads), `Vec<(String, Ty)>` fields, `Vec<Enum>` tables.
**That representation does not compile under Ferra v1.0+B0.**
The incremental rebuild (B1–B9) discovered this by running tests, and
the clean rebuild MUST copy the representation the incremental rebuild
actually uses — a **flat arena of `Vec<i32>` / `Vec<String>` tables
with integer indices** — not the representation `STRUCTURE.md`
assumed. Re-attempting the `STRUCTURE.md` representation is the
single most expensive mistake available in this rebuild; it was
already tried and already failed (see `ferra-src/ast_ast.fer`
header, "REPRESENTATION — FLAT ARENA, NOT ENUMS").

Verified limits (2026-12-09, small programs run through the Rust
compiler; see §2.9 for the exact programs and error text):

| `STRUCTURE.md` assumption | Reality (verified) |
|---|---|
| Recursive enums (`enum Expr { Bin(Expr, Expr) }`) | **Rejected.** `enum L { Cons(i32, Box<L>), Nil }` constructed → `error: codegen: enum 'L' contains itself by value (recursive enums are not supported in B0a); use an index instead of nesting the type directly`. Non-recursive enums with payloads DO work. |
| `Vec<Enum>` / `Vec<Struct>` tables | **Rejected.** `Vec<C>` for `enum C` → `error: codegen: type 'Vec<C>' is not supported in codegen v0.1 (Phase 7 supports 'Vec<i32>', 'Vec<bool>' and 'Vec<String>' only)`. Same for `Vec<P>` with `struct P`. |
| Struct as `Result`/`Option` payload (`Result<Program, CompileError>`) | **Rejected.** `Result<S, String>` for `struct S` → `error: codegen: type 'S' cannot be an 'Result' payload in codegen v0.1; payloads must be i32/bool/String/Box/Vec/slice/&T, a user enum, or a nested Option/Result`. |
| `Vec<Vec<T>>` | **Rejected.** `Vec<Vec<i32>>` → same "not supported" codegen error. |
| Small structs/enums as *values* (non-recursive, non-nested-in-Vec) | **Work.** `struct Point { x: i32, y: i32 }`, literal + field access + passing/returning all run. `Token { kind: TokenKind, span: Span }` and `Span`, `CompileError` exist as designed. |

Consequences, applied uniformly in every file below (do not
re-litigate per file):

1. **Every recursive or table-held data structure is a flat arena:**
   parallel `Vec<i32>` (fixed-stride rows of integer slots) +
   `Vec<String>` (interned string table, integer indices into it) +
   `Vec<i32>` child-list. A node/type/instruction is an **integer
   index**, never a nested value. Kinds are `i32` discriminant
   constants (`AST_EXPR_*`, `TY_*`, `IR_*`, `BC_*`, …). Absence is
   `-1`, never `Option<Struct>`.
2. **Every fallible stage returns a result *struct* with an embedded
   first-error channel**, never `Result<T, CompileError>`:
   `LexResult`, `ParseResult`, `Program`, `ProgramInfo`,
   `BorrowckResult`, `IrLowerResult`, `CodegenResult` — all with
   fields `ok: bool, err_message: String, err_file: String,
   err_line: i32, err_col: i32` plus the payload arenas. The driver
   converts with `*_to_error(r) -> CompileError`. (`exhaust_check`
   is the one exception: it returns a `String`, `""` = ok.)
3. **Arenas are plain local variables threaded as `&mut Vec<i32>` /
   `&mut Vec<String>` parameters, never stored in a struct that is
   then mutated through the struct.** `Vec::push` on a struct's `Vec`
   field corrupts the field (push runs, a later read segfaults —
   `ast_ast.fer` header, BUG-4, repro `/tmp/cap/p11k.fer`). Every
   forwarding call site MUST use an explicit reborrow (`&mut *v`);
   passing the same `&mut` twice in one function is a borrowck error
   (BUG-3). String fields of borrowed structs are always copied out
   with `format!` first (BUG-2). Functions use single-return style
   where a value is built across branches. `match` is only ever on a
   local `Result` binding, never on a struct field. (Discipline
   recorded in `driver.fer` header and `ast_ast.fer` header — copy it,
   do not rediscover it.)
4. **No `common/collections.fer`, no `common/strbuf.fer`** (§2.5,
   §2.6): their planned contents are superseded by B0 builtins.
5. **Small value structs ARE used where they fit:** `Span`,
   `CompileError`, `Token`, `TokenKind` (non-recursive enum),
   `ParseFnHeader`, `ParseParamOut`, `ParseListOut`, `ParseOpInfo`,
   `TcVariant` — these are exactly the shapes that compile, and the
   files below keep them.

Rust-source mapping note: `STRUCTURE.md` §3.1 line counts for the
Rust files are stale (it quotes `src/typecheck.rs` 3438, `src/ir.rs`
4879, `src/borrowck.rs` 3587, `src/elf.rs` 1798, `src/main.rs` 911,
`src/expand.rs` 462). Measured 2026-12-09: `typecheck.rs` 4220,
`ir.rs` 9050, `borrowck.rs` 3813, `elf.rs` 2335, `main.rs` 1180,
`expand.rs` 478. The reuse ranges below use the measured files;
treat `STRUCTURE.md` §3.1 counts as outdated.

### 2.1 `main.fer` — entry point only

| | |
|---|---|
| Flat filename | `main.fer` |
| Reuse source | `ferra-src/main.fer` (18 lines) — **copy verbatim**. Rust source: `src/main.rs` (1180 lines), entry-point part only. |
| Exact `pub` exports | `fn main() -> i32` (no `pub` items; `main` is the entry point). Declares `mod driver;` only. |
| Deviation from `STRUCTURE.md` | None. Matches §1.4 exactly. |

### 2.2 `driver.fer` — CLI + orchestration

| | |
|---|---|
| Flat filename | `driver.fer` |
| Reuse source | `ferra-src/driver.fer` (503 lines) — **copy verbatim**. Rust source: `src/main.rs` (1180 lines: flag parsing, `parse_and_check`, `build_program`, `run_tool`, temp-file handling). Dropped by design: SIGPIPE reset, `ETXTBSY` spawn retry, `run_tool` (`as`/`ld` subprocesses) — no Ferra equivalent. |
| Exact `pub` exports | `pub fn driver_version() -> String`; `pub fn driver_help() -> String`; `pub fn driver_default_output(file: &str) -> String`; `pub fn driver_dump_tokens(file: String, content: String) -> i32`; `pub fn driver_run(args: Vec<String>) -> i32`. No `Command`/`Flags` structs — the driver parses flags into local `i32` flag variables (`dump_ast`, `dump_ir`, …), NOT into the `Command`/`Flags` structs `STRUCTURE.md` §1.4 specifies. That is a deliberate simplification, kept. |
| Pipeline order (as implemented — read before touching) | `loader_load_program` → `expand_program` → `typecheck_check_with_info(&prog)` on the **unexpanded** program (it expands internally) → `borrowck_check(&expanded, &info)` on the **expanded** program → `ir_lower(&prog, &info)` on the **unexpanded** program (it re-runs expansion internally, as Rust `lower()` does) → `ir_optimise` → `codegen_emit` → `std::fs::write_bytes` + `std::fs::set_executable`. `--dump-ast` prints the **expanded** program (matches Rust CLI: `check tests/impl_methods.fer` reports 9 items, desugared methods included). `--dump-tokens` lexes the root file only, prints, then the pipeline continues. |
| Deviation from `STRUCTURE.md` | (a) No `Command`/`Flags` types (see above). (b) Errors print to **stdout** via `println!`, not stderr — no `eprintln!` in v1.0 (BOOTSTRAP G-21, still open). Message text and exit codes match Rust; only the stream differs. (c) `run` builds but does NOT execute — no process spawning (BOOTSTRAP G-17). It prints `built <path>` + the shell command to run the binary (including `--` args). Exit 0 on successful build. (d) `--emit-asm` / `--emit-elf` / `--direct` are unknown-flag errors (exit 2); `--emit-asm` names `--dump-ir` as the replacement. (e) Lowering/codegen failures print `error: codegen: <message> at <file>:<line>:<col>` when a location is known, plain `error: codegen: <message>` when line is 0 (B0c convention, matching Rust `codegen_error`). (f) Extra flags with no Rust equivalent, kept: `--stop-after-load` / `--stop-after-expand` / `--stop-after-typecheck` / `--stop-after-borrowck` (B9 profiling aids; print `ok: stopped after <stage>`). (g) `check` success line is `ok: parsed N items, typechecked ok, borrowchecked ok` (driver.fer:428), matching Rust. (h) Lex/parse errors use the uniform `at <file>:<line>:<col>` form; Rust prints `at <line>:<col> in <file>`. Missing-module error names the path as constructed (relative spelling, real `mod`-name column); Rust canonicalizes to absolute + column 1. Circular-module error is located at the `mod` item closing the cycle; Rust's has no location. |

### 2.3 `common_span.fer` — Span

| | |
|---|---|
| Flat filename | `common_span.fer` |
| Reuse source | `ferra-src/common_span.fer` (31 lines) — **copy verbatim**. No Rust counterpart (new file; Rust AST has no `Span` type). |
| Exact `pub` exports | `pub struct Span { file: String, line: i32, col: i32 }`; `pub fn span_new(file: String, line: i32, col: i32) -> Span`; `pub fn span_unknown(file: String) -> Span` (line 1, col 1; for compiler-synthesised nodes). |
| Deviation from `STRUCTURE.md` | None — matches §1.4 exactly. Note: line/column count **bytes**, not Unicode scalars (lexer indexes by byte, `s[i]`); identical to Rust for ASCII sources. |

### 2.4 `common_diag.fer` — CompileError + rendering

| | |
|---|---|
| Flat filename | `common_diag.fer` |
| Reuse source | `ferra-src/common_diag.fer` (35 lines) — **copy verbatim**. Replaces Rust per-stage error types (`LexError`, `ParseError`, `TypeError`, `BorrowError`, `ExpandError`, bare `String`). |
| Exact `pub` exports | `pub struct CompileError { message: String, span: Span, stage: String }`; `pub fn diag_new(message: String, span: Span, stage: String) -> CompileError`; `pub fn diag_at(message: String, file: String, line: i32, col: i32, stage: String) -> CompileError`; `pub fn diag_render(e: CompileError) -> String` — renders exactly `error: <message> at <file>:<line>:<col>` via `format!`. |
| Deviation from `STRUCTURE.md` | None — matches §1.4/§2.7 exactly. (`stage` is recorded, not printed.) |

### 2.5 `common_collections.fer` — DOES NOT EXIST, do NOT create

| | |
|---|---|
| Flat filename | **None. Do not create `common_collections.fer` in the clean rebuild.** |
| Reuse source | No file in `ferra-src/` provides it. `STRUCTURE.md` §1.4 specified `StrMap`/`StrSet`/`IntMap` as `Vec`-of-pairs with linear scan; that design was never built, because B0c delivered a real builtin instead. |
| What replaces it (verified) | (a) **Builtin `HashMap<String, V>`** (B0c, `BOOTSTRAP.md` appendix): chained hash table, FNV-1a over key bytes, buckets start 16, doubling at load factor 3/4, tombstones, **insertion-order iteration** (determinism-relevant for the B9 stage-2/stage-3 gate). Keys always `String`; values integer/`bool`/`String`. `HashMap::new()`, `insert`, `get -> Option<V>`, `contains`, `remove -> bool`, `len`. Used by the compiler only where the *language* needs a map (user programs); the compiler's own tables do NOT use it. (b) **The compiler's own tables are interned arenas + linear scans**, one per file: `ty_ss_intern` / `ty_ss_get` (`types_ty.fer`), `ast_ss_push` (`ast_ast.fer`), `ir_ss_intern` (`ir_ir.fer`), `tc_info_*` lookups over `defs`/`vartypes` (`types_typecheck.fer`), `x86_sym_find` / `x86_label_find` / `x86_local_find` / `x86_data_find` (`codegen_x86.fer`). B9 removed the per-candidate `format!` copies from these scans (33 sites) — see §5. (c) There is **no `HashSet`**; sets are `Vec<String>` + linear `has` scans or parallel `Vec<i32>` flags. |
| Deviation from `STRUCTURE.md` | `STRUCTURE.md` §4 G4 ("needs gap-fill — worked around in-design" with `Vec`-of-pairs maps) is **resolved by B0c in the other direction**: the gap-fill is a real builtin map, and the `Vec`-of-pairs `StrMap` was never needed. Do not retro-create it. If a later step wants a map abstraction, it belongs in the file that uses it, not in a new common file — and the checklist (§6) requires a grep proving no new `common_collections.fer` was added. |
| Pass criterion for this decision | `grep -r "StrMap\|strmap" ferra-src-clean/*.fer` returns nothing (except this document); `tests/hashmap.fer` still passes under the clean stage-1 (§4, B7). |

### 2.6 `common_strbuf.fer` — DOES NOT EXIST, do NOT create

| | |
|---|---|
| Flat filename | **None. Do not create `common_strbuf.fer` in the clean rebuild.** |
| Reuse source | No file in `ferra-src/` provides it. `STRUCTURE.md` §1.4 specified `StrBuf { parts: Vec<String> }` because v1.0 was assumed to lack string building. |
| What replaces it (verified) | **B0b string building, used directly everywhere** (verified 2026-12-09: `String::from("a") + "b"`, `format!("x={}", 42)` → `x=42`, `s.len()` all run; `std::fs::write` wrote `ab` to disk): `String + String` / `+ &str` (via `ferra_str_concat`), `s += x`, `push_str`, `push`, `format!` (`{}` only, `{{`/`}}` escapes), `.to_string()` on integers/`bool`/`String`/`&str`, string methods `.is_empty()`, `.starts_with()`, `.ends_with()`, `.contains()`, `.find()` (→ `i32`, `-1` absent), `.trim()` / `.trim_start()` / `.trim_end()`, `.split(sep)` (→ `Vec<String>`). The driver builds help text with `String::from(...)` + `push_str`. `diag_render` uses one `format!`. No `StrBuf` type exists anywhere in the compiler. |
| Deviation from `STRUCTURE.md` | `STRUCTURE.md` §4 G7 ("needs gap-fill — worked around in-design" with `StrBuf`) is **resolved**: the gap-fill landed as B0b builtins, so the workaround file is unnecessary. Do not retro-create it. |
| Caveats to preserve | A `char` *variable* formats as its numeric code in `format!`/`println!` (G-18, unchanged); only a `char` literal gives the one-character string. `.join()` / `.replace()` / `.lines()` / `.chars()` do not exist — loops + `push_str` / `+` instead. `{:x}` / `{:?}` format specifiers do not exist. |

### 2.7 `lexer_token.fer` — token vocabulary

| | |
|---|---|
| Flat filename | `lexer_token.fer` |
| Reuse source | `ferra-src/lexer_token.fer` (484 lines) — **copy verbatim**. Rust source: `src/lexer.rs` (486 lines), `TokenKind`/`Token` definitions. |
| Exact `pub` exports | `pub enum TokenKind` — `Ident(String)`, `Int(String)`, `Float(String)`, `Str(String)`, `Char(char)`, one variant per keyword (`KwFn`, `KwLet`, `KwMut`, `KwConst`, `KwStruct`, `KwEnum`, `KwIf`, `KwElse`, `KwMatch`, `KwLoop`, `KwWhile`, `KwFor`, `KwIn`, `KwBreak`, `KwContinue`, `KwReturn`, `KwTrue`, `KwFalse`, `KwAs`, `KwUnsafe`, `KwPub`, `KwMod`, `KwImpl`, `KwTrait`), one variant per symbol/operator (`Plus`, `Minus`, `Star`, `Slash`, `Percent`, `Eq`, `PlusEq`, `MinusEq`, `StarEq`, `SlashEq`, `PercentEq`, `EqEq`, `NotEq`, `Lt`, `LtEq`, `Gt`, `GtEq`, `AndAnd`, `OrOr`, `Not`, `Amp`, `Pipe`, `Caret`, `Shl`, `Shr`, `Arrow`, `FatArrow`, `Dot`, `DotDot`, `Comma`, `Colon`, `ColonColon`, `Semi`, `LParen`, `RParen`, `LBrace`, `RBrace`, `LBracket`, `RBracket`, `Question`, `Eof`); `pub struct Token { kind: TokenKind, span: Span }`; `pub fn token_new(kind: TokenKind, span: Span) -> Token`; `pub fn str_copy(s: &str) -> String`; `pub fn token_kind_code(kind: TokenKind) -> i32`; `pub fn token_kind_from_code(code: i32, text: String, ch: i32) -> TokenKind`; `pub fn token_kind_name(code: i32) -> String`; `pub fn token_kind_has_text(code: i32) -> bool`; `pub fn token_describe(kind: TokenKind, span: Span) -> String`. (Full signatures in Appendix A.) |
| Deviation from `STRUCTURE.md` | The vocabulary matches §1.4. The **representation behind it does not**: the token *stream* is not `Vec<Token>` (see §2.8 — `LexResult` parallel arrays). `Token` exists and is reconstructed on demand (`lex_token_at`), but no stage ever holds a `Vec<Token>`. The `token_kind_code` / `token_kind_from_code` integer-code bridge exists precisely because the stream stores `i32` codes. Do not "simplify" the stream to `Vec<Token>` in the clean rebuild without re-proving `Vec<Token>` (struct containing a payload enum) survives codegen at compiler scale — the incremental authors chose the parallel-array form deliberately. |

### 2.8 `lexer_lexer.fer` — the lexer

| | |
|---|---|
| Flat filename | `lexer_lexer.fer` |
| Reuse source | `ferra-src/lexer_lexer.fer` (562 lines) — **copy verbatim**. Rust source: `src/lexer.rs` (486 lines), scanning half. |
| Exact `pub` exports | `pub struct LexResult { file: String, kinds: Vec<i32>, texts: Vec<String>, chars: Vec<i32>, lines: Vec<i32>, cols: Vec<i32>, ok: bool, err_message: String, err_line: i32, err_col: i32 }`; `pub fn lex_keyword_code(word: &str) -> i32`; `pub fn lex(src: String, file: String) -> LexResult`; `pub fn lex_token_at(r: &LexResult, i: i32) -> Token`; `pub fn lex_to_error(r: &LexResult) -> CompileError`. |
| Deviation from `STRUCTURE.md` | Signature is `lex(src, file) -> LexResult`, NOT `lex(src, file) -> Result<Vec<Token>, CompileError>` (§1.4/§2.2). The error channel is the embedded `ok`/`err_*` fields, converted by `lex_to_error`. Token kinds are stored as `i32` codes + parallel `texts`/`chars`/`lines`/`cols` arrays (see §2.7). Behaviour otherwise matches §2.2: keywords, identifiers, numbers with suffixes (`5u64`, `2.0f32` one token), strings with escapes (`\n \t \r \\ \" \0`), chars, `//` and `/* … */` comments, two-character operators first, positions 1-based at token start. Errors (stage `"lex"`): unterminated string/char/block comment, invalid escape, unexpected character. |

### 2.9 `ast_ast.fer` — the AST (flat arena)

| | |
|---|---|
| Flat filename | `ast_ast.fer` |
| Reuse source | `ferra-src/ast_ast.fer` (709 lines) — **copy verbatim**. Rust source: `src/ast.rs` (347 lines) — same node set, plus `type_to_string` / `type_mangle` / `method_fn_name`. |
| Exact `pub` exports | Constants: `AST_STRIDE = 12`; parser-state slots `AST_ST_POS/OK/ERR_LINE/ERR_COL/GT_PENDING/GT_LINE/GT_COL`; node kinds `AST_EXPR_INT..AST_EXPR_RANGE` (0–22), `AST_STMT_LET..AST_STMT_ASSIGN` (100–105), `AST_TYPE_UNIT..AST_TYPE_TUPLE` (200–205), `AST_PAT_WILDCARD..AST_PAT_VARIANT` (300–305), `AST_ITEM_FN..AST_ITEM_TRAIT_METHOD` (400–407); operator codes `AST_BIN_ADD..AST_BIN_SHR` (0–17), `AST_UN_NEG..AST_UN_REFMUT` (0–4), `AST_ASSIGN..AST_ASSIGN_MOD` (0–5). Types/fns: `pub struct ParseResult { file: String, ok: bool, err_message: String, err_line: i32, err_col: i32, roots: Vec<i32>, nodes: Vec<i32>, children: Vec<i32>, strs: Vec<String> }`; `ast_parse_result_new(...) -> ParseResult`; `ast_parse_to_error(r: &ParseResult) -> CompileError`; `ast_ch_append(ch: &mut Vec<i32>, items: &Vec<i32>) -> i32`; `ast_ss_push(ss: &mut Vec<String>, s: String) -> i32`; `ast_node_new(nd: &mut Vec<i32>, kind, text, ch, i0, a, b, c, d, lst, llen, line, col: i32) -> i32` (node index); accessors `ast_node_count`, `ast_kind`, `ast_text`, `ast_ch`, `ast_i0`, `ast_a`, `ast_b`, `ast_c`, `ast_d`, `ast_lst`, `ast_llen`, `ast_line`, `ast_col`, `ast_text_str`; name helpers `ast_binop_name`, `ast_unop_name`, `ast_assignop_name`, `ast_kind_name`; `ast_type_to_string(r: &ParseResult, ty: i32) -> String`; `ast_type_mangle(r: &ParseResult, ty: i32) -> String`; `ast_method_fn_name(r: &ParseResult, target: i32, method: &str) -> String`; `ast_parse_int(text: &str) -> i32`. (Full signatures in Appendix A.) |
| Representation (mandatory) | **One flat node table** `nodes: Vec<i32>`, fixed stride **12** `i32` slots per node: `(kind, text, ch, i0, a, b, c, d, lst, llen, line, col)` — plus shared child list `children: Vec<i32>` and shared string table `strs: Vec<String>`. A node is its **index**; children are indices, never nested values. `Option<Type>` / `Option<Expr>` are `-1` indices. `FnItem.params`, struct fields, enum variants, `MatchArm`s, struct-literal fields are flat pair/triple lists in `children`. Every node carries its span (line/col; the file lives once in `ParseResult.file`). Parser state is `st: &mut Vec<i32>`, 7 slots (see `AST_ST_*`). |
| Deviation from `STRUCTURE.md` | **This is the largest deviation in the rebuild.** §1.4 specifies `Program { items: Vec<Item>, visibility: Vec<ItemVis> }`, `enum Item`, `struct FnItem`, `enum Expr`, `enum Type`, `enum Pattern`, etc. as nested values. None of that exists: recursive enums and `Vec<Enum>`/`Vec<Struct>` are rejected by codegen (§2.0), so the AST is the arena above. `Program` as a struct lives in `modules_loader.fer` (§2.13), not here, and it too is arena-backed. The helpers `ast_type_to_string` / `ast_type_mangle` / `ast_method_fn_name` take a `&ParseResult` + node index, not a `Type` value. |

### 2.10 `ast_print.fer` — `--dump-ast` printer

| | |
|---|---|
| Flat filename | `ast_print.fer` |
| Reuse source | `ferra-src/ast_print.fer` (752 lines) — **copy verbatim**. No direct Rust counterpart (Rust `--dump-ast` prints `{prog:#?}` Rust `Debug`; this is a hand-written printer, as `STRUCTURE.md` requires). |
| Exact `pub` exports | `pub fn ast_print_quoted(s: &str) -> String`; `pub fn ast_print_type(r: &ParseResult, ty: i32) -> String`; `pub fn ast_print(r: &ParseResult) -> String`; `pub fn ast_print_item(r: &ParseResult, item: i32, depth: i32) -> String`; `pub fn ast_print_stmt(r: &ParseResult, stmt: i32, depth: i32) -> String`; `pub fn ast_print_pattern(r: &ParseResult, pat: i32, depth: i32) -> String`; `pub fn ast_print_expr(r: &ParseResult, expr: i32, depth: i32) -> String`. |
| Deviation from `STRUCTURE.md` | Signatures take `&ParseResult` + node index, not `Program`/`Item`/`Expr` values (§1.4 assumed the enum AST). Output is structurally identical to Rust `Debug` on hello/fib (compared by `oracle_dump_ast.py` on ordered double-quoted strings), not byte-identical — by design; see §4 B2 pass criteria. |

### 2.11 `parser_parser.fer` — the parser

| | |
|---|---|
| Flat filename | `parser_parser.fer` |
| Reuse source | `ferra-src/parser_parser.fer` (2192 lines) — **copy verbatim**. Rust source: `src/parser.rs` (1837 lines) — recursive descent + precedence climbing, unchanged in structure. Rust test-only items at the end of `src/parser.rs` (`parse_hello_and_fib` fixtures, `impl i32` test helpers) are deleted; coverage moved to `test_parser.fer`. |
| Exact `pub` exports | Structs: `ParseFnHeader`, `ParseParamOut`, `ParseListOut`, `ParseOpInfo` (small value structs — these compile; see Appendix A for fields). Entry: `pub fn parse_source(src: String, file: String) -> ParseResult` (lexes then parses); `pub fn parse_tokens(r: &LexResult) -> ParseResult`. Helpers (all `pub`, all taking `t: &LexResult, st: &mut Vec<i32>, nd: &mut Vec<i32>, ch: &mut Vec<i32>, ss: &mut Vec<String>` unless noted): `parse_peek_code`, `parse_peek_line`, `parse_peek_col`, `parse_peek_text`, `parse_peek_char`, `parse_peek_at_code`, `parse_peek_at_text`, `parse_advance`, `parse_err`, `parse_err_at`, `parse_describe`, `parse_describe_current`, `parse_expect`, `parse_expect_ident`, `parse_expect_gt`, `parse_program -> Vec<i32>` (roots), `parse_type`, `parse_path`, `parse_block`, `parse_block_stmts_after_open`, `parse_stmt`, `parse_can_start_expr`, `parse_expr`, `parse_binop_info(code: i32) -> ParseOpInfo`, `parse_binary(..., min_prec: i32)`, `parse_unary`, `parse_postfix`, `parse_primary`. |
| Deviation from `STRUCTURE.md` | Returns `ParseResult` (arena + embedded error), not `Result<Program, CompileError>`. Never reads a file, never lexes except via `parse_source`. Every node carries the span of its first token. The `&mut` arena parameters require the `&mut *v` reborrow discipline (§2.0 rule 3) at every forwarding call site. |

### 2.12 `expand_expand.fer` — impl/trait desugaring

| | |
|---|---|
| Flat filename | `expand_expand.fer` |
| Reuse source | `ferra-src/expand_expand.fer` (905 lines) — **copy verbatim**. Rust source: `src/expand.rs` (478 lines) — behaviour unchanged, including idempotence. |
| Exact `pub` exports | Constants `EXPAND_SELF_BYVALUE = 0`, `EXPAND_SELF_REF = 1`, `EXPAND_SELF_REFMUT = 2`. `pub fn expand_type_to_string(nd: &Vec<i32>, ch: &Vec<i32>, ss: &Vec<String>, ty: i32) -> String`; `pub fn expand_type_mangle(...) -> String`; `pub fn expand_method_fn_name(nd, ch, ss, target: i32, method: &str) -> String`; `pub fn expand_type_eq(nd, ch, ss, a: i32, b: i32) -> bool`; `pub fn expand_self_kind(nd, ch, ss, target: i32, self_ty: i32) -> i32`; `pub fn expand_check_target(nd, ch, ss, target: i32, struct_names: &Vec<String>, enum_names: &Vec<String>) -> String`; `pub fn expand_program(p: &Program) -> Program`. |
| Deviation from `STRUCTURE.md` | Signature is `expand_program(&Program) -> Program`, NOT `Result<Program, CompileError>` — errors are reported through the returned `Program`'s embedded `ok`/`err_*` fields. Behaviour matches §2.4: inherent `impl` → free fns `__method_<mangled-type>_<name>` (receiver first), method calls rewritten to plain calls, duplicate method name → error, `impl Trait for Type` rejected, `trait` declarations dropped, `impl` on structs/enums/unsupported types rejected. Idempotent. Note the file re-implements `type_to_string`/`type_mangle`/`method_fn_name` as `expand_*` helpers operating on arena indices (it cannot reuse `ast_*` versions without a `ParseResult` — the arena here is the merged `Program`'s). |

### 2.13 `modules_loader.fer` — module loader + `Program`

| | |
|---|---|
| Flat filename | `modules_loader.fer` |
| Reuse source | `ferra-src/modules_loader.fer` (740 lines) — **copy verbatim**. Rust source: `src/modules.rs` (272 lines) — flat merge, load-once, cycle error naming files, relative-to-declaring-file resolution. |
| Exact `pub` exports | `pub struct Program { ok: bool, err_message: String, err_file: String, err_line: i32, err_col: i32, roots: Vec<i32>, nodes: Vec<i32>, children: Vec<i32>, strs: Vec<String>, files: Vec<String>, file_modules: Vec<String>, node_files: Vec<i32>, vis_names: Vec<String>, vis_modules: Vec<String>, vis_public: Vec<i32> }`; `program_new(...) -> Program`; `program_to_error(p: &Program, stage: String) -> CompileError`; `program_item_count(p: &Program) -> i32`; `program_item_kind(p: &Program, i: i32) -> i32`; `program_node_text(p: &Program, node: i32) -> String`; `program_item_name(p: &Program, i: i32) -> String`; `program_item_file(p: &Program, i: i32) -> String`; `program_item_module(p: &Program, i: i32) -> String`; `program_vis_lookup(p: &Program, name: &str) -> i32`; `program_vis_module(p: &Program, idx: i32) -> String`; `program_vis_public(p: &Program, idx: i32) -> i32`; `program_to_parse_result(p: &Program) -> ParseResult`; `loader_dir_of(path: &str) -> String`; `loader_file_name(path: &str) -> String`; `loader_join_module(module: &str, name: &str) -> String`; `loader_load_program(root: String) -> Program`. |
| Deviation from `STRUCTURE.md` | `Program` is the arena struct above (merged roots/nodes/children/strs + per-file tables + visibility as three parallel `Vec`s), NOT `Program { items: Vec<Item>, visibility: Vec<ItemVis> }`. `loader_load_program` returns `Program`, not `Result<Program, CompileError>` — errors in the embedded channel. `Item::Mod` never survives loading (consumed). Path handling is plain string ops only (`loader_dir_of` / `loader_join_module`); no `fs::canonicalize` (G11 — still absent). **Includes the B8 fix**: `loader_remap` Pass 1 lists `AST_EXPR_CAST` among the node kinds whose `b` slot is a node index (modules_loader.fer:317,329) — without it, a cast in a submodule kept its file-local type index and typechecking resolved a wrong node (`unknown type '97'`, etc.). Regression fixture: `ferra-src/driver_cases/castmod/` + `check-cast-in-submodule` in `test_driver.fer`. The clean copy MUST include this fix; verify it by grepping for `AST_EXPR_CAST` in the copied file (§6). |

### 2.14 `types_ty.fer` — resolved type vocabulary

| | |
|---|---|
| Flat filename | `types_ty.fer` |
| Reuse source | `ferra-src/types_ty.fer` (1050 lines) — **copy verbatim**. Rust source: `src/typecheck.rs` (4220 lines), `Ty`/`IntTy`/`FloatTy` + pure predicates (`is_copy`, `contains_ref`, `strip_refs`, `subst_ty`, `Display` for `Ty`). |
| Exact `pub` exports | Constants: `TY_STRIDE = 6`; kinds `TY_INT..TY_ERROR` (0–16: `INT, FLOAT, BOOL, CHAR, UNIT, STR, STRING, ARRAY, SLICE, VEC, BOX, REF, TUPLE, NAMED, RANGE, NEVER, ERROR`); int codes `TY_I8..TY_USIZE` (0–9); float codes `TY_F32 = 0, TY_F64 = 1`; def kinds `TC_DEFS_STRIDE = 8`, `TC_DEF_FN/STRUCT/ENUM/CONST` (0–3). Constructors/accessors (all taking `tys: &mut Vec<i32>` / `&Vec<i32>` + `tych: &mut Vec<i32>` child list + `ss: &mut Vec<String>` string table, returning an `i32` type index): `ty_ss_intern`, `ty_ss_get`, `ty_new`, `ty_int`, `ty_float`, `ty_bool`, `ty_char`, `ty_unit`, `ty_str`, `ty_string`, `ty_array`, `ty_slice`, `ty_vec`, `ty_box`, `ty_ref`, `ty_tuple`, `ty_named`, `ty_named0`, `ty_range`, `ty_never`, `ty_error`, `ty_kind`, `ty_a`, `ty_b`, `ty_c`, `ty_d`, `ty_count`, `ty_nargs`, `ty_arg`, `ty_named_name`, `ty_is_named`, `ty_int_name`, `ty_int_from_name`, `ty_float_name`, `ty_float_from_name`, `ty_int_max_str`, `ty_int_in_range`, `ty_split_suffix`, `ty_substr`, `ty_is_int`, `ty_is_float`, `ty_is_numeric`, `ty_eq`, `ty_match`, `ty_match_or_coerce`, `ty_is_copy`, `ty_contains_ref`, `ty_contains_bare_str`, `ty_strip_refs`, `ty_subst`, `ty_to_string`, `ty_mangle`. (Full signatures in Appendix A.) |
| Deviation from `STRUCTURE.md` | `Ty` is NOT an enum — it is an interned `i32` index into a `tys: Vec<i32>` table (stride 6) with child list `tych` and string table `ss`. `ty_subst` takes a `&Vec<i32>` substitution table, not `Vec<(String, Ty)>` (tuples-as-values are not storable — §2.0). `ty_to_string` / `ty_mangle` take the arena triple, not a `Ty` value. Generic-struct support (B0a) is present: `ty_named` with args + substitution in `ty_subst`. |

### 2.15 `types_typecheck.fer` — the type checker + `ProgramInfo`

| | |
|---|---|
| Flat filename | `types_typecheck.fer` |
| Reuse source | `ferra-src/types_typecheck.fer` (4513 lines) — **copy verbatim**. Rust source: `src/typecheck.rs` (4220 lines), `Checker` + scopes + signatures + `ProgramInfo` + `check_with_info`. This is the largest typechecking file; expect the most debugging time here if any copy diverges. |
| Exact `pub` exports | Checker-state slot constants `TC_CK_OK..TC_CK_NSLOTS` (0–12), `TC_VAR_STRIDE = 4`, `TC_VARTYPE_STRIDE = 4`. `pub struct ProgramInfo { ok: bool, err_message: String, err_file: String, err_line: i32, err_col: i32, tys: Vec<i32>, tych: Vec<i32>, ss: Vec<String>, ch: Vec<i32>, defs: Vec<i32>, vartypes: Vec<i32> }`; `tc_info_new(...) -> ProgramInfo`; `tc_info_to_error(info: &ProgramInfo) -> CompileError`; accessors `tc_info_fn`, `tc_info_fn_ret`, `tc_info_fn_nparams`, `tc_info_fn_param_name`, `tc_info_fn_param_ty`, `tc_info_fn_type_params`, `tc_info_struct_field_ty`, `tc_info_struct_fields`, `tc_info_enum_variants`, `tc_info_const_ty`, `tc_info_var_ty_by_ordinal`, `tc_info_var_ty`, `tc_info_ty_string`, `tc_info_ty_kind`, `tc_info_ty_a`, `tc_info_ty_b`, `tc_info_ty_nargs`, `tc_info_ty_arg`, `tc_info_ty_is_copy`, `tc_info_ty_contains_ref`, `tc_info_ty_strip_refs`, `tc_info_ty_named_name`, `tc_info_find_ty`, `tc_info_enum_variant_field_tys`, `tc_info_struct_type_params`, `tc_info_is_enum`, `tc_info_is_struct`, `tc_info_enum_names`; `tc_ok(ck: &Vec<i32>) -> bool`; `tc_err_ty(ck: &Vec<i32>) -> i32`; `pub struct TcVariant` (see Appendix A); `tc_infer(p: &Program, ck: &mut Vec<i32>, em: &mut Vec<String>, tys: &mut Vec<i32>, tych: &mut Vec<i32>, ss: &mut Vec<String>, ch: &mut Vec<i32>, defs: &mut Vec<i32>, tnames: &Vec<i32>, vars: &mut Vec<i32>, vartypes: &mut Vec<i32>, expr: i32, expected: i32) -> i32`; `typecheck_check_with_info(p: &Program) -> ProgramInfo`; `typecheck_check(p: &Program) -> ProgramInfo`. |
| Deviation from `STRUCTURE.md` | `ProgramInfo` is the arena struct above, NOT `ProgramInfo { fns: Vec<(String, FnSigInfo)>, structs: …, var_types: Vec<(String, String, i32, Ty)> }` — no tuples, no nested structs, no `HashMap`s. `var_types` key is `(function, name, scope depth)` plus **ordinal** (see below). `typecheck_check_with_info` returns `ProgramInfo` (embedded error channel), not `Result<ProgramInfo, CompileError>`. `typecheck_check` also returns `ProgramInfo` (not `Result<(), CompileError>`). **Includes the B9 bug-1 fix**: `tc_info_var_ty_by_ordinal` — `tc_info_var_ty` keys by (function, name, depth) and returns the first match, so two `let el` bindings at the same depth in different branches (a `String el` and an `i32 el`) resolved to the wrong type; the ordinal-based lookup (declaration ordinal = var id, params first then statements in AST order) fixes it. The clean copy MUST include it; `borrowck_liveness.fer`'s `bc_declare_unbound` depends on it (§2.17). Exhaustiveness is delegated to `types_exhaust.fer` (§2.16). `HashMap<String, V>` typing is supported (`types_typecheck.fer:972,3624`). |

### 2.16 `types_exhaust.fer` — match exhaustiveness

| | |
|---|---|
| Flat filename | `types_exhaust.fer` |
| Reuse source | `ferra-src/types_exhaust.fer` (414 lines) — **copy verbatim**. Rust source: `src/typecheck.rs`, exhaustiveness computation (self-contained pure computation). |
| Exact `pub` exports | `pub fn exhaust_join(items: &Vec<String>, sep: &str) -> String`; `pub fn exhaust_after_colon(name: &str) -> String`; `pub fn exhaust_before_colon(name: &str) -> String`; `pub fn exhaust_enum_def(defs: &Vec<i32>, name_ss: i32) -> i32`; `pub fn exhaust_enum_def_by_name(defs: &Vec<i32>, ss: &Vec<String>, name: &str) -> i32`; `pub fn exhaust_enum_variant_count(defs: &Vec<i32>, e: i32) -> i32`; `pub fn exhaust_enum_variant_name(defs: &Vec<i32>, ch: &Vec<i32>, ss: &Vec<String>, e: i32, v: i32) -> String`; `pub fn exhaust_bare_unit_variant(defs: &Vec<i32>, ch: &Vec<i32>, ss: &Vec<String>, name: &str) -> i32`; `pub fn exhaust_pattern_is_irrefutable(p: &Program, defs: &Vec<i32>, ch: &Vec<i32>, ss: &Vec<String>, pat: i32) -> bool`; `pub fn exhaust_missing(p: &Program, tys: &Vec<i32>, tych: &Vec<i32>, ss: &Vec<String>, defs: &Vec<i32>, ch: &Vec<i32>, scrut: i32, match_node: i32) -> Vec<String>`; `pub fn exhaust_check(p: &Program, tys: &Vec<i32>, tych: &Vec<i32>, ss: &Vec<String>, defs: &Vec<i32>, ch: &Vec<i32>, scrut: i32, match_node: i32) -> String`. |
| Deviation from `STRUCTURE.md` | `exhaust_check` returns a `String` (`""` = exhaustive, else the missing-case message), NOT `Result<(), CompileError>`. `exhaust_missing` returns `Vec<String>` as specified. All inputs are arena indices + tables, not `Ty`/`MatchArm` values. Rules match §1.4: every enum variant, both booleans, or `_`; `i32` always needs `_`; a variant counts only if its pattern args are all irrefutable; `Some(0)` does not cover `Some`. |

### 2.17 `borrowck_liveness.fer` — use analysis + shared borrowck state

| | |
|---|---|
| Flat filename | `borrowck_liveness.fer` |
| Reuse source | `ferra-src/borrowck_liveness.fer` (847 lines) — **copy verbatim**. Rust source: `src/borrowck.rs` (3813 lines), use/liveness analysis half + shared state machine. |
| Exact `pub` exports | State slots `BC_MODE..BC_NSLOTS` (0–15), modes `BC_ANALYZE = 0, BC_CHECK = 1`, var slots `BC_VAR_STRIDE = 8` (`BC_VAR_NAME/TY/DEPTH/MOVED/MOVED_LINE/NO_MOVE/BSTART/BLEN`), scope stride `BC_SCOPE_STRIDE = 3`, origin stride `BC_ORIGIN_STRIDE = 4` (`BC_ORG_LOCAL/TEMP/UNKNOWN`), loop stride `BC_LOOP_STRIDE = 2`, steps `BC_STEP_DEREF = 0, BC_STEP_INDEX = 1`. Functions: `bc_state_new() -> Vec<i32>`; `bc_node_file`, `bc_fail_at`, `bc_fail_cur`, `bc_push_scope`, `bc_scopes_pop`, `bc_lookup_var`, `bc_var_ty`, `bc_declare_unbound`, `bc_declare`, `bc_bind`, `bc_set_var_borrow`, `bc_var_name`, `bc_record_use`, `bc_enter_loop`, `bc_exit_loop`, `bc_liveness_compute(p: &Program, info: &ProgramInfo, fn_node: i32) -> Vec<i32>`. (Full signatures in Appendix A.) |
| Deviation from `STRUCTURE.md` | There is no `UseInfo { var, last_stmt }` struct and no `Vec<UseInfo>`: `bc_liveness_compute` returns a `Vec<i32>` last-use table, and liveness shares the `bc_*` state machine (`BC_ANALYZE` mode) with the checking pass (`BC_CHECK` mode) — the split between this file and `borrowck_borrowck.fer` is by pass/mode, not by a clean `UseInfo` interface. **Includes the B9 bug-1 fix**: `bc_declare_unbound` uses the declaration ordinal via `tc_info_var_ty_by_ordinal` first, falling back to name/depth lookup. A borrow whose holder is never used ends immediately after its creation statement; uses in `if`/`match` branches attribute to the enclosing statement; uses in a loop body are live until loop end — as specified. |

### 2.18 `borrowck_borrowck.fer` — the borrow checker

| | |
|---|---|
| Flat filename | `borrowck_borrowck.fer` |
| Reuse source | `ferra-src/borrowck_borrowck.fer` (3426 lines) — **copy verbatim**. Rust source: `src/borrowck.rs` (3813 lines), loan/place checking half. |
| Exact `pub` exports | Context constants `BC_CTX_MOVE = 0, BC_CTX_READ = 1, BC_CTX_DROP = 2`; destinations `BC_DEST_TRANSIENT = -1, BC_DEST_ESCAPED = -2`; uses `BC_USE_READ/MOVE/WRITE` (0–2); escapes `BC_ESC_RETURN = 0, BC_ESC_BLOCK_TAIL = 1`; loan table `BC_LOAN_STRIDE = 9` (`BC_LOAN_ROOT/PSTART/PLEN/MUT/BKIND/BVAR/DERIVED/FREEZE/LINE`); borrower kinds `BC_BORROWER_VAR/TRANSIENT/ESCAPED` (0–2). `pub struct BorrowckResult { ok: bool, err_message: String, err_file: String, err_line: i32, err_col: i32 }`; `borrowck_result_new(...) -> BorrowckResult`; `borrowck_to_error(r: &BorrowckResult) -> CompileError`; `borrowck_check(p: &Program, info: &ProgramInfo) -> BorrowckResult`. (Plus many `pub` internal helpers — full list in Appendix A; the entry point is the contract, the helpers are not to be called from other files.) |
| Deviation from `STRUCTURE.md` | No `Loan { place, mutable, span }` / `Place { root, steps }` / `PlaceStep` structs — loans and places are rows in flat `Vec<i32>` tables (stride 9 for loans). Returns `BorrowckResult`, not `Result<(), CompileError>`. Never re-derives types: everything comes from `ProgramInfo.var_types` + `ty_is_copy`. Model matches §1.4 exactly (one owner, `Copy` = integers/floats/`bool`/`char`/`&T`/tuples/arrays of `Copy`, `&mut T` not `Copy`, borrow must not outlive owner, move-out-of-borrowed-content error, field-move approximates whole-struct move, deref-assign through `&mut` allowed, reborrow freezes original, call-returned reference borrows from reference-typed arguments, prefix-overlap place conflicts, array indices not distinguished, different struct fields do not conflict). Produces no data for later stages. |

### 2.19 `ir_ir.fer` — IR vocabulary + printer

| | |
|---|---|
| Flat filename | `ir_ir.fer` |
| Reuse source | `ferra-src/ir_ir.fer` (1351 lines) — **copy verbatim**. Rust source: `src/ir.rs` (9050 lines), vocabulary + printer half (`IrTy`, `IrInstr`, `IrFn`, `IrProgram`, `StrLit`, `Display`). |
| Exact `pub` exports | Type kinds `IR_TY_STRIDE = 6`, `IR_TY_INT..IR_TY_ENUM` (0–15, incl. `IR_TY_MAP = 8` for `HashMap`); binops `IR_BIN_ADD..IR_BIN_STRNE` (0–17); unops `IR_UN_NEG/NOTBOOL/NOTINT` (0–2); drops `IR_DROP_STRING..IR_DROP_VECSTR` (0–5); prints `IR_PRINT_INT/BOOL/STR` (0–2); instructions `IR_INS_STRIDE = 8`, `IR_CONST..IR_EXIT` (0–39: `CONST, STRCONST, COPY, BIN, UN, LOAD, STORE, LOADOFF, STOREOFF, ADDROF, STRFROM, BOXNEW, INDEXADDR, STRLEN, VECNEW, VECPUSH, VECLEN, VECDATA, VECINDEXADDR, SLICENEW, SLICELEN, SLICEDATA, SLICEINDEXADDR, ENUMNEW, ENUMTAG, ENUMPAYLOAD, ENUMNEWMULTI, STRINDEX, SLICEOFARRAY, DROP, CALL, PRINT, PRINTLIT, PRINTNEWLINE, JUMP, JUMPIF, JUMPIFNOT, LABEL, RETURN, EXIT`); fn stride `IR_FN_STRIDE = 9`. Type constructors/accessors `ir_ty_new`, `ir_ty_int/bool/str/string/unit/ptr/box/array/vec/map/slice/option/result/tuple/struct/enum`, `ir_ss_intern`, `ir_ty_kind/a/b/c/d/count/nargs/arg`, `ir_ty_named_name`, `ir_ty_struct_nargs/arg`, `ir_ty_nfields/field`, `ir_ty_variant_start/len/field`, `ir_ty_name`, `ir_ty_slot_count`, `ir_ty_field_offsets`, `ir_ty_is_heap`, `ir_ty_drop_kind`, `ir_ty_eq`, `ir_ty_to_string`, `ir_ty_mangle`; instruction builders/accessors `ir_ins_push`, `ir_ich_append`, `ir_ins_count/kind/dest/a/b/c/d/lst/llen`, `ir_ins_set`, `ir_emit`, `ir_emit_const/copy/call/multi`; name helpers `ir_binop_str`, `ir_drop_kind_str`, `ir_print_kind_str`, `ir_instr_to_string(ins, ich, call_names, i: i32) -> String`; `pub struct IrProgram { fn_names: Vec<String>, fn_meta: Vec<i32>, fnch: Vec<i32>, fn_strs: Vec<String>, ins: Vec<i32>, ich: Vec<i32>, call_names: Vec<String>, irt: Vec<i32>, irch: Vec<i32>, iss: Vec<String>, strs: Vec<String> }`; `ir_program_new(...) -> IrProgram`; `ir_program_fn_count`, `ir_program_fn_name`, … (full list in Appendix A). |
| Deviation from `STRUCTURE.md` | No `Temp`/`LabelId` type aliases (Ferra has none) — temps/labels are `i32` by convention. No `IrTy`/`IrInstr`/`IrFn`/`StrLit` enums/structs — IR types are interned `i32` indices (stride 6), instructions are rows in `ins: Vec<i32>` (stride 8), functions are rows in `fn_meta` (stride 9). String literals are `strs: Vec<String>` in `IrProgram`, not `StrLit { label, bytes: Vec<i32> }`. Extra instruction variants vs §1.4: `LOADOFF`, `STOREOFF`, `ENUMNEWMULTI` (needed for struct/enum values and the `HashMap` header box). `--dump-ir` rendering is assembled from `ir_instr_to_string` (there is no single `ir_print(prog)` function — verify the driver-side assembly when copying). `IR_CONST` values are `i32` (Rust IR uses `i64`); folded constants outside the `i32` range are out of scope. |

### 2.20 `ir_lower.fer` — AST → IR lowering

| | |
|---|---|
| Flat filename | `ir_lower.fer` |
| Reuse source | `ferra-src/ir_lower.fer` (7176 lines) — **copy verbatim**. Rust source: `src/ir.rs` (9050 lines), lowering half (`lower`, `FnLower`, generic instantiation, drops, builtins). Largest single file in the compiler; copy it whole, do not split it in the clean rebuild. |
| Exact `pub` exports | `pub struct IrLowerResult { ok: bool, err_message: String, err_file: String, err_line: i32, err_col: i32, prog: IrProgram }`; `ir_lower_result_new(...) -> IrLowerResult`; `ir_lower_to_error(r: &IrLowerResult) -> CompileError`; entry `pub fn ir_lower(p: &Program, info: &ProgramInfo) -> IrLowerResult` (ir_lower.fer:7018); `HashMap` layout constants `IR_MAP_BUCKETS_OFF = 8, IR_MAP_KEYS_OFF = 16, IR_MAP_VALS_OFF = 24, IR_MAP_NEXT_OFF = 32, IR_MAP_LIVE_OFF = 40, IR_MAP_LEN_OFF = 48, IR_MAP_CAP_OFF = 56, IR_MAP_INIT_CAP = 16`; plus ~160 `pub` internal helpers (`ir_st_new`, `ir_err`, `ir_fresh_temp`, `ir_fresh_label`, `ir_ty_from_tc`, `ir_lower_expr_ctx/read/move`, `ir_with_expected`, `ir_lower_fn`, `ir_map_hash`, `ir_call_runtime_0/1/2/3`, `ir_fn_param_ty`, `ir_coerce_vec_ptr_to_slice`, … — full list in Appendix A; only `ir_lower` is the cross-file contract). |
| Deviation from `STRUCTURE.md` | Takes `(Program, ProgramInfo)` as specified (§2.6 — the intended change from Rust, where `lower()` re-derives signatures). Returns `IrLowerResult`, not `Result<IrProgram, CompileError>`. Re-runs expansion internally (idempotent). Generic monomorphization per call site (`__mono_<name>_<mangled-type>`) as specified. Rejected with a clear located error (never a miscompile): floats, tuples, struct/enum values in the unsupported positions, `Vec<Vec<_>>`, `&mut` slices, open-ended/inclusive ranges, `&mut v[i]`, equality on `Option`/`Result` — same list as Rust. **Includes the three B9 fixes** (STAGE1.md): (1) `set_executable` arity — separate 1-arg arm calling `ferra_set_executable` returning `Result<(), String>` (ir_lower.fer:4945–4962), NOT grouped with the 2-arg `write`/`write_bytes` arm; (2) `&mut *nd` reborrow — `ir_lower_ref` Deref arm + plain-call args lowered with the parameter type as expected via `ir_fn_param_ty` (generic calls deliberately unchanged — Rust lowers their args plain too); (3) `write_bytes` arity — split from the `write` arm; data pointer + length extracted (`IR_VECDATA`/`IR_VECLEN` for `Vec<u8>`, `IR_SLICEDATA`/`IR_SLICELEN` for `&[u8]`) and `ir_call_runtime_3("ferra_write_bytes", path, data, len)` (ir_lower.fer:4968–5009). Pre-fix stage-1 wrote 0-byte files while reporting `Ok` — the clean copy MUST include all three; §6 has a grep check for each. **HashMap lowering differs from Rust by design** (see §5). |

### 2.21 `ir_opt.fer` — IR optimisation (constant folding)

| | |
|---|---|
| Flat filename | `ir_opt.fer` |
| Reuse source | `ferra-src/ir_opt.fer` (296 lines) — **copy verbatim**. Rust source: `src/ir.rs`, constant folding (folded into lowering in Rust; a separate pass here, as `STRUCTURE.md` requires). |
| Exact `pub` exports | `pub fn ir_opt_const_binop(op: i32, l: i32, r: i32) -> i32`; `pub fn ir_opt_binop_foldable(op: i32, r: i32) -> bool`; `pub fn ir_opt_copy_i32(v: &Vec<i32>) -> Vec<i32>`; `pub fn ir_opt_copy_str(v: &Vec<String>) -> Vec<String>`; `pub fn ir_optimise(prog: &IrProgram) -> IrProgram`. |
| Deviation from `STRUCTURE.md` | None in behaviour (constant folding of integer literals, never folding div/mod by zero). Signature is `ir_optimise(&IrProgram) -> IrProgram` as specified. No dead-code elimination, no register allocation (deferred, PLAN.md Phase 8). |

### 2.22 `codegen_x86.fer` — machine-code encoder

| | |
|---|---|
| Flat filename | `codegen_x86.fer` |
| Reuse source | `ferra-src/codegen_x86.fer` (590 lines) — **copy verbatim**. Rust source: `src/elf.rs` (2335 lines), `Emitter` encoding half (REX/ModR/M, fixups, per-instruction encoders). |
| Exact `pub` exports | Register constants `X86_RAX..` (see Appendix A); `x86_rex`, `x86_modrm`, `x86_slot_disp`; byte emitters `x86_b`, `x86_raw`, `x86_u32`, `x86_u64`, `x86_put_u32_at`, `x86_syscall`, `x86_ret`; symbol/label/local/data tables `x86_sym_find/add`, `x86_label_find/add`, `x86_local_find/add`, `x86_data_find`; fixups `x86_fixup_add`; instruction encoders `x86_push_reg`, `x86_pop_reg`, `x86_mov_imm32_reg`, `x86_mov_imm64_reg`, `x86_rr`, `x86_reg_op`, `x86_imm8_reg`, `x86_shift_imm8`, `x86_shift_cl`, `x86_mem_rbp`, `x86_mem_base`, `x86_movzbq_indexed`, `x86_movzbq_base`, `x86_lea_rip`, `x86_store_rip`, `x86_load_rip`, `x86_call_sym`, `x86_jmp_code`, `x86_jmp_label`, `x86_jcc_label`, `x86_jcc_code`, `x86_jmp_local`, `x86_jcc_local`, `x86_mov_reg_to_slot`, `x86_mov_slot_to_reg`; `pub fn x86_patch_fixups(code: &mut Vec<i32>, fx_pos: &Vec<i32>, fx_kind: &Vec<i32>, fx_name: &Vec<String>, fx_fn: &Vec<i32>, fx_label: &Vec<i32>, sym_names: &Vec<String>, sym_off: &Vec<i32>, lab_fn: &Vec<i32>, lab_id: &Vec<i32>, lab_off: &Vec<i32>, loc_names: &Vec<String>, loc_off: &Vec<i32>, data_names: &Vec<String>, data_off: &Vec<i32>, text_vaddr: i32, data_vaddr: i32) -> i32`. |
| Deviation from `STRUCTURE.md` | No `Encoder { code, fixups, syms, labels, locals }` struct and no `Fixup { pos, target }` / `FixupTarget` enum — the encoder state is **10+ parallel `Vec` parameters** threaded through every function (`code`, `fx_pos`, `fx_kind`, `fx_name`, `fx_fn`, `fx_label`, `sym_names`, `sym_off`, …). Same reason as §2.0: a struct holding `Vec` fields that is mutated through the struct corrupts (BUG-4). `x86_patch_fixups` returns an `i32` status, not `Result<Encoder, CompileError>`. Byte buffers are `Vec<i32>` (0–255), as specified (G6 workaround — but see §2.9: `Vec<u8>` itself now works; the compiler keeps `Vec<i32>` by convention, and the driver converts at the `write_bytes` boundary). Bitwise ops/shifts on 64-bit slots work (G9 — verified in practice: the encoder and runtime rely on them and stage-1/2 binaries run). |

### 2.23 `codegen_elf.fer` — ELF writer

| | |
|---|---|
| Flat filename | `codegen_elf.fer` |
| Reuse source | `ferra-src/codegen_elf.fer` (118 lines) — **copy verbatim**. Rust source: `src/elf.rs`, file-format half (`finish`, ELF header + program header). |
| Exact `pub` exports | `pub fn elf_base() -> i32` (0x400000); `pub fn elf_text_off() -> i32` (0x80); `pub fn elf_entry() -> i32`; `pub fn elf_put_u16(out: &mut Vec<i32>, off: i32, v: i32)`; `pub fn elf_put_u32(out: &mut Vec<i32>, off: i32, v: i32)`; `pub fn elf_put_u64(out: &mut Vec<i32>, off: i32, v: i32)`; `pub fn elf_write(text: &Vec<i32>, rodata: &Vec<i32>) -> Vec<i32>`. |
| Deviation from `STRUCTURE.md` | `elf_write` takes `(text, rodata)` and returns `Vec<i32>` directly — NOT `elf_write(text, rodata, entry_offset) -> Result<Vec<i32>, CompileError>` (§1.4). There is no `entry_offset` parameter (entry is fixed: `_start` at `elf_entry()`) and no failure mode (the writer cannot fail on these inputs). Layout as specified: ELF header (64 bytes) + one program header (56 bytes), base `0x400000`, `.text` at offset `0x80`, one `PT_LOAD` (`R+W+X`) holding `.text` then `.rodata`, entry `_start`. No `.bss`. |

### 2.24 `codegen_runtime.fer` — runtime helpers (machine code)

| | |
|---|---|
| Flat filename | `codegen_runtime.fer` |
| Reuse source | `ferra-src/codegen_runtime.fer` (1308 lines) — **copy verbatim**. Rust source: `src/elf.rs`, runtime helpers (`emit_runtime`, `emit_alloc/free/realloc`, `emit_write_*`, `emit_args`, `emit_read_to_string`, …) + B0b/B0c helpers (`ferra_str_concat`, `ferra_write_bytes`, `ferra_set_executable`, …). |
| Exact `pub` exports | Name helpers `runtime_drop_helper(kind: i32) -> String`, `runtime_print_helper(kind: i32) -> String` (the `DropKind`/`PrintKind` → helper-name mapping, as specified). One `pub fn runtime_<helper>(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>)` per helper: `runtime_alloc`, `runtime_free`, `runtime_realloc`, `runtime_write_i64`, `runtime_write_bool`, `runtime_write_str`, `runtime_str_eq`, `runtime_panic(..., sym: &str, data: &str, len: i32)`, `runtime_string_from`, `runtime_box_new`, `runtime_drop_string`, `runtime_drop(..., sym: &str, done: &str)`, `runtime_vec_new`, `runtime_vec_push`, `runtime_slice_new`, `runtime_slice_of_array`, `runtime_enum_new`, `runtime_drop_vec_string`, `runtime_string_from_cstr`, `runtime_string_from_bytes`, `runtime_str_concat`, `runtime_str_slice`, `runtime_string_from_char`, `runtime_int_to_string`, `runtime_bool_to_string`, `runtime_str_contains`, `runtime_str_find`, `runtime_path_to_cstr`, `runtime_write_to_string`, `runtime_write_bytes`, `runtime_set_executable`, `runtime_args`, `runtime_read_to_string`, and `runtime_emit(...)` (emits every helper, registers symbols). (Full list in Appendix A.) |
| Deviation from `STRUCTURE.md` | No `runtime_emit(e: Encoder) -> Encoder` — every helper takes the same 10 parallel `Vec` parameters (code, fixup tables, symbol tables, local tables; §2.22 rule). Heap layouts as specified: `String` = length-prefixed heap buffer (length quad immediately before bytes); `Box<T>` = pointer to one 8-byte slot; `Vec<T>` = header `[len:8][cap:8]` + 8-byte slots; slice `&[T]` = box `[data_ptr:8][len:8]`; `Option`/`Result` = box `[tag:8][payload:8]` (`None` 0 / `Some` 1; `Ok` 0 / `Err` 1). **Freelist allocator (B9 Fix 2) is in this file**: single-page (4096-byte) blocks cached in a singly-linked list rooted at the writable `ferra_freelist` quad (`ferra_freecount`, capped at 4096 blocks = 16 MiB retained; both quads in the writable tail of `.rodata` next to `ferra_argc`/`ferra_argv`). `ferra_alloc` pops the head when `size + 8 <= 4096`; `ferra_free` pushes exactly-4096-byte regions instead of munmapping. Single-threaded programs only. **The Rust compiler (`src/elf.rs`) does NOT have this freelist** (B0 follow-up in `STAGE1.md`, not done — `src/*.rs` is frozen) — so stage-1 binaries (built by Rust) keep the old allocator and clean-stage1 will too; the freelist only takes effect in binaries built by clean-stage1 (i.e. clean-stage2 and later). Do not "fix" this asymmetry during the rebuild; it is documented and intended. Panic helpers: `ferra_panic_divzero` / `ferra_panic_index` / `ferra_panic_oom` (via `runtime_panic` with symbol/data/len). |

### 2.25 `codegen_codegen.fer` — backend driver

| | |
|---|---|
| Flat filename | `codegen_codegen.fer` |
| Reuse source | `ferra-src/codegen_codegen.fer` (903 lines) — **copy verbatim**. Rust sources: `src/codegen.rs` (1733 lines, instruction-selection half — rewritten against the `x86.fer` encoder, not transliterated from assembly text) + `src/elf.rs` (`emit_fn`/`emit_instr` part). The `--emit-asm` backend (`src/codegen.rs` as a whole) is deleted, not ported (`STRUCTURE.md` §3.3). |
| Exact `pub` exports | `pub struct CodegenResult { ok: bool, err_message: String, err_file: String, err_line: i32, err_col: i32, bytes: Vec<i32> }`; `codegen_result_new(...) -> CodegenResult`; `codegen_result_ok(bytes: Vec<i32>) -> CodegenResult`; `codegen_empty_bytes() -> Vec<i32>`; `codegen_result_err(message: String, file: String, line: i32, col: i32) -> CodegenResult`; `codegen_arg_reg(i: i32) -> i32`; `codegen_rodata_str(rodata: &mut Vec<i32>, s: &str)`; `codegen_rodata_lenpref(rodata: &mut Vec<i32>, s: &str)`; `codegen_data_add(names: &mut Vec<String>, offs: &mut Vec<i32>, rodata: &Vec<i32>, name: &str)`; `codegen_build_rodata(strs: &Vec<String>, rodata: &mut Vec<i32>, data_names: &mut Vec<String>, data_off: &mut Vec<i32>)`; `codegen_emit_call(...)`; `codegen_emit_bin(...)`; `codegen_emit_instr(...)`; `codegen_emit_fn(...)`; `pub fn codegen_emit(prog: &IrProgram) -> CodegenResult`. |
| Deviation from `STRUCTURE.md` | Returns `CodegenResult`, not `Result<Vec<i32>, CompileError>`. Emits `_start` (saves `argc`/`argv`, calls `main`, exits with its return via syscall 60), one stack slot per temp, System V ABI (`rdi, rsi, rdx, rcx, r8, r9`, rest on stack, return in `rax`), all integers 64-bit slots, signed comparisons. Lays out `.rodata` (length-prefixed strings, `ferra_argc`/`ferra_argv` + freelist quads), patches fixups, hands `.text` + `.rodata` to `elf_write`. Single backend: direct ELF only. |

### 2.26 Summary table — near-direct reuse vs real rewrite

"Reuse" below means: the clean file is a verbatim copy of the
existing Ferra file. "Rewrite" would mean new code; **no file needs
a rewrite** — that is the point of the copy-verbatim-first strategy.
The table instead grades how far each file already is from
`STRUCTURE.md` §1.4 (i.e. how much of its content is a *deviation*
an implementation agent must understand, not re-derive).

| # | Clean file | Existing source (lines) | Grade | What the agent must know |
|---|---|---|---|---|
| 1 | `main.fer` | `ferra-src/main.fer` (18) | Direct copy | Nothing — verbatim. |
| 2 | `driver.fer` | `ferra-src/driver.fer` (503) | Direct copy, deviations documented | §2.2 (a)–(h): no `Command`/`Flags`, stdout errors, `run` does not execute, extra `--stop-after-*` flags. |
| 3 | `common_span.fer` | `ferra-src/common_span.fer` (31) | Direct copy, matches spec | Byte-based columns. |
| 4 | `common_diag.fer` | `ferra-src/common_diag.fer` (35) | Direct copy, matches spec | — |
| 5 | `common_collections.fer` | — (does not exist) | **Do not create** | §2.5: builtin `HashMap` + per-file arena scans. |
| 6 | `common_strbuf.fer` | — (does not exist) | **Do not create** | §2.6: B0b `+`/`format!`/`push_str` used directly. |
| 7 | `lexer_token.fer` | `ferra-src/lexer_token.fer` (484) | Direct copy | Token stream is `LexResult`, not `Vec<Token>`. |
| 8 | `lexer_lexer.fer` | `ferra-src/lexer_lexer.fer` (562) | Direct copy | Returns `LexResult`, not `Result<Vec<Token>, _>`. |
| 9 | `ast_ast.fer` | `ferra-src/ast_ast.fer` (709) | Direct copy, **representation differs from spec** | §2.0/§2.9: flat arena, stride 12, `ParseResult`. |
| 10 | `ast_print.fer` | `ferra-src/ast_print.fer` (752) | Direct copy | Takes `ParseResult` + index. |
| 11 | `parser_parser.fer` | `ferra-src/parser_parser.fer` (2192) | Direct copy | `ParseResult`; `&mut *v` reborrow discipline. |
| 12 | `expand_expand.fer` | `ferra-src/expand_expand.fer` (905) | Direct copy | Returns `Program` (embedded error), not `Result`. |
| 13 | `modules_loader.fer` | `ferra-src/modules_loader.fer` (740) | Direct copy, includes B8 fix | Verify `AST_EXPR_CAST` in remap (§6). |
| 14 | `types_ty.fer` | `ferra-src/types_ty.fer` (1050) | Direct copy, **representation differs from spec** | `Ty` = interned `i32` index, stride 6. |
| 15 | `types_typecheck.fer` | `ferra-src/types_typecheck.fer` (4513) | Direct copy, includes B9 fix | Ordinal var lookup; largest file. |
| 16 | `types_exhaust.fer` | `ferra-src/types_exhaust.fer` (414) | Direct copy | `exhaust_check` returns `String`. |
| 17 | `borrowck_liveness.fer` | `ferra-src/borrowck_liveness.fer` (847) | Direct copy, includes B9 fix | Shared `bc_*` state machine; `Vec<i32>` last-use table. |
| 18 | `borrowck_borrowck.fer` | `ferra-src/borrowck_borrowck.fer` (3426) | Direct copy, **representation differs from spec** | Loans/places are flat tables, not structs. |
| 19 | `ir_ir.fer` | `ferra-src/ir_ir.fer` (1351) | Direct copy, **representation differs from spec** | Arena IR; `i32` consts; extra `LOADOFF/STOREOFF/ENUMNEWMULTI`. |
| 20 | `ir_lower.fer` | `ferra-src/ir_lower.fer` (7176) | Direct copy, includes 3× B9 fixes | Verify all three fixes by grep (§6); djb2 hashmap (§5). |
| 21 | `ir_opt.fer` | `ferra-src/ir_opt.fer` (296) | Direct copy, matches spec | — |
| 22 | `codegen_x86.fer` | `ferra-src/codegen_x86.fer` (590) | Direct copy, **representation differs from spec** | No `Encoder` struct; parallel `Vec` params. |
| 23 | `codegen_elf.fer` | `ferra-src/codegen_elf.fer` (118) | Direct copy | `elf_write(text, rodata) -> Vec<i32>`, no `Result`. |
| 24 | `codegen_runtime.fer` | `ferra-src/codegen_runtime.fer` (1308) | Direct copy | 10 parallel `Vec` params; freelist (B9). |
| 25 | `codegen_codegen.fer` | `ferra-src/codegen_codegen.fer` (903) | Direct copy | Returns `CodegenResult`, not `Result<Vec<i32>, _>`. |

Net: **23 files copied verbatim, 2 files deliberately not created,
0 files rewritten.** Any agent that finds itself writing a new
algorithm during B0–B10 has misunderstood the task — stop and
re-read §2.0 and the corresponding §2.x row.

### 2.27 `STRUCTURE.md` assumptions that are now FALSE

Checked against `BOOTSTRAP.md` (B0a/B0b/B0c) and against the running
compiler (2026-12-09). "False" means: do not build on it.

1. **§4 G1 as stated ("struct/enum values need a gap-fill; the
   rebuild cannot run a single stage without it") — RESOLVED, but
   narrower than assumed.** Non-recursive struct/enum values DO work
   (B0a). What still does NOT work: recursive enums, `Vec<Enum>`,
   `Vec<Struct>`, struct `Result`/`Option` payloads, `Vec<Vec<T>>`
   (§2.0 table, verified). The arena representation exists because
   of the second list, not the first.
2. **§4 G4 (no map; `Vec`-of-pairs `StrMap` in `common/collections.fer`)
   — FALSE as a design need.** B0c provides a real builtin
   `HashMap<String, V>` (FNV-1a, insertion-ordered iteration). The
   `Vec`-of-pairs file was never built and must not be built now.
3. **§4 G5 (no file writing / chmod / stderr) — PARTLY FALSE.**
   `std::fs::write`, `std::fs::write_bytes`, `std::fs::set_executable`
   all exist (B0b, verified: wrote `ab` to disk). **stderr printing
   (`eprintln!`) is still absent** — errors still go to stdout.
   Exit codes work via `main() -> i32`.
4. **§4 G6 (`Vec<u8>` not in the supported list; bytes as `Vec<i32>`)
   — FALSE as a limitation, TRUE as a convention.** `Vec<u8>` works
   (verified: `Vec::new()` + `push(65)` + `len()` runs; `write_bytes`
   takes `Vec<u8>` / `&[u8]`). The compiler keeps `Vec<i32>` byte
   buffers by convention only; a future cleanup MAY switch to
   `Vec<u8>`, but that is out of scope for B0–B10.
5. **§4 G7 (no string building; `StrBuf` workaround) — FALSE.**
   `+`, `+=`, `push_str`, `push`, `format!`, `.to_string()` and the
   §2.6 string methods all exist (B0b, verified). No `StrBuf` file.
6. **§4 G8 (`Result<T, E>` with struct/enum payloads — "the natural
   fix, both are G1") — FALSE: not fixed.** `Result<S, String>` is
   still rejected (verified). Hence the result-struct error channel
   (§2.0 rule 2) is load-bearing, not a stylistic choice.
7. **§4 G11 (path handling needs a gap-fill) — RESOLVED by string
   ops.** `loader_dir_of` / `loader_join_module` / `loader_file_name`
   do it with `+`, indexing, and `.split()`-style loops. No
   canonicalization (hence the relative-path missing-module message).
8. **§4 G15 (tuples in codegen — "represented as named struct or
   parallel Vecs") — PARTLY FALSE.** Tuples DO work in codegen now
   (B0a, `tests/tuples.fer` passes). What is still true: a tuple
   *type* cannot be stored as a value in a `Vec` field or returned
   as a multi-value result — hence parallel `Vec`s and result structs
   remain the pattern wherever a "pair" crosses a function boundary.
9. **§3.1 line counts — STALE.** See §2.0 note (e.g. `src/ir.rs`
   9050 not 4879, `src/typecheck.rs` 4220 not 3438). Use measured
   counts; do not cite `STRUCTURE.md` §3.1 counts in step reports.
10. **§1.4 `driver.fer` (`Command`/`Flags` structs) and §2.7
    (`Result<T, CompileError>` at every stage boundary) — NOT AS
    BUILT.** The driver uses local flag variables; every stage uses
    the embedded-error result struct (§2.0 rule 2). The pipeline
    order and the single-error / first-error-wins semantics ARE as
    specified.
11. **§5 B0 test list (`strbuf.fer`, `collections_strmap.fer` unit
    programs) — OBSOLETE.** Those files do not exist; the B0 tests
    are the driver help/version/usage cases + `diag_render` cases
    only (§4, B0).
12. **§2.8 IR list ("the full list") — INCOMPLETE.** The real IR has
    three more instructions than §1.4 lists: `LOADOFF`, `STOREOFF`,
    `ENUMNEWMULTI` (§2.19). Any `--dump-ir` oracle must expect them.

### 2.28 B0 gap-fill verification log (run 2026-12-09)

Programs in `/tmp/gapverify/`, run with
`~/workspace/work/ferra-lang/target/debug/ferra run <file>.fer`.
`rc` here is the shell pipeline's; the `ferra run` output is quoted.

| Check | Program | Result |
|---|---|---|
| Struct values | `struct Point { x: i32, y: i32 }`, literal + `p.x + p.y` | Runs, prints `7`. |
| Non-recursive enum + payload | `enum E { A(i32), B }`, `E::A(1)`, match | Runs, prints `1`. |
| Recursive enum (via `Box`) | `enum L { Cons(i32, Box<L>), Nil }`, construct + match | `error: codegen: enum 'L' contains itself by value (recursive enums are not supported in B0a); use an index instead of nesting the type directly at v_rec5.fer:2:1` |
| `Vec<Enum>` | `Vec<C>`, `C::R` | `error: codegen: type 'Vec<C>' is not supported in codegen v0.1 (Phase 7 supports 'Vec<i32>', 'Vec<bool>' and 'Vec<String>' only) at v_vecenum.fer:2:1` |
| `Vec<Struct>` | `Vec<P>`, `P { x: 1 }` | Same "not supported" error at `v_vecstruct.fer:2:1`. |
| Struct `Result` payload | `fn f() -> Result<S, String>` | `error: codegen: type 'S' cannot be an 'Result' payload in codegen v0.1; payloads must be i32/bool/String/Box/Vec/slice/&T, a user enum, or a nested Option/Result at v_resstruct.fer:2:1` |
| `Vec<Vec<i32>>` | `vec![vec![1]]` | `error: codegen: type 'Vec<Vec<int>>' is not supported in codegen v0.1 … at v_vecvec.fer:1:1` |
| `Vec<u8>` | `Vec<u8>`, `push(65)`, `len()` | Runs, prints `1`. |
| `HashMap<String, i32>` | `new` + `insert("a", 42)` + `len()` | Runs, prints `1`. |
| String `+` / `format!` / `fs::write` | `String::from("a") + "b"`, `format!("x={}", 42)`, `std::fs::write("/tmp/gapverify/out.txt", s)` | Runs, prints `x=42`, `2`; `out.txt` contains `ab` (2 bytes). |

---

## 3. Interface contract table

Conventions used by every row: an **arena** is the parallel
`Vec<i32>` / `Vec<String>` tables defined in §2.0; an **error
channel** is the embedded `ok: bool, err_message: String,
err_file: String, err_line: i32, err_col: i32` fields (empty
`err_message` + `ok == true` = success); a **node index** is an
`i32` into an arena; `-1` means absent. `CompileError` is the only
error *type* (§2.4); the result structs are the only error
*channels*. No stage returns `Result<…, CompileError>` (see §2.27.10).

| # | Interface | Exact shape (clean rebuild) | Producer → Consumer | Matches `STRUCTURE.md`? |
|---|---|---|---|---|
| 1 | `Span` | `struct Span { file: String, line: i32, col: i32 }` (`common_span.fer`). 1-based, token/node start, bytes not scalars. | Every stage | Yes, exactly. |
| 2 | `CompileError` | `struct CompileError { message: String, span: Span, stage: String }` (`common_diag.fer`). Rendered `error: <message> at <file>:<line>:<col>`; `stage` recorded, not printed. Stages: `"lex"`, `"parse"`, `"expand"`, `"typecheck"`, `"borrowck"`, `"lower"`, `"codegen"`, `"load"`, `"driver"`. | Every stage → driver | Yes, exactly. |
| 3 | `LexResult` | `struct LexResult { file: String, kinds: Vec<i32>, texts: Vec<String>, chars: Vec<i32>, lines: Vec<i32>, cols: Vec<i32>, ok: bool, err_message: String, err_line: i32, err_col: i32 }` (`lexer_lexer.fer`). Token *i* = `(kinds[i], texts[i], chars[i], lines[i], cols[i])`; last token is `Eof`. `lex_token_at(r, i) -> Token` reconstructs one `Token`. | `lex(src, file)` → parser, driver (`--dump-tokens`) | **No.** Spec said `Result<Vec<Token>, CompileError>`. |
| 4 | `ParseResult` | `struct ParseResult { file: String, ok: bool, err_message: String, err_line: i32, err_col: i32, roots: Vec<i32>, nodes: Vec<i32>, children: Vec<i32>, strs: Vec<String> }` (`ast_ast.fer`). `nodes` stride 12; `roots` = top-level item node indices. | `parse_source` / `parse_tokens` → loader, printer, typechecker (via `Program`) | **No.** Spec said `Program` (enum AST). |
| 5 | `Program` | `struct Program { ok, err_message, err_file, err_line, err_col, roots, nodes, children, strs, files: Vec<String>, file_modules: Vec<String>, node_files: Vec<i32>, vis_names: Vec<String>, vis_modules: Vec<String>, vis_public: Vec<i32> }` (`modules_loader.fer`). The merged AST: one arena for all files; `node_files[i]` = file index of node `i`; visibility as three parallel `Vec`s. `Item::Mod` never survives; `program_to_parse_result` converts back for the printer. | `loader_load_program(root)` → expand, typecheck, borrowck, lower, driver (`--dump-ast` uses the expanded program) | **No.** Spec said `Program { items: Vec<Item>, visibility: Vec<ItemVis> }`. |
| 6 | `Program` (expanded) | Same struct as row 5, after `expand_program(&Program) -> Program`. No `Impl`/`Trait` items, no method-call expressions; methods are free fns `__method_<mangled-type>_<name>` (receiver first). Idempotent. Errors in the embedded channel. | `expand_program` → typecheck (internal), borrowck, driver (`--dump-ast`) | Behaviour yes; type no (`Result` → `Program`). |
| 7 | `ProgramInfo` | `struct ProgramInfo { ok, err_message, err_file, err_line, err_col, tys: Vec<i32>, tych: Vec<i32>, ss: Vec<String>, ch: Vec<i32>, defs: Vec<i32>, vartypes: Vec<i32> }` (`types_typecheck.fer`). `tys` stride 6 (see `types_ty.fer`); `defs` stride 8 (`TC_DEF_FN/STRUCT/ENUM/CONST`); `vartypes` stride 4, keyed by (function, name, depth) + declaration ordinal. Access only via `tc_info_*` functions. | `typecheck_check_with_info(&Program) -> ProgramInfo` → borrowck, lower | **No.** Spec said `Vec<(String, FnSigInfo)>` etc. |
| 8 | `BorrowckResult` | `struct BorrowckResult { ok: bool, err_message: String, err_file: String, err_line: i32, err_col: i32 }` (`borrowck_borrowck.fer`). No payload — pure check. | `borrowck_check(&Program, &ProgramInfo) -> BorrowckResult` → driver | Type no (`Result<(), _>` → struct); semantics yes. |
| 9 | `IrProgram` | `struct IrProgram { fn_names: Vec<String>, fn_meta: Vec<i32>, fnch: Vec<i32>, fn_strs: Vec<String>, ins: Vec<i32>, ich: Vec<i32>, call_names: Vec<String>, irt: Vec<i32>, irch: Vec<i32>, iss: Vec<String>, strs: Vec<String> }` (`ir_ir.fer`). `ins` stride 8 (`IR_*` kinds); `fn_meta` stride 9; `irt` stride 6; string literals in `strs`. Temps/labels are `i32` by convention. | `ir_lower` → `ir_optimise` → `codegen_emit`; `--dump-ir` renders via `ir_instr_to_string` | **No.** Spec said `IrFn { name, params: Vec<(String, IrTy)>, … }` structs + `StrLit`. |
| 10 | `IrLowerResult` | `struct IrLowerResult { ok, err_message, err_file, err_line, err_col, prog: IrProgram }` (`ir_lower.fer`). | `ir_lower(&Program, &ProgramInfo) -> IrLowerResult` → optimiser, driver | **No.** Spec said `Result<IrProgram, CompileError>`. |
| 11 | `IrProgram` (optimised) | Same struct as row 9, after `ir_optimise(&IrProgram) -> IrProgram` (constant folding only; never folds div/mod by zero). | `ir_optimise` → `codegen_emit` | Yes (signature matches spec). |
| 12 | `CodegenResult` | `struct CodegenResult { ok, err_message, err_file, err_line, err_col, bytes: Vec<i32> }` (`codegen_codegen.fer`). `bytes` = complete ELF64 file image, each `i32` 0–255. | `codegen_emit(&IrProgram) -> CodegenResult` → driver | **No.** Spec said `Result<Vec<i32>, CompileError>`. |
| 13 | ELF file image | `Vec<i32>` bytes: ELF header (64) + one program header (56), base `0x400000`, `.text` at file offset `0x80`, one `PT_LOAD` (`R+W+X`) holding `.text` then `.rodata`, entry `_start`. Produced by `elf_write(text, rodata) -> Vec<i32>` (no `Result`, no entry param). Written by the driver with `std::fs::write_bytes(path, Vec<u8>)` + `std::fs::set_executable(path)`. | `codegen_emit` → driver → disk | Layout yes; `elf_write` signature no. |
| 14 | `exhaust_check` | `String`: `""` = exhaustive, else the missing-case message. `exhaust_missing(...) -> Vec<String>` (missing variant names / `None` / `true` / `false` / `_`). | `types_exhaust.fer` → typechecker | `exhaust_missing` yes; `exhaust_check` returns `String`, not `Result`. |
| 15 | Driver CLI | `driver_run(args: Vec<String>) -> i32`. Exit codes: `0` success, `1` compile error (exactly one located error line), `2` usage error. `check` success: `ok: parsed N items, typechecked ok, borrowchecked ok`. `build` success: `built <output>`. `--stop-after-<stage>`: `ok: stopped after <stage>`. Errors on **stdout** (not stderr — §2.2b). `run` does not execute (§2.2c). | `main()` → OS | Mostly yes, with the §2.2 deviations. |
| 16 | `HashMap<String, V>` (language-level) | Builtin (B0c): heap header box `[tag:8][buckets][keys][vals][next][live][len][cap]`, offsets 8/16/24/32/40/48/56, init cap 16, grow at 3/4 load. FNV-1a hash (Rust lowerer) vs **djb2** (Ferra lowerer — §5). Keys `String`; values integer/`bool`/`String`. Iteration order = insertion order. | User programs (incl. compiler's own tests) | Spec §1.4 did not include it (it specified `StrMap` instead — §2.5). |

Pipeline (driver order, §2.2):

```
source file(s) --loader_load_program--> Program --expand_program--> Program
  --typecheck_check_with_info--> ProgramInfo --borrowck_check--> (ok)
  --ir_lower--> IrLowerResult --ir_optimise--> IrProgram
  --codegen_emit--> CodegenResult --driver--> executable file
```

First error wins, no recovery, no multi-error reporting. The driver
is the only stage that knows about files on disk (input path, output
path, `--output`), process exit codes, and (not) running the program.
`loader.fer` is the only other file that touches the filesystem for
input (`std::fs::read_to_string`).

---

## 4. Build order (B0–B10, per `STRUCTURE.md` §5)

Numbering is `STRUCTURE.md` §5 (B0–B10). WARNING — naming
collision: the implementation history used B1–B9 differently
(B1 = lexer, B2 = parser, B3 = loader/expand, B4 = typecheck,
B5 = borrowck, B6 = IR, B7 = codegen, B8 = driver/stage-1,
B9 = performance/stage-2). Step reports must say which numbering
they use; this plan uses `STRUCTURE.md` §5 numbering throughout,
and maps each step to the existing test driver + its recorded
pass count (from `STAGE1.md`).

Method for every step: (1) copy the listed file(s) verbatim from
`ferra-src/` into `ferra-src-clean/`; (2) `diff` the copy against
the original (must be empty, except a step's explicitly listed
adaptations); (3) run the step's tests with the **Rust compiler**
(`cargo run -q -- run ferra-src-clean/test_<step>.fer` from the
repo root); (4) once clean-stage1 exists (after B8), re-run the
same tests under clean-stage1 where the step says so; (5) record
pass/fail counts in the step notes. A step is done only when its
"Done when" column holds. No step adds a language feature; no step
rewrites a later stage's interface; no step depends on the asm
backend, `cargo test`, or Rust-specific tooling (Rust `cargo test`
is an oracle, not a dependency).

| Step | Build (copy verbatim) | Test in isolation (existing drivers — reused, not rewritten) | Done when |
|---|---|---|---|
| **B0** — Scaffolding | `main.fer`, `driver.fer` (help/version/usage-errors only at first — pipeline calls stubbed to "not implemented" errors ONLY if the full driver cannot be copied yet; preferred: copy the full driver, since it already exists), `common_span.fer`, `common_diag.fer`. Do NOT create `common_collections.fer` / `common_strbuf.fer` (§2.5/§2.6). | `test_driver.fer` help/version/usage cases only (run the full driver later, B8). `diag_render` cases: renders `error: … at f.fer:3:12` exactly. | `clean-stage1 --help`, `--version` (must print `ferra 1.0.0`), and usage errors behave exactly like the Rust binary; `diag_render` output byte-identical to the Rust error format. |
| **B1** — Lexer | `lexer_token.fer`, `lexer_lexer.fer`; wire `--dump-tokens` in the driver (already present in the copied driver — verify, do not re-add). | `test_lexer.fer` — **13/13** (recorded B1). Covers: basic tokens, numbers (`5u64`, `2.0f32`), strings/escapes, comments, all two-char operators, error cases (unterminated string/comment, invalid escape, unexpected char — each a `check`-must-fail case with the expected substring). | `--dump-tokens` on every `tests/*.fer` and `examples/*.fer` produces the token stream the Rust lexer produces (compare against the checked-in golden / `test_lexer.fer` dump format). |
| **B2** — AST + printer | `ast_ast.fer`, `ast_print.fer`; wire `--dump-ast` in the driver (already present — verify). | `test_parser.fer` AST-print cases + `oracle_dump_ast.py` / `oracle_dump_ast_b3.py` structural comparison. (Note: `STRUCTURE.md` §5 B2 expects a hand-built-AST unit test; the arena representation makes hand-building an AST a parser exercise — use `test_parser.fer` round-trips instead, and record the substitution.) | `--dump-ast` on `tests/fib.fer`, `tests/structs.fer`, `tests/generics.fer` structurally identical to the Rust dump (ordered double-quoted strings; byte-identical is impossible by design — hand-written printer vs Rust `Debug`). |
| **B3** — Parser | `parser_parser.fer`. | `test_parser.fer` — **32/32** (recorded B2 in implementation numbering). Covers: `parser_fib` round-trip (parse `fib.fer`, dump AST, compare golden), precedence (`1 + 2 * 3`, `a && b \|\| c`, casts, `?`, ranges, struct literals, tuple field `.0`), items (`struct`/`enum`/`const`/`mod`/`impl`/`trait`), error cases (missing `;`, missing `}`, inline `mod` body — each must fail with a located error). | Parser accepts every program in SPEC.md §§3/6 and every `tests/` + `examples/` fixture, and rejects every broken program with a `file:line:col` error (never a panic). |
| **B4** — Loader + expand | `modules_loader.fer`, `expand_expand.fer`. | `test_loader_expand.fer` — **43/43** (recorded B3). Covers: multi-file program (`pub` visible, private rejected, missing module names the path, circular chain names the files, module loaded once, nested module resolves relative to its own file — mirroring `src/modules.rs` tests); expand (method → free function + call rewrite, duplicate method name rejected, trait impl rejected, trait dropped, struct impl rejected). Fixture dirs: `ferra-src/loader_cases/` (referenced by path from repo root). | `examples/wc.fer` and a multi-file fixture load to the same merged `Program` the Rust loader produces (same item count, same visibility). The `AST_EXPR_CAST` remap fix (§2.13) is present — verified by the `castmod` regression case in `test_driver.fer` (B8). |
| **B5** — Typecheck + exhaust | `types_ty.fer`, `types_typecheck.fer`, `types_exhaust.fer`. | `test_typecheck.fer` — **60/60** (recorded B4). Plus all of `tests/type_errors/` (3 files: `assign_immutable.fer`, `mismatch.fer`, `unknown_var.fer` — each must fail `check` with its error) + positive fixtures (`fib`, `fizzbuzz`, `structs.fer`); exhaust cases (missing `None`, missing `false`, `i32` without `_`, `Some(0)` does not cover `Some`); `tests/generics.fer` (arithmetic on `T` rejected, uninferable `T` rejected); `tests/hashmap.fer` typing. | `ferra check` passes every positive fixture and fails every `tests/type_errors/` fixture with the Rust compiler's error (same message; same location — note the clean compiler reports the REAL column, e.g. mismatch `2:5`, where Rust reports column 1: that difference is intended, §2.2). `ProgramInfo` for `fib.fer` matches the Rust `ProgramInfo` field for field (compared via the debug dump in `test_typecheck.fer`). |
| **B6** — Borrowck | `borrowck_liveness.fer`, `borrowck_borrowck.fer`. | `test_borrowck.fer` — **50/50** (recorded B5). Plus all of `tests/ownership_errors/` (21 files — each must fail `check` with its error) + `tests/ownership.fer` and every heap fixture (must pass). | `ferra check` passes every positive fixture and fails every `tests/ownership_errors/` fixture with the Rust compiler's error; no positive fixture regresses. The ordinal var lookup (§2.15/§2.17) is present. |
| **B7** — IR + opt | `ir_ir.fer`, `ir_lower.fer`, `ir_opt.fer`; wire `--dump-ir` in the driver (already present — verify). | `test_ir.fer` — **20 passed + 1 documented hashmap difference** (recorded B6). Golden `--dump-ir` for `fib`, `fizzbuzz`, `hello`, a `Vec` program, an `Option`/`Result` + `?` program; `opt_const_fold` (`1 + 2 * 3` folds to `7`; `1 / 0` is NOT folded); lowering rejections (float, tuple, struct literal, `Vec<Vec<_>>` — each fails with a clear error, never a miscompile). Fixtures: `ferra-src/ir_oracle/`. | `--dump-ir` on the fixtures matches golden files byte-for-byte **except the one documented HashMap difference** (djb2 vs FNV-1a, §5 — the diff must be exactly that difference and nothing else). Constant folding matches `tests/const_fold.fer`. |
| **B8** — Codegen + driver completion | `codegen_x86.fer`, `codegen_elf.fer`, `codegen_runtime.fer`, `codegen_codegen.fer`; full `driver.fer` (already copied in B0 — now exercised end-to-end: `build`/`run`/`check`, `--output`, `--` forwarding, exit codes, panic exit 101). | `test_codegen.fer` — **16/16 output match** (recorded B7) + `check_clean_codegen_outputs.sh` (adapted from `ferra-src/check_codegen_outputs.sh`; builds each fixture with Rust `ferra` and with the clean compiler, runs both with an empty `PATH`, diffs stdout/stderr/exit code). `test_codegen_smoke.fer` (encoder golden: `mov $42, %rax; ret` → bytes `[72, 184, 42, 0, 0, 0, 0, 0, 0, 0, 195]`; ELF header fields). `test_driver.fer` — **56/56** (recorded B8) + `check_clean_driver_outputs.sh` (adapted; **22 matched, 0 mismatched** in the incremental lineage). End-to-end fixtures: `hello` → `hello, ferra`, `fib(10)` → `55`, `fizzbuzz` → 1..100, heap fixtures (`heap_string`, `heap_box`, `heap_array`, `heap_vec`, `heap_slice`), `impl_methods`, `generics`, `unsafe_block`, `wc` → `4 13 75` vs system `wc`. | Every e2e fixture produces byte-identical output under the clean-built compiler; binaries are valid ELF64 (`readelf -h` / `file`); no `as`/`ld`/libc involved (build + run with empty `PATH`). `ferra build/run/check` behave like the Rust binary on every fixture including exit codes; the compiler itself never exits 101 on any input (101 is reserved for the compiled program's panic). **Then build clean-stage1** (`cargo run -q -- build ferra-src-clean/main.fer --output ferra-src-clean/clean-stage1`) and re-run `test_driver.fer` under it: **56/56**. |
| **B9** — Stage-2 self-compile + determinism | Build `clean-stage2` with `clean-stage1`; build `clean-stage3` with `clean-stage2`; byte-compare. | Full fixture suite compiled by clean-stage2; `test_driver.fer` built by clean-stage2 and run (**56/56**); `check_clean_driver_outputs.sh` §6 (stage-1 test-driver build+run — allow ~15 min; stage-2 build of `main.fer` ~15–20 s with the freelist, ~87 s without it in stage-1). | `clean-stage2` and `clean-stage3` are **byte-identical** (`cmp` exit 0; incremental lineage: 1,823,882 bytes). (clean-stage1 vs clean-stage2 are NOT expected identical — different builders, Rust vs Ferra codegen; incremental lineage differs by 15 bytes at the ELF program-header `p_filesz`.) `clean-stage2` reports `ferra 1.0.0`. Fib binary built by clean-stage1 and by clean-stage2 are byte-identical. `clean-stage3` is removed after the check. |
| **B10** — Self-host check (full loop) | Re-run the whole suite through clean-stage2: all `test_*.fer` drivers + both `check_clean_*.sh` harnesses + fixtures. | Same inventory as B1–B8, compiled by clean-stage2. | Stage-1 and stage-2 binaries produce byte-identical output on every fixture (or, if paths differ, identical stdout/exit codes); the loop is repeatable from a clean checkout (delete `clean-stage1/2/3` + `clean_out/` + `clean_codegen_out/`, rebuild, same results). |

### Test inventory (minimum, reused as-is)

- `test_lexer.fer` 13 cases · `test_parser.fer` 32 · `test_loader_expand.fer` 43 ·
  `test_typecheck.fer` 60 · `test_borrowck.fer` 50 · `test_ir.fer` 20 + 1
  documented diff · `test_codegen.fer` 16 output matches ·
  `test_driver.fer` 56 cases · `test_codegen_smoke.fer` (encoder + ELF goldens).
- Shell harnesses: `check_clean_driver_outputs.sh` (22 matched / 0 mismatched),
  `check_clean_codegen_outputs.sh` (16 fixtures, empty-`PATH` execution).
- Fixtures reused by path (not copied): `examples/hello.fer`,
  `examples/wc.fer`, `tests/fib.fer`, `tests/fizzbuzz.fer`,
  `tests/heap_*.fer`, `tests/impl_methods.fer`, `tests/generics.fer`,
  `tests/generic_structs.fer`, `tests/struct_values.fer`,
  `tests/user_enums.fer`, `tests/tuples.fer`, `tests/hashmap.fer`,
  `tests/string_build.fer`, `tests/string_methods.fer`,
  `tests/const_fold.fer`, `tests/unsafe_block.fer`, `tests/assign.fer`,
  `tests/structs.fer`, `tests/ownership.fer`, `tests/fs_write.fer`,
  `tests/vec_self_methods.fer`, `tests/codegen_error_loc.fer`,
  `tests/type_errors/` (3 files), `tests/ownership_errors/` (21 files).
- Harness preconditions (from `STAGE1.md`, still true): run from the
  repo root (drivers use relative paths — run elsewhere, `test_driver.fer`
  reports 15 passed / 41 failed as a working-directory artifact, not a
  compiler bug); `cargo` on `PATH` (the driver harness §2 uses
  `cargo run`; without it the Rust side of a comparison is silently
  empty and fails).

---

## 5. Known risks

### 5.1 RSS ~2.05 GB (open, not a correctness gate)

- Measured (B9, `STAGE1.md`): the full test-driver `check` peaks at
  **~2,041–2,050 MB RSS** under stage-2, even after the freelist fix.
  The live data really is ~500k small strings held simultaneously
  (parsed ASTs, type tables, per-occurrence token texts), one 4 KiB
  page each in the page-rounded allocator layout.
- The freelist (B9 Fix 2, §2.24) removed the syscall churn but not the
  resident set. Halving RSS needs sub-page packing (slab/arena:
  several small strings per page, `ferra_free` a no-op for arena
  blocks — the compiler is short-lived, leaking freed arena blocks
  until exit is acceptable) and/or parser interning of token texts.
  Either is a bigger design change with its own validation cycle —
  **out of scope for B0–B10**. The machine has 8 GB RAM and the wall
  budget passes with wide margin, so the clean rebuild accepts the RSS.
- Gate for the clean rebuild: measure peak RSS (`/usr/bin/time -v` or
  the B9 `/tmp/timeit.py` method: wall/user/sys/maxrss) at B8
  (test-driver `check` under clean-stage1) and B9 (under
  clean-stage2). **Accept if < 5 min wall and < 4 GB RSS.**
  Investigate (do not silently accept) if RSS exceeds ~3 GB or wall
  exceeds ~5 min — that indicates a copy regression (e.g. the B9
  `format!`-copy removal lost, §5.2), not the known baseline.

### 5.2 Performance wall — the B9 `format!`-copy removal (must survive the copy)

- Root cause (B9): per-candidate `format!` copies in linear-scan
  lookups (e.g. `ty_ss_intern` scanning the whole string table
  copying each candidate). Each copy is a heap allocation, the
  runtime allocator mmaps per allocation, so a linear scan cost a
  syscall pair per candidate. Symptom pre-fix: stage-1 `check` 9 s
  for 53 items, 68 s for 210 items, full 1,089-item test driver did
  not finish (17 min 10 s CPU, ~95% sys time); quadratic scaling.
- Fix (Ferra side): 33 `let cand = format!` comparison sites across
  `types_ty.fer`, `types_typecheck.fer`, `types_exhaust.fer`,
  `borrowck_liveness.fer`, `modules_loader.fer`, `expand_expand.fer`,
  `ir_ir.fer`, `ir_lower.fer`, `codegen_x86.fer`,
  `codegen_codegen.fer` now compare the table entry directly
  (`ss[i] == s`). Post-fix: `test_lexer.fer` check 9.2 s → 1.78 s;
  full test-driver `check` 35.67 s wall (4.98 user, 30.59 sys, RSS
  2,041 MB); scaling linear (N=400 trivial fns: 1.04 s).
- **Clean-rebuild risk:** a verbatim copy preserves the fix
  automatically; any "cleanup" that reintroduces a `format!` inside
  a scan loop reintroduces the wall. Grep gate (§6): after copying,
  `grep -rn "let cand = format!" ferra-src-clean/*.fer` must return
  nothing. Timing gates: B5 `test_typecheck.fer` check and B8
  test-driver `check` must be within ~2× of the incremental
  lineage's times (35 s wall for the full driver under stage-1);
  a >3× slowdown means the fix was lost — stop and diff.

### 5.3 The 4 B9 bugs (all fixed in `ferra-src/`; the clean copy must contain all four)

1. **Borrow checker shadow false positive** (pre-existing, not
   caused by the performance fix). `tc_info_var_ty` keys by
   (function, name, depth), first match wins; two `let el` at the
   same depth in different branches (`String el` vs `i32 el`)
   resolved to the wrong type → spurious `use of moved value 'el'`.
   Fix: `tc_info_var_ty_by_ordinal` (`types_typecheck.fer`) +
   `bc_declare_unbound` uses the declaration ordinal first
   (`borrowck_liveness.fer`). Verify by grep (§6).
2. **`set_executable` arity** (B7 porting bug). Lowerer grouped it
   with 2-arg `write`/`write_bytes`; Rust has a separate 1-arg arm.
   Fix: separate arm in `ir_lower.fer` (~line 4945). Verify by grep.
3. **Missing reborrow arm + missing expected-type plumbing in plain
   calls.** `&mut *nd` in a call argument failed with `only variables
   can be borrowed in codegen v0.1`; plain-call args were lowered
   without the parameter type as expected, so `&mut v` to a
   `&mut Vec<i32>` parameter failed. Fix: Deref arm in `ir_lower_ref`
   + `ir_fn_param_ty` accessor + plain-call arg loop lowers each arg
   with its parameter type (generic calls deliberately unchanged).
   Verify by grep for `ir_fn_param_ty`.
4. **`write_bytes` arity (silent data loss).** Lowerer called
   `ir_call_runtime_2("ferra_write_bytes", path, vec)` but the helper
   takes 3 args `(path, data, len)` — stage-1-built programs wrote
   0-byte files while reporting `Ok` (this is how the pre-fix
   stage-1 test-driver build overwrote `driver_out/` with empty
   binaries). Fix: split `write_bytes` out; extract data pointer +
   length (`IR_VECDATA`/`IR_VECLEN` for `Vec<u8>`,
   `IR_SLICEDATA`/`IR_SLICELEN` for `&[u8]`); `ir_call_runtime_3`.
   Verify by grep for `ir_call_runtime_3` near `ferra_write_bytes`,
   and by the B8 check that `clean_out/` binaries are non-empty
   (3.3–5.5 KB in the incremental lineage) — **a 0-byte binary in
   `clean_out/` is a stop-the-line failure, not a flaky test.**

Plus the **B8 loader bug** (§2.13): `loader_remap` dropped cast
target types in submodules (`AST_EXPR_CAST` missing from the `b`
list). One-line fix, regression fixture `driver_cases/castmod/`.
Verify by grep.

### 5.4 HashMap: djb2 (Ferra lowerer) vs FNV-1a (Rust lowerer)

- Same box layout and API, different emitted code (documented in
  `ir_lower.fer` header, lines ~49–62 and ~6257):
  (a) hash is **djb2** (`h = 5381`, `ir_map_hash`, ir_lower.fer:6306–6310),
  not FNV-1a — the FNV offset basis (-3750763034362895579) and prime
  (1099511628211) are `i64` and do not fit this IR's `i32` `Const`;
  (b) bucket index is `h % cap` with a negativity fixup, not
  `h & (cap - 1)`; (c) `find` uses a -1 empty sentinel and returns
  the entry index directly, while Rust uses 1-based indices with
  0 = empty, a `live` tombstone vector, and a (found, idx) pair.
- Consequences: `tests/hashmap.fer` does NOT match `--dump-ir`
  between the Rust and Ferra lowerers — this is the **one documented
  difference** in `test_ir.fer` (B7: 20 passed + 1 documented
  difference). Observable behaviour is identical (same layout, same
  API, `tests/hashmap.fer` inserts 1000 entries, forces growth
  16 → 2048 buckets, lookups/overwrites/removes/re-inserts all pass).
  Stage-2 vs stage-3 byte-identity still holds (both sides use djb2).
- **Do NOT "fix" this by switching the Ferra lowerer to FNV-1a**
  during the clean rebuild: it needs `i64` constants (a B0
  follow-up, listed in `STAGE1.md`), and changing the hash changes
  every `--dump-ir` golden and risks the determinism gate. If a
  future B0 lands `i64` consts, the switch is a separate, explicitly
  scheduled change with its own re-validation (fixtures + test
  driver 56/56 + stage-2/stage-3 byte-identity).

### 5.5 Naming collisions in the flat namespace

- **Verified 2026-12-09: zero collisions today.** `grep -h '^pub
  (fn|struct|enum) ' ferra-src/*.fer` (excluding test drivers),
  name-extracted, `sort | uniq -d` → empty. Same for `pub const`
  names → empty. The prefix discipline works: `AST_*`, `TY_*`,
  `TC_*`, `BC_*`, `IR_*`, `X86_*`, `EXPAND_*`, `IR_MAP_*` constants;
  `lex_*`, `parse_*`, `ast_*`, `expand_*`, `loader_*`,
  `program_*`, `ty_*`, `tc_*` / `tc_info_*`, `exhaust_*`, `bc_*`,
  `borrowck_*`, `ir_*`, `ir_opt_*`, `x86_*`, `elf_*`, `runtime_*`,
  `codegen_*`, `driver_*`, `diag_*`, `span_*` functions.
- Risks in the clean rebuild:
  1. **New names.** Any new helper added during the rebuild (none is
     planned in B0–B10) must carry its file's prefix; a bare name
     like `new`, `push`, `find`, `to_string`, `check` will collide
     or shadow. Gate: after every step, re-run the `uniq -d` check
     over `ferra-src-clean/*.fer` (§6).
  2. **Generated names.** Method desugaring produces
     `__method_<mangled-type>_<name>`; generic instantiation produces
     `__mono_<name>_<mangled-type>`. A user `fn` colliding with a
     generated name is rejected by the typechecker (same function
     table) — keep that behaviour; do not rename generated names.
  3. **Method names globally unique** across all `impl` blocks
     (v1.0 rule, G-32): prefix method names by type. Applies to the
     compiler's own `impl` usage — the compiler source uses free
     functions, not methods on its own types, so this bites only if
     someone adds an `impl` block.
  4. **`mod` name = file name.** A file named `x.fer` in the clean
     directory shadows nothing, but a `mod x;` line in two different
     files is fine (same file loaded once); a *different* file with
     the same stem in a subdirectory would be unreachable — do not
     create subdirectories with compiler sources.
  5. **Test-driver names.** The 9 test drivers share the flat
     namespace only when compiled together — they are never compiled
     together (each is a separate `main`). Their helper names
     (`expect_ok`, `check_fixture`, …) need not be unique across
     drivers, but a helper added to one driver must not be assumed
     present in another.

### 5.6 Other risks

- **Freelist asymmetry (§2.24).** The Rust compiler has no freelist;
  clean-stage1 (built by Rust) has the old allocator, clean-stage2+
  has the freelist. Timings therefore differ by stage in a known way
  (stage-2 `check` of the test driver 35.53 s → 10.59 s; stage-2
  building `main.fer` 87.33 s → 19.54 s, incremental lineage). Do not
  mistake the stage-1 slowness for a clean-rebuild regression.
  The B0 follow-up (freelist mirror in `src/elf.rs`, `STAGE1.md`)
  is NOT part of this rebuild — `src/*.rs` is frozen.
- **Determinism.** `HashMap` iteration is insertion-ordered (B0c),
  which is what makes stage-2/stage-3 byte-identity possible. No
  clean-rebuild code may iterate a map in bucket order or depend on
  hash order for any output-affecting emission. If a step introduces
  nondeterminism (timestamps, paths, unordered iteration), B9 fails
  — and the failure mode is a silent binary difference, so always
  `cmp` stage-2 vs stage-3, never eyeball it.
- **Recursion depth (G-33).** Compiled programs segfault past
  ~50k–75k frames (8 MB stack, no diagnostic). The compiler's own
  recursion (recursive-descent parser, recursive type/borrow passes)
  is shallow per construct, not per input size (200-deep nesting and
  5,000-term expressions check fine) — but a pathological `.fer`
  input (10,000-deep nesting) could segfault clean-stage1. No fix
  in scope; if it bites, the fix is a nesting-depth limit with a
  clean error (B1 follow-up), not a rebuild redesign.
- **`Vec` push on a struct field (BUG-4) and `&mut` reborrow (BUG-3),
  string-field copies (BUG-2).** See §2.0 rule 3. These are
  landmines for any agent that "tidies" the arena code into
  structs-with-`Vec`-fields or drops a `&mut *` reborrow. The
  checklist (§6) requires the discipline to be re-read before any
  file is touched.
- **`i32` IR constants.** Folded constants outside the `i32` range
  are out of scope (`ir_lower.fer` header). Do not widen to `i64`
  during the rebuild — that is the B0 follow-up tied to the
  FNV-1a switch (§5.4).
- **Non-ASCII string literals.** `IrProgram.strs` stores literals as
  Ferra `String`s; non-ASCII literal bytes are outside the fixtures'
  scope (`ir_lower.fer` header). Do not add non-ASCII fixtures
  without a plan.
- **Harness footguns (from `STAGE1.md`, still true).** Run harnesses
  from the repo root; `cargo` must be on `PATH` (else the Rust side
  of a comparison is silently empty and fails); the driver harness
  §6 (stage-1 test-driver build+run) takes ~15 min total — budget
  for it, do not kill it early and call it a pass. `stage3-ferra`
  (incremental) was removed after its check; likewise remove
  `clean-stage3` after the B9 check.

---

## 6. Checklist (implementation agents tick off file by file)

Copy this section into the step notes and tick each box with the
date + evidence (command + result). A step is not done until every
box in its rows is ticked.

### 6.0 Pre-flight (once, before B0)

- [x] Baseline re-verified: `cargo test` → 175/175; `./ferra-src/stage1-ferra --version` → `ferra 1.0.0`; `./ferra-src/stage2-ferra --version` → `ferra 1.0.0`. (Wave 1, 2026-12-09: `cargo test` 175/175 verified at start and again at end of B0–B3; both stage binaries print `ferra 1.0.0`.)
- [ ] `ferra-src-clean/` exists; `ferra-src/`, `src/*.rs`, `ferra-logo-final.png` untouched (`git status` clean apart from `ferra-src-clean/`).
  - NOTE (Wave 1, 2026-12-09): box NOT ticked — `git status` was already not clean before Wave 1 started, for reasons unrelated to this wave: `M SPEC.md`, `M src/borrowck.rs`, `M src/codegen.rs`, `M src/elf.rs`, `M src/expand.rs`, `M src/ir.rs`, `M src/main.rs`, `M src/typecheck.rs`, plus untracked `BOOTSTRAP.md`, `ferra-src/`, `tests/codegen_error_loc.fer`, `tests/fs_write.fer`, `tests/generic_structs.fer`, `tests/hashmap.fer`, `tests/ir_fold_cases.fer`, `tests/string_build.fer`, `tests/string_methods.fer`, `tests/struct_values.fer`, `tests/tuples.fer`, `tests/user_enums.fer`, `tests/vec_self_methods.fer` (pre-existing B0 gap-fill/bootstrap work, uncommitted). Wave 1 itself wrote only under `ferra-src-clean/` (plus scratch in `/tmp`, removed) and this document; `ferra-src/`, `src/*.rs`, `ferra-logo-final.png` untouched by Wave 1.
- [x] This document (`REBUILD.md`) read in full by every implementation agent; §2.0 (arena representation) understood — agent can state in one sentence why `Result<Program, CompileError>` is not used.
  - One sentence (Wave 1, 2026-12-09): `Result<Program, CompileError>` is not used because codegen v0.1 rejects struct/enum payloads in `Result`/`Option` (verified: `Result<S, String>` errors), so every fallible stage returns a result struct with an embedded `ok`/`err_message`/`err_file`/`err_line`/`err_col` channel instead.

### 6.1 Per-file copy checklist (repeat for each of the 23 files, in B0–B10 order)

For file `<name>.fer` (step `<B_>`):

- [ ] Copied verbatim: `cp ferra-src/<name>.fer ferra-src-clean/<name>.fer`; `diff ferra-src/<name>.fer ferra-src-clean/<name>.fer` → empty (or the diff is listed here with a reason: ___).
- [ ] `mod` lines in the copy resolve inside `ferra-src-clean/` (every `mod foo;` has a `foo.fer` in the clean directory — if the dependency is not copied yet, that is expected at this step; record which `mod`s are still missing: ___).
- [ ] No new `pub` name introduced: `grep -h '^pub ' ferra-src-clean/*.fer | sed -E 's/pub (fn|struct|enum|const) ([A-Za-z_0-9]+).*/\2/' | sort | uniq -d` → empty.
- [ ] Step's test driver run from repo root with the Rust compiler → pass count recorded: ___ / ___ (expected §4).
- [ ] (From B8 on) Same test driver run under `clean-stage1` → pass count recorded: ___ / ___.
- [ ] No `let cand = format!` reintroduced: `grep -rn "let cand = format!" ferra-src-clean/*.fer` → empty.
- [ ] No `common_collections.fer` / `common_strbuf.fer` created: `ls ferra-src-clean/common_*` → only `common_span.fer`, `common_diag.fer`.

#### Wave 1 (2026-12-09) — B0–B3 per-file results

All 9 compiler files + 2 test drivers copied verbatim (`diff` empty for every file). Flat-namespace gate (`grep -h '^pub ' … | sed … | sort | uniq -d`) empty after each step; `grep -rn "let cand = format!"` empty after each step; `grep -rn "StrMap\|strmap"` empty; `ls ferra-src-clean/common_*` → only `common_span.fer`, `common_diag.fer`.

- [x] `main.fer` (B0): verbatim; only `mod driver;` + `fn main`.
- [x] `driver.fer` (B0): verbatim (503 lines). `mod` lines: 12 declared; 4 resolve in the clean dir at this step (`common_diag`, `lexer_token`, `lexer_lexer`, `ast_print`); 8 still missing, expected — `modules_loader`, `expand_expand`, `types_typecheck`, `borrowck_borrowck`, `ir_lower`, `ir_opt`, `ir_ir`, `codegen_codegen` (B4–B8). Full-driver `--help`/`--version` check therefore deferred to B8 (see §6.2 B0 note).
- [x] `common_span.fer` (B0): verbatim (31 lines); no `mod` lines.
- [x] `common_diag.fer` (B0): verbatim (35 lines); `mod common_span` resolves. Verified live: scratch program in `/tmp/diagtest` (removed after) printed `error: mismatched types at f.fer:3:12` — `diag_render` byte-exact.
- [x] `lexer_token.fer` (B1): verbatim (484 lines); `mod common_span` resolves. Test: `test_lexer.fer` 13/13.
- [x] `lexer_lexer.fer` (B1): verbatim (562 lines); `mod common_span`, `common_diag`, `lexer_token` resolve. Test: `test_lexer.fer` 13/13.
- [x] `ast_ast.fer` (B2): verbatim (709 lines); `mod common_span`, `common_diag`, `lexer_token`, `lexer_lexer` resolve. Test: AST-print round-trips inside `test_parser.fer` 32/32 (B3 run).
- [x] `ast_print.fer` (B2): verbatim (752 lines); all 5 `mod`s resolve. Test: same as above.
- [x] `parser_parser.fer` (B3): verbatim (2192 lines); all 5 `mod`s resolve. Test: `test_parser.fer` 32/32.
- [x] Test drivers copied verbatim: `test_lexer.fer` (1052 lines), `test_parser.fer` (598 lines); `diff` empty for both. Built test binaries (`ferra-src-clean/test_lexer`, `test_parser`) removed after the runs to keep the directory clean.

#### Wave 2 (2026-12-09) — B4–B6 per-file results

All 7 compiler files + 3 test drivers copied verbatim (`diff` empty for every file). Flat-namespace gate empty after each step; `grep -rn "let cand = format!"` empty after each step; `grep -rn "StrMap\|strmap"` empty; `ls ferra-src-clean/common_*` → only `common_span.fer`, `common_diag.fer`. `cargo test` 175/175 at start and end of Wave 2.

- [x] `modules_loader.fer` (B4): verbatim (740 lines). `AST_EXPR_CAST` remap fix present (lines 317, 329). `mod` lines resolve.
- [x] `expand_expand.fer` (B4): verbatim (905 lines). Test: `test_loader_expand.fer` 43/43.
- [x] `types_ty.fer` (B5): verbatim (1050 lines).
- [x] `types_typecheck.fer` (B5): verbatim (4513 lines). B9 bug-1 fix `tc_info_var_ty_by_ordinal` present (line 294).
- [x] `types_exhaust.fer` (B5): verbatim (414 lines). Test: `test_typecheck.fer` 60/60.
- [x] `borrowck_liveness.fer` (B6): verbatim (847 lines). Ordinal lookup used in `bc_declare_unbound` (line 314).
- [x] `borrowck_borrowck.fer` (B6): verbatim (3426 lines). Test: `test_borrowck.fer` 50/50.
- [x] Test drivers copied verbatim: `test_loader_expand.fer` (1175 lines), `test_typecheck.fer` (366 lines), `test_borrowck.fer` (204 lines); `diff` empty for all three. Built test binaries removed after the runs.

#### Wave 3 (2026-12-09) — B7–B8 per-file results

All 7 compiler files + 4 test drivers copied verbatim (`diff` empty for every file). Flat-namespace gate (`grep -h '^pub ' … | sed … | sort | uniq -d`) empty after each step; `ls ferra-src-clean/common_*` → only `common_span.fer`, `common_diag.fer`; `grep -rn "StrMap\|strmap"` empty. `cargo test` 175/175 at start and end of Wave 3.

- [x] `ir_ir.fer` (B7): verbatim (1351 lines). `ir_lower.fer` (B7): verbatim (7176 lines). `ir_opt.fer` (B7): verbatim (296 lines). Test: `test_ir.fer` **20 passed + 1 documented difference, 0 failed** (`cargo run -q -- run ferra-src-clean/test_ir.fer`, 9.9 s) — the one difference is the documented HashMap djb2-vs-FNV-1a shape (`DIFF-EXPECTED tests/hashmap.fer`), nothing else.
- [x] `codegen_x86.fer` (B8): verbatim (590 lines). `codegen_elf.fer` (B8): verbatim (118 lines). `codegen_runtime.fer` (B8): verbatim (1308 lines). `codegen_codegen.fer` (B8): verbatim (903 lines). Tests: `test_codegen_smoke.fer` **4/4** (encoder goldens + ELF header); `test_codegen.fer` **19 passed + 1 documented difference, 0 failed** (hashmap IR shape, same documented difference); `check_clean_codegen_outputs.sh` **16 matched, 0 mismatched** (empty-`PATH` execution, Rust-built vs Ferra-built binaries).
- [x] `test_driver.fer` (B8): verbatim (502 lines). Test: **56/56** under the Rust compiler (`cargo run -q -- run ferra-src-clean/test_driver.fer`, 1.9 s). First run was 50/56 only because `ferra-src/driver_out/` did not exist (the harness creates it, per `test_driver.fer` header line 31); after `mkdir -p ferra-src/driver_out`, 56/56. All `driver_out/` binaries non-empty (3521–5481 bytes, in the expected 3.3–5.5 KB range).
- [x] Test drivers copied verbatim: `test_ir.fer` (272 lines), `test_codegen_smoke.fer` (124 lines), `test_codegen.fer` (336 lines), `test_driver.fer` (502 lines); `diff` empty for all four. Built test binaries (`test_ir`, `test_codegen_smoke`, `test_codegen`, `test_driver`) removed after the runs.
- [x] Oracle + harnesses adapted (not verbatim — one documented deviation each): `ferra-src-clean/oracle_dump_ast.py` (one-line change: `ferra-src/test_parser.fer` → `ferra-src-clean/test_parser.fer`; `oracle_dump_ast_b3.py` copied unchanged), `check_clean_driver_outputs.sh` and `check_clean_codegen_outputs.sh` (adapted per §1.4, except OUT/FERRA_OUT stay `ferra-src/driver_out/` / `ferra-src/codegen_out/` because the verbatim drivers hard-code those paths — see the harness headers).
- [x] `clean-stage1` built: `cargo run -q -- build ferra-src-clean/main.fer --output ferra-src-clean/clean-stage1` (1.1 s), **1,823,710 bytes — byte-identical to incremental `ferra-src/stage1-ferra`** (`cmp` exit 0). `--version` → `ferra 1.0.0`.
- NOTE on the `let cand = format!` gate: `grep -rn "let cand = format!" ferra-src-clean/*.fer` returns exactly one hit — `ir_ir.fer:1248`, inside `ir_program_str_len`. That line is present identically in the original `ferra-src/ir_ir.fer:1248`, so the verbatim copy is correct; the gate as literally written in §6 ("must return nothing") is stricter than the incremental source. The site is inert: `ir_program_str_len` has no callers in either lineage (verified by grep), it is a dead helper used only by the `--dump-ir` printer path in principle, and it is NOT one of the B9 hot-path interning scans (those compare `ss[i] == s` directly in the copies, as in the original). Left as-is; do not "fix" it by rewriting — that would diverge from the verbatim source.
- NOTE on write paths: the verbatim `test_codegen.fer` hard-codes `ferra-src/codegen_out/` and the verbatim `test_driver.fer` hard-codes `ferra-src/driver_out/` (both untracked scratch dirs). The clean runs wrote there; both directories' binaries were verified byte-identical (sha256) to the incremental lineage's outputs by re-running the incremental drivers and diffing hashes — no evidence was lost or altered.

### 6.2 File-specific verification boxes

- [x] **B0** — `main.fer`: only `mod driver;` + `fn main`. `driver.fer`: `--help` / `--version` output matches Rust binary (diff the two outputs; `--version` must be exactly `ferra 1.0.0`).
  - NOTE (Wave 1, 2026-12-09): box NOT ticked — copies verbatim done; `main.fer` verified (`mod driver;` only); `diag_render` verified live (`error: mismatched types at f.fer:3:12`). The `--help`/`--version` diff is DEFERRED to B8: `driver.fer` declares 12 mods and 8 are not copied until B4–B8, so the full driver cannot run yet.
  - DONE (Wave 3, 2026-12-09): `clean-stage1 --version` → `ferra 1.0.0`, byte-identical to the Rust binary's `--version`. `--help` differs from the Rust binary ONLY in the documented §2.2 ways (no `--emit-asm`/`--emit-elf`/`--direct`, `run` does not execute, extra `--stop-after-*` flags, `--dump-tokens` listed) — the Ferra driver documents its own CLI, which differs from the Rust CLI by design; it cannot be byte-identical and was never expected to be in the incremental lineage either. `clean-stage1 --help` is byte-identical to incremental `ferra-src/stage1-ferra --help` (the binaries are byte-identical, `cmp` exit 0).
- [x] **B1** — `lexer_token.fer` / `lexer_lexer.fer`: `test_lexer.fer` 13/13. `--dump-tokens` on `tests/fib.fer` matches the Rust token lines (modulo the trailing `ok:` line, §2.2).
  - NOTE (Wave 1, 2026-12-09): box NOT ticked — `test_lexer.fer` **13/13** done (`cargo run -q -- run ferra-src-clean/test_lexer.fer`). The `--dump-tokens` diff is DEFERRED to B8: it needs the full driver.
  - DONE (Wave 3, 2026-12-09): `clean-stage1 check tests/fib.fer --dump-tokens` token lines are byte-identical to `cargo run -q -- run ferra-src-clean/test_lexer.fer -- tests/fib.fer` (clean-stage1 appends the trailing `ok: parsed 2 items, typechecked ok, borrowchecked ok` line, pipeline continues — as documented). Note: the Rust binary itself rejects `--dump-tokens` (`error: unknown flag: --dump-tokens`); the comparison target is the `test_lexer.fer` dump format, per the driver harness §2.
- [x] **B2** — `ast_ast.fer` / `ast_print.fer`: `--dump-ast` structurally identical on hello/fib (`oracle_dump_ast.py` passes).
  - NOTE (Wave 1, 2026-12-09): box NOT ticked — AST-print round-trips pass inside `test_parser.fer` 32/32 (hello/fib/fizzbuzz/wc/struct-values/user-enums/tuples/generic-structs/hashmap/string-build/generics/impl-methods/assign/ownership/heap-string). The `oracle_dump_ast.py` structural comparison is DEFERRED to B8: it needs the full driver (`--dump-ast`).
  - DONE (Wave 3, 2026-12-09): adapted oracle copied to `ferra-src-clean/oracle_dump_ast.py` (one-line change: `ferra-src/test_parser.fer` → `ferra-src-clean/test_parser.fer`; `oracle_dump_ast_b3.py` copied unchanged) — **15/15 fixtures structurally match** (hello, fib, fizzbuzz, wc, struct_values, user_enums, tuples, generic_structs, hashmap, string_build, generics, impl_methods, assign, ownership, heap_string). The driver harness §3 also passes `--dump-ast` for hello/fib under clean-stage1.
- [x] **B3** — `parser_parser.fer`: `test_parser.fer` 32/32. No parser panic on any `tests/` + `examples/` file.
  - Evidence (Wave 1, 2026-12-09): `test_parser.fer` **32/32** (`cargo run -q -- run ferra-src-clean/test_parser.fer`). Extra sweep with a scratch program (`/tmp/parsetest/parseall.fer`, copies of the clean B0–B3 files, removed after): the clean parser accepted **51/51** files — all 25 `tests/*.fer`, both `examples/*.fer`, all 3 `tests/type_errors/*.fer`, all 21 `tests/ownership_errors/*.fer` — 0 failures, 0 panics. Broken files rejected with located errors: `ferra-src/driver_cases/parse_error.fer:1:25 expected expression, found ';'` and `ferra-src/driver_cases/lex_error.fer:2:14 unterminated string` (matching STAGE1.md).
- [x] **B4** — `modules_loader.fer`: `grep -n "AST_EXPR_CAST" ferra-src-clean/modules_loader.fer` → present (lines ~317, ~329 in the original). `expand_expand.fer`: `test_loader_expand.fer` 43/43.
  - Evidence (Wave 2, 2026-12-09): `modules_loader.fer` (740 lines), `expand_expand.fer` (905 lines), `test_loader_expand.fer` (1175 lines) all copied verbatim (`diff` empty). `AST_EXPR_CAST` present at lines 317, 329. `test_loader_expand.fer` **43/43** (`cargo run -q -- run ferra-src-clean/test_loader_expand.fer`, 0.98 s). Flat-namespace gate empty; `let cand = format!` gate empty; `common_*` still only span/diag.
- [x] **B5** — `types_ty.fer` / `types_typecheck.fer` / `types_exhaust.fer`: `test_typecheck.fer` 60/60; all 3 `tests/type_errors/` fail `check` with the expected message; `grep -n "tc_info_var_ty_by_ordinal" ferra-src-clean/types_typecheck.fer` → present (B9 bug-1 fix).
  - Evidence (Wave 2, 2026-12-09): `types_ty.fer` (1050 lines), `types_typecheck.fer` (4513 lines), `types_exhaust.fer` (414 lines), `test_typecheck.fer` (366 lines) all copied verbatim (`diff` empty). `tc_info_var_ty_by_ordinal` present at line 294. `test_typecheck.fer` **60/60** (`cargo run -q -- run ferra-src-clean/test_typecheck.fer`, 1.37 s). Scratch check program `/tmp/tccheck/check.fer` (clean modules, load→expand→typecheck; lives in /tmp, not in the repo) verified against the Rust compiler: positives pass with identical item counts (fib 2, fizzbuzz 1, structs 5, generics 5, hashmap 4); all 3 `tests/type_errors/` fail with the Rust compiler's exact message, differing only in column (clean reports the real column — 3:5, 2:5, 2:13 — vs Rust's column 1, the intended §2.2 difference). Exhaust cases covered by the driver's synth nonexhaust-enum/bool/option cases (all PASS). Flat-namespace gate empty; `let cand = format!` gate empty; `common_*` still only span/diag. Full-driver `ferra check` comparison still deferred to B8 (driver needs IR/codegen mods).
- [x] **B6** — `borrowck_liveness.fer` / `borrowck_borrowck.fer`: `test_borrowck.fer` 50/50; all 21 `tests/ownership_errors/` fail `check`; `grep -n "tc_info_var_ty_by_ordinal" ferra-src-clean/borrowck_liveness.fer` → present (ordinal use in `bc_declare_unbound`).
  - Evidence (Wave 2, 2026-12-09): `borrowck_liveness.fer` (847 lines), `borrowck_borrowck.fer` (3426 lines), `test_borrowck.fer` (204 lines) all copied verbatim (`diff` empty). `tc_info_var_ty_by_ordinal` used in `bc_declare_unbound` (line 314; comment at 272, 312). `test_borrowck.fer` **50/50** (`cargo run -q -- run ferra-src-clean/test_borrowck.fer`, 2.29 s). Scratch check program `/tmp/tccheck/check.fer` extended with `borrowck_check(&expanded, &info)` (driver pipeline order, load→expand→typecheck-on-unexpanded→borrowck-on-expanded): all **21/21** `tests/ownership_errors/` fail with the Rust compiler's exact message (locations differ only in column — e.g. `assign_while_borrowed.fer:4:5` clean vs `4:1` Rust, the intended §2.2 difference); **14/14** positive fixtures pass (ownership, all 5 heap fixtures, fib, fizzbuzz, structs, generics, hashmap, impl_methods, string_build, vec_self_methods). Flat-namespace gate empty; `let cand = format!` gate empty; `common_*` still only span/diag. Full-driver `ferra check` comparison still deferred to B8 (driver needs IR/codegen mods). Built test binaries (`test_loader_expand`, `test_typecheck`, `test_borrowck`) removed after the runs; `cargo test` 175/175 at end of Wave 2.
- [x] **B7** — `ir_ir.fer` / `ir_lower.fer` / `ir_opt.fer`: `test_ir.fer` 20 passed + exactly 1 documented difference (HashMap djb2 vs FNV-1a — and the diff text is exactly that). `grep -n "ir_call_runtime_3" ferra-src-clean/ir_lower.fer` → present near `ferra_write_bytes` (B9 bug-4 fix). `grep -n "set_executable" ferra-src-clean/ir_lower.fer` → separate 1-arg arm (B9 bug-2 fix). `grep -n "ir_fn_param_ty" ferra-src-clean/ir_lower.fer` → present (B9 bug-3 fix). `grep -n "5381" ferra-src-clean/ir_lower.fer` → present (djb2 seed — confirms the hash was copied, not "fixed").
  - Evidence (Wave 3, 2026-12-09): `ir_ir.fer` (1351 lines), `ir_lower.fer` (7176 lines), `ir_opt.fer` (296 lines), `test_ir.fer` (272 lines) all copied verbatim (`diff` empty). `test_ir.fer` **20 passed, 1 documented difference, 0 failed** — the difference is exactly `DIFF-EXPECTED tests/hashmap.fer (documented: HashMap hash/bucket/find shape differs from the Rust oracle)`. B9 fixes verified by grep: `ir_call_runtime_3` for `ferra_write_bytes` at line 5012 (def at 1559); `set_executable` separate 1-arg arm at lines 4945–4962 (`ir_call_runtime_1` → `ferra_set_executable`); `ir_fn_param_ty` defined at 1577, used at 5054 (plain-call arg loop); `ir_lower_ref` Deref arm at line 3609 (`AST_EXPR_UNARY && AST_UN_DEREF`); djb2 seed `5381` at line 6310. `--dump-ir` verified at B8: byte-identical to Rust for hello and fib (clean-stage1 vs `./target/debug/ferra`); hashmap differs only by the documented djb2 shape. Flat-namespace gate empty; `common_*` still only span/diag. One `let cand = format!` hit at `ir_ir.fer:1248` — pre-existing in the original, dead helper, see §6.1 Wave 3 note.
- [x] **B8** — `codegen_x86.fer` / `codegen_elf.fer` / `codegen_runtime.fer` / `codegen_codegen.fer`: `test_codegen.fer` 16/16; `test_codegen_smoke.fer` passes (encoder golden bytes); `check_clean_codegen_outputs.sh` → all MATCH; `test_driver.fer` 56/56 under Rust; `check_clean_driver_outputs.sh` → 22 matched, 0 mismatched. `clean_out/` binaries are non-empty (3.3–5.5 KB range in the incremental lineage — a 0-byte binary is a stop-the-line failure, §5.3 bug 4). Fixtures: hello → `hello, ferra`; fib → `55`; fizzbuzz → 100 lines; wc → `4 13 75` (matches system `wc`). **Then** `clean-stage1` built; `clean-stage1 --version` → `ferra 1.0.0`; `test_driver.fer` 56/56 under `clean-stage1`.
  - Evidence (Wave 3, 2026-12-09): all 4 codegen files + `test_codegen.fer` (336 lines) + `test_driver.fer` (502 lines) copied verbatim (`diff` empty). `test_codegen_smoke.fer` **4/4**; `test_codegen.fer` **19 passed + 1 documented difference (hashmap), 0 failed** — all 16 fixture binaries non-empty (3521–102582 bytes); `check_clean_codegen_outputs.sh` **16 matched, 0 mismatched** (empty-`PATH` runs, Rust-built vs Ferra-built binaries byte-identical stdout/stderr/exit). `test_driver.fer` **56/56** under the Rust compiler (after `mkdir -p ferra-src/driver_out`, which the harness creates per the driver header; first run without the dir was 50/56 for that reason only). `check_clean_driver_outputs.sh` **22 matched, 0 mismatched** (2m3s total), including §6: clean-stage1-built `test_driver.fer` runs **56/56**. Freelist verified present: `ferra_freelist`/`ferra_freecount` in `codegen_runtime.fer` (allocator, lines ~100–167) and the rodata quads in `codegen_codegen.fer` (lines 221–228). `clean-stage1` built in 1.1 s, **1,823,710 bytes — byte-identical to `ferra-src/stage1-ferra`** (`cmp` exit 0); `--version` → `ferra 1.0.0`. E2E under clean-stage1 (harness §5): hello → `hello, ferra`, fib → `55`, wc → `4 13 75`, fizzbuzz → 100 lines starting `1 2 Fizz`. RSS/wall (B8 gate, §5.1): `clean-stage1 check ferra-src-clean/test_driver.fer` → **46.02 s wall, 2055 MB max RSS** (gate: < 5 min, < 4 GB — PASS; matches the incremental baseline ~35.7 s / 2041 MB under stage-2, stage-1 being slower without the freelist per §5.6). Note: the harness comment says "1,089-item test driver" but all three compilers report **1091 items** for the current `test_driver.fer` — the comment is stale, not a discrepancy.
- [x] **B9** — `clean-stage2` built by `clean-stage1`; `clean-stage3` built by `clean-stage2`; `cmp ferra-src-clean/clean-stage2 ferra-src-clean/clean-stage3` → exit 0 (byte-identical). Fib binary built by clean-stage1 vs clean-stage2 → byte-identical. `clean-stage3` removed after the check.
  - Evidence (Wave 4, 2026-12-09): `clean-stage2` built by `clean-stage1` in **116.92 s wall, 2278 MB max RSS**, **1,823,882 bytes**, `--version` → `ferra 1.0.0`. `clean-stage3` built by `clean-stage2` in **24.09 s wall, 2278 MB max RSS**, **1,823,882 bytes**, `--version` → `ferra 1.0.0`. `cmp clean-stage2 clean-stage3` → **exit 0, byte-identical**. Fib: clean-stage1-built vs clean-stage2-built → **identical, 3712 bytes, cmp exit 0**; clean-stage2-built vs clean-stage3-built → **identical, 3712 bytes, cmp exit 0**. Bonus: `clean-stage2` is also byte-identical to incremental `ferra-src/stage2-ferra` (1,823,882 bytes, cmp exit 0); `clean-stage1` remains byte-identical to `ferra-src/stage1-ferra` (1,823,710 bytes). Fixtures under clean-stage2: hello → `hello, ferra`, fib → `55`, fizzbuzz → 100 lines (`1 2 Fizz … Fizz Buzz`), wc → `4 13 75` (matches system `wc`). **DEVIATION from the removal note in this line:** `clean-stage3` was NOT removed — the Wave 4 task explicitly instructs keeping all three stage binaries on disk so Luna can re-verify them independently. Same override applies to the §1.3 table and §4 B9 row ("removed after the check"); all three binaries are kept.
- [x] **B10** — Full suite re-run through `clean-stage2`: all `test_*.fer` drivers + both `check_clean_*.sh` harnesses green. Clean-checkout repeatability: delete `clean-stage1/2/3` + `clean_out/` + `clean_codegen_out/`, rebuild from B8, same results.
  - Evidence (Wave 4, 2026-12-09): all 9 drivers built by `clean-stage2` and run from the repo root — `test_lexer` **13/13**, `test_parser` **32/32**, `test_loader_expand` **43/43**, `test_typecheck` **60/60**, `test_borrowck` **50/50**, `test_ir` **20 passed + 1 documented difference (hashmap djb2), 0 failed**, `test_codegen_smoke` **4/4**, `test_codegen` **19 passed + 1 documented difference (hashmap), 0 failed**, `test_driver` **56/56** (built in 20.02 s, 2308 MB max RSS). `clean-stage2 check ferra-src-clean/test_driver.fer` → **13.04 s wall, 2055 MB max RSS**, `ok: parsed 1091 items, typechecked ok, borrowchecked ok` (gate < 5 min / < 4 GB — PASS). `check_clean_driver_outputs.sh` → **22 matched, 0 mismatched**; `check_clean_codegen_outputs.sh` → **16 matched, 0 mismatched**. `cargo test` **175/175** at end. NOTE: the clean-checkout repeatability sub-item (delete stage binaries, rebuild from B8) was NOT performed in Wave 4 — it requires deleting the stage binaries the Wave 4 task explicitly says to keep. The rebuild path itself is already proven (clean-stage1 was built from scratch in Wave 3; clean-stage2/3 in this wave).

### 6.3 Global gates (must hold at the end of every step)

- [x] `cargo test` still 175/175 (Rust compiler untouched — run it after any step that touched anything outside `ferra-src-clean/`; it should never fail, and if it does, the step touched the wrong files).
  - (Wave 1, 2026-12-09: 175/175 at start and again at end of B0–B3.)
  - (Wave 2, 2026-12-09: 175/175 at start and again at end of B4–B6.)
  - (Wave 3, 2026-12-09: 175/175 at start and again at end of B7–B8.)
- [ ] `git status` shows changes only under `ferra-src-clean/` (plus this document).
  - NOTE (Wave 1, 2026-12-09): box NOT ticked — pre-existing modifications outside `ferra-src-clean/` (see §6.0 note: `M SPEC.md`, `M src/*.rs` ×7, untracked `BOOTSTRAP.md`, `ferra-src/`, `tests/*.fer`). Wave 1 added nothing outside `ferra-src-clean/` except scratch in `/tmp` (removed).
  - NOTE (Wave 3, 2026-12-09): same pre-existing state; Wave 3 added nothing outside `ferra-src-clean/` except build artifacts in the untracked scratch dirs `ferra-src/driver_out/` and `ferra-src/codegen_out/` (deterministic binaries, verified byte-identical to the incremental lineage's by sha256) and scratch in `/tmp`.
- [ ] `git status` shows changes only under `ferra-src-clean/` (plus this document).
  - NOTE (Wave 1, 2026-12-09): box NOT ticked — pre-existing modifications outside `ferra-src-clean/` (see §6.0 note: `M SPEC.md`, `M src/*.rs` ×7, untracked `BOOTSTRAP.md`, `ferra-src/`, `tests/*.fer`). Wave 1 added nothing outside `ferra-src-clean/` except scratch in `/tmp` (removed).
- [x] No file in `ferra-src-clean/` references `ferra-src/stage1-ferra` or `ferra-src/stage2-ferra` (grep for `stage1-ferra|stage2-ferra` in the clean directory → empty, except this document).
  - (Wave 1, 2026-12-09: `grep -rn "stage1-ferra\|stage2-ferra" ferra-src-clean/ --exclude=REBUILD.md` → empty.)
- [x] RSS/wall measured at B8 and B9 and recorded (accept: < 5 min wall, < 4 GB RSS for the full test-driver `check`; §5.1).
  - (Wave 3, 2026-12-09, B8): `clean-stage1 check ferra-src-clean/test_driver.fer` → **46.02 s wall, 2055 MB max RSS** (measured with a python `resource.getrusage` wrapper, `/tmp/timeit_clean.py`; `/usr/bin/time` is not installed on this machine). Gate PASS. Full clean driver harness (`check_clean_driver_outputs.sh`, incl. §6 build+run of test_driver under clean-stage1) took 2m3s total.
  - (Wave 4, 2026-12-09, B9): `clean-stage2 check ferra-src-clean/test_driver.fer` → **13.04 s wall, 2055 MB max RSS** (same measurement method) — gate PASS, 3.5× faster than clean-stage1 (freelist in binaries built by clean-stage1). Stage builds: clean-stage1 → clean-stage2 **116.92 s / 2278 MB**; clean-stage2 → clean-stage3 **24.09 s / 2278 MB**; clean-stage2 builds `test_driver.fer` in **20.02 s / 2308 MB**. RSS still ~2.05 GB (known open item, §5.1 — slab/arena packing not attempted).

---

## Appendix A — Exact `pub` inventory (generated, not transcribed)

Generated 2026-12-09 from `ferra-src/*.fer` with
`grep '^pub ' <file>` (order: file order as in §2). This appendix is
the authoritative export list for the clean rebuild: the copied file
must expose exactly these `pub` items (same names, same signatures).
If a copied file's `grep '^pub '` output differs from its section
below, the copy is wrong — diff it before proceeding.


### ferra-src/main.fer (18 lines)
```
```

### ferra-src/driver.fer (503 lines)
```
pub fn driver_version() -> String {
pub fn driver_help() -> String {
pub fn driver_default_output(file: &str) -> String {
pub fn driver_dump_tokens(file: String, content: String) -> i32 {
pub fn driver_run(args: Vec<String>) -> i32 {
```

### ferra-src/common_span.fer (31 lines)
```
pub struct Span {
pub fn span_new(file: String, line: i32, col: i32) -> Span {
pub fn span_unknown(file: String) -> Span {
```

### ferra-src/common_diag.fer (35 lines)
```
pub struct CompileError {
pub fn diag_new(message: String, span: Span, stage: String) -> CompileError {
pub fn diag_at(message: String, file: String, line: i32, col: i32, stage: String) -> CompileError {
pub fn diag_render(e: CompileError) -> String {
```

### ferra-src/lexer_token.fer (484 lines)
```
pub enum TokenKind {
pub struct Token {
pub fn token_new(kind: TokenKind, span: Span) -> Token {
pub fn str_copy(s: &str) -> String {
pub fn token_kind_code(kind: TokenKind) -> i32 {
pub fn token_kind_from_code(code: i32, text: String, ch: i32) -> TokenKind {
pub fn token_kind_name(code: i32) -> String {
pub fn token_kind_has_text(code: i32) -> bool {
pub fn token_describe(kind: TokenKind, span: Span) -> String {
```

### ferra-src/lexer_lexer.fer (562 lines)
```
pub struct LexResult {
pub fn lex_keyword_code(word: &str) -> i32 {
pub fn lex(src: String, file: String) -> LexResult {
pub fn lex_token_at(r: &LexResult, i: i32) -> Token {
pub fn lex_to_error(r: &LexResult) -> CompileError {
```

### ferra-src/ast_ast.fer (709 lines)
```
pub const AST_STRIDE: i32 = 12;
pub const AST_ST_POS: i32 = 0;
pub const AST_ST_OK: i32 = 1;
pub const AST_ST_ERR_LINE: i32 = 2;
pub const AST_ST_ERR_COL: i32 = 3;
pub const AST_ST_GT_PENDING: i32 = 4;
pub const AST_ST_GT_LINE: i32 = 5;
pub const AST_ST_GT_COL: i32 = 6;
pub const AST_EXPR_INT: i32 = 0;
pub const AST_EXPR_FLOAT: i32 = 1;
pub const AST_EXPR_STR: i32 = 2;
pub const AST_EXPR_CHAR: i32 = 3;
pub const AST_EXPR_BOOL: i32 = 4;
pub const AST_EXPR_IDENT: i32 = 5;
pub const AST_EXPR_BINARY: i32 = 6;
pub const AST_EXPR_UNARY: i32 = 7;
pub const AST_EXPR_CALL: i32 = 8;
pub const AST_EXPR_INDEX: i32 = 9;
pub const AST_EXPR_STRUCT: i32 = 10;
pub const AST_EXPR_FIELD: i32 = 11;
pub const AST_EXPR_IF: i32 = 12;
pub const AST_EXPR_BLOCK: i32 = 13;
pub const AST_EXPR_LOOP: i32 = 14;
pub const AST_EXPR_WHILE: i32 = 15;
pub const AST_EXPR_FOR: i32 = 16;
pub const AST_EXPR_MATCH: i32 = 17;
pub const AST_EXPR_ARRAY: i32 = 18;
pub const AST_EXPR_TUPLE: i32 = 19;
pub const AST_EXPR_CAST: i32 = 20;
pub const AST_EXPR_TRY: i32 = 21;
pub const AST_EXPR_RANGE: i32 = 22;
pub const AST_STMT_LET: i32 = 100;
pub const AST_STMT_RETURN: i32 = 101;
pub const AST_STMT_BREAK: i32 = 102;
pub const AST_STMT_CONTINUE: i32 = 103;
pub const AST_STMT_EXPR: i32 = 104;
pub const AST_STMT_ASSIGN: i32 = 105;
pub const AST_TYPE_UNIT: i32 = 200;
pub const AST_TYPE_NAMED: i32 = 201;
pub const AST_TYPE_REF: i32 = 202;
pub const AST_TYPE_ARRAY: i32 = 203;
pub const AST_TYPE_SLICE: i32 = 204;
pub const AST_TYPE_TUPLE: i32 = 205;
pub const AST_PAT_WILDCARD: i32 = 300;
pub const AST_PAT_IDENT: i32 = 301;
pub const AST_PAT_INT: i32 = 302;
pub const AST_PAT_BOOL: i32 = 303;
pub const AST_PAT_TUPLE: i32 = 304;
pub const AST_PAT_VARIANT: i32 = 305;
pub const AST_ITEM_FN: i32 = 400;
pub const AST_ITEM_STRUCT: i32 = 401;
pub const AST_ITEM_ENUM: i32 = 402;
pub const AST_ITEM_CONST: i32 = 403;
pub const AST_ITEM_MOD: i32 = 404;
pub const AST_ITEM_IMPL: i32 = 405;
pub const AST_ITEM_TRAIT: i32 = 406;
pub const AST_ITEM_TRAIT_METHOD: i32 = 407;
pub const AST_BIN_ADD: i32 = 0;
pub const AST_BIN_SUB: i32 = 1;
pub const AST_BIN_MUL: i32 = 2;
pub const AST_BIN_DIV: i32 = 3;
pub const AST_BIN_MOD: i32 = 4;
pub const AST_BIN_EQ: i32 = 5;
pub const AST_BIN_NOTEQ: i32 = 6;
pub const AST_BIN_LT: i32 = 7;
pub const AST_BIN_LTEQ: i32 = 8;
pub const AST_BIN_GT: i32 = 9;
pub const AST_BIN_GTEQ: i32 = 10;
pub const AST_BIN_AND: i32 = 11;
pub const AST_BIN_OR: i32 = 12;
pub const AST_BIN_BITAND: i32 = 13;
pub const AST_BIN_BITOR: i32 = 14;
pub const AST_BIN_BITXOR: i32 = 15;
pub const AST_BIN_SHL: i32 = 16;
pub const AST_BIN_SHR: i32 = 17;
pub const AST_UN_NEG: i32 = 0;
pub const AST_UN_NOT: i32 = 1;
pub const AST_UN_DEREF: i32 = 2;
pub const AST_UN_REF: i32 = 3;
pub const AST_UN_REFMUT: i32 = 4;
pub const AST_ASSIGN: i32 = 0;
pub const AST_ASSIGN_ADD: i32 = 1;
pub const AST_ASSIGN_SUB: i32 = 2;
pub const AST_ASSIGN_MUL: i32 = 3;
pub const AST_ASSIGN_DIV: i32 = 4;
pub const AST_ASSIGN_MOD: i32 = 5;
pub struct ParseResult {
pub fn ast_parse_result_new(file: String, ok: bool, err_message: String, err_line: i32, err_col: i32, roots: Vec<i32>, nodes: Vec<i32>, children: Vec<i32>, strs: Vec<String>) -> ParseResult {
pub fn ast_parse_to_error(r: &ParseResult) -> CompileError {
pub fn ast_ch_append(ch: &mut Vec<i32>, items: &Vec<i32>) -> i32 {
pub fn ast_ss_push(ss: &mut Vec<String>, s: String) -> i32 {
pub fn ast_node_new(nd: &mut Vec<i32>, kind: i32, text: i32, ch: i32, i0: i32, a: i32, b: i32, c: i32, d: i32, lst: i32, llen: i32, line: i32, col: i32) -> i32 {
pub fn ast_node_count(nd: &Vec<i32>) -> i32 {
pub fn ast_kind(nd: &Vec<i32>, i: i32) -> i32 {
pub fn ast_text(nd: &Vec<i32>, i: i32) -> i32 {
pub fn ast_ch(nd: &Vec<i32>, i: i32) -> i32 {
pub fn ast_i0(nd: &Vec<i32>, i: i32) -> i32 {
pub fn ast_a(nd: &Vec<i32>, i: i32) -> i32 {
pub fn ast_b(nd: &Vec<i32>, i: i32) -> i32 {
pub fn ast_c(nd: &Vec<i32>, i: i32) -> i32 {
pub fn ast_d(nd: &Vec<i32>, i: i32) -> i32 {
pub fn ast_lst(nd: &Vec<i32>, i: i32) -> i32 {
pub fn ast_llen(nd: &Vec<i32>, i: i32) -> i32 {
pub fn ast_line(nd: &Vec<i32>, i: i32) -> i32 {
pub fn ast_col(nd: &Vec<i32>, i: i32) -> i32 {
pub fn ast_text_str(r: &ParseResult, i: i32) -> String {
pub fn ast_binop_name(op: i32) -> String {
pub fn ast_unop_name(op: i32) -> String {
pub fn ast_assignop_name(op: i32) -> String {
pub fn ast_kind_name(kind: i32) -> String {
pub fn ast_type_to_string(r: &ParseResult, ty: i32) -> String {
pub fn ast_type_mangle(r: &ParseResult, ty: i32) -> String {
pub fn ast_method_fn_name(r: &ParseResult, target: i32, method: &str) -> String {
pub fn ast_parse_int(text: &str) -> i32 {
```

### ferra-src/ast_print.fer (752 lines)
```
pub fn ast_print_quoted(s: &str) -> String {
pub fn ast_print_type(r: &ParseResult, ty: i32) -> String {
pub fn ast_print(r: &ParseResult) -> String {
pub fn ast_print_item(r: &ParseResult, item: i32, depth: i32) -> String {
pub fn ast_print_stmt(r: &ParseResult, stmt: i32, depth: i32) -> String {
pub fn ast_print_pattern(r: &ParseResult, pat: i32, depth: i32) -> String {
pub fn ast_print_expr(r: &ParseResult, expr: i32, depth: i32) -> String {
```

### ferra-src/parser_parser.fer (2192 lines)
```
pub struct ParseFnHeader {
pub struct ParseParamOut {
pub struct ParseListOut {
pub struct ParseOpInfo {
pub fn parse_source(src: String, file: String) -> ParseResult {
pub fn parse_tokens(r: &LexResult) -> ParseResult {
pub fn parse_peek_code(t: &LexResult, st: &mut Vec<i32>) -> i32 {
pub fn parse_peek_line(t: &LexResult, st: &mut Vec<i32>) -> i32 {
pub fn parse_peek_col(t: &LexResult, st: &mut Vec<i32>) -> i32 {
pub fn parse_peek_text(t: &LexResult, st: &mut Vec<i32>) -> String {
pub fn parse_peek_char(t: &LexResult, st: &mut Vec<i32>) -> i32 {
pub fn parse_peek_at_code(t: &LexResult, st: &mut Vec<i32>, n: i32) -> i32 {
pub fn parse_peek_at_text(t: &LexResult, st: &mut Vec<i32>, n: i32) -> String {
pub fn parse_advance(t: &LexResult, st: &mut Vec<i32>) {
pub fn parse_err(t: &LexResult, st: &mut Vec<i32>, ss: &mut Vec<String>, msg: String) {
pub fn parse_err_at(t: &LexResult, st: &mut Vec<i32>, ss: &mut Vec<String>, msg: String, line: i32, col: i32) {
pub fn parse_describe(code: i32, text: String, ch: i32) -> String {
pub fn parse_describe_current(t: &LexResult, st: &mut Vec<i32>) -> String {
pub fn parse_expect(t: &LexResult, st: &mut Vec<i32>, ss: &mut Vec<String>, code: i32, what: &str) -> bool {
pub fn parse_expect_ident(t: &LexResult, st: &mut Vec<i32>, ss: &mut Vec<String>) -> i32 {
pub fn parse_expect_gt(t: &LexResult, st: &mut Vec<i32>, ss: &mut Vec<String>) -> bool {
pub fn parse_program(t: &LexResult, st: &mut Vec<i32>, nd: &mut Vec<i32>, ch: &mut Vec<i32>, ss: &mut Vec<String>) -> Vec<i32> {
pub fn parse_type(t: &LexResult, st: &mut Vec<i32>, nd: &mut Vec<i32>, ch: &mut Vec<i32>, ss: &mut Vec<String>) -> i32 {
pub fn parse_path(t: &LexResult, st: &mut Vec<i32>, nd: &mut Vec<i32>, ch: &mut Vec<i32>, ss: &mut Vec<String>) -> i32 {
pub fn parse_block(t: &LexResult, st: &mut Vec<i32>, nd: &mut Vec<i32>, ch: &mut Vec<i32>, ss: &mut Vec<String>) -> ParseListOut {
pub fn parse_block_stmts_after_open(t: &LexResult, st: &mut Vec<i32>, nd: &mut Vec<i32>, ch: &mut Vec<i32>, ss: &mut Vec<String>) -> ParseListOut {
pub fn parse_stmt(t: &LexResult, st: &mut Vec<i32>, nd: &mut Vec<i32>, ch: &mut Vec<i32>, ss: &mut Vec<String>) -> i32 {
pub fn parse_can_start_expr(t: &LexResult, st: &mut Vec<i32>) -> bool {
pub fn parse_expr(t: &LexResult, st: &mut Vec<i32>, nd: &mut Vec<i32>, ch: &mut Vec<i32>, ss: &mut Vec<String>) -> i32 {
pub fn parse_binop_info(code: i32) -> ParseOpInfo {
pub fn parse_binary(t: &LexResult, st: &mut Vec<i32>, nd: &mut Vec<i32>, ch: &mut Vec<i32>, ss: &mut Vec<String>, min_prec: i32) -> i32 {
pub fn parse_unary(t: &LexResult, st: &mut Vec<i32>, nd: &mut Vec<i32>, ch: &mut Vec<i32>, ss: &mut Vec<String>) -> i32 {
pub fn parse_postfix(t: &LexResult, st: &mut Vec<i32>, nd: &mut Vec<i32>, ch: &mut Vec<i32>, ss: &mut Vec<String>) -> i32 {
pub fn parse_primary(t: &LexResult, st: &mut Vec<i32>, nd: &mut Vec<i32>, ch: &mut Vec<i32>, ss: &mut Vec<String>) -> i32 {
```

### ferra-src/expand_expand.fer (905 lines)
```
pub const EXPAND_SELF_BYVALUE: i32 = 0;
pub const EXPAND_SELF_REF: i32 = 1;
pub const EXPAND_SELF_REFMUT: i32 = 2;
pub fn expand_type_to_string(nd: &Vec<i32>, ch: &Vec<i32>, ss: &Vec<String>, ty: i32) -> String {
pub fn expand_type_mangle(nd: &Vec<i32>, ch: &Vec<i32>, ss: &Vec<String>, ty: i32) -> String {
pub fn expand_method_fn_name(nd: &Vec<i32>, ch: &Vec<i32>, ss: &Vec<String>, target: i32, method: &str) -> String {
pub fn expand_type_eq(nd: &Vec<i32>, ch: &Vec<i32>, ss: &Vec<String>, a: i32, b: i32) -> bool {
pub fn expand_self_kind(nd: &Vec<i32>, ch: &Vec<i32>, ss: &Vec<String>, target: i32, self_ty: i32) -> i32 {
pub fn expand_check_target(nd: &Vec<i32>, ch: &Vec<i32>, ss: &Vec<String>, target: i32, struct_names: &Vec<String>, enum_names: &Vec<String>) -> String {
pub fn expand_program(p: &Program) -> Program {
```

### ferra-src/modules_loader.fer (740 lines)
```
pub struct Program {
pub fn program_new(ok: bool, err_message: String, err_file: String, err_line: i32, err_col: i32, roots: Vec<i32>, nodes: Vec<i32>, children: Vec<i32>, strs: Vec<String>, files: Vec<String>, file_modules: Vec<String>, node_files: Vec<i32>, vis_names: Vec<String>, vis_modules: Vec<String>, vis_public: Vec<i32>) -> Program {
pub fn program_to_error(p: &Program, stage: String) -> CompileError {
pub fn program_item_count(p: &Program) -> i32 {
pub fn program_item_kind(p: &Program, i: i32) -> i32 {
pub fn program_node_text(p: &Program, node: i32) -> String {
pub fn program_item_name(p: &Program, i: i32) -> String {
pub fn program_item_file(p: &Program, i: i32) -> String {
pub fn program_item_module(p: &Program, i: i32) -> String {
pub fn program_vis_lookup(p: &Program, name: &str) -> i32 {
pub fn program_vis_module(p: &Program, idx: i32) -> String {
pub fn program_vis_public(p: &Program, idx: i32) -> i32 {
pub fn program_to_parse_result(p: &Program) -> ParseResult {
pub fn loader_dir_of(path: &str) -> String {
pub fn loader_file_name(path: &str) -> String {
pub fn loader_join_module(module: &str, name: &str) -> String {
pub fn loader_load_program(root: String) -> Program {
```

### ferra-src/types_ty.fer (1050 lines)
```
pub const TY_STRIDE: i32 = 6;
pub const TY_INT: i32 = 0;
pub const TY_FLOAT: i32 = 1;
pub const TY_BOOL: i32 = 2;
pub const TY_CHAR: i32 = 3;
pub const TY_UNIT: i32 = 4;
pub const TY_STR: i32 = 5;
pub const TY_STRING: i32 = 6;
pub const TY_ARRAY: i32 = 7;
pub const TY_SLICE: i32 = 8;
pub const TY_VEC: i32 = 9;
pub const TY_BOX: i32 = 10;
pub const TY_REF: i32 = 11;
pub const TY_TUPLE: i32 = 12;
pub const TY_NAMED: i32 = 13;
pub const TY_RANGE: i32 = 14;
pub const TY_NEVER: i32 = 15;
pub const TY_ERROR: i32 = 16;
pub const TY_I8: i32 = 0;
pub const TY_I16: i32 = 1;
pub const TY_I32: i32 = 2;
pub const TY_I64: i32 = 3;
pub const TY_U8: i32 = 4;
pub const TY_U16: i32 = 5;
pub const TY_U32: i32 = 6;
pub const TY_U64: i32 = 7;
pub const TY_ISIZE: i32 = 8;
pub const TY_USIZE: i32 = 9;
pub const TY_F32: i32 = 0;
pub const TY_F64: i32 = 1;
pub fn ty_ss_intern(ss: &mut Vec<String>, s: &str) -> i32 {
pub fn ty_ss_get(ss: &Vec<String>, i: i32) -> String {
pub fn ty_new(tys: &mut Vec<i32>, kind: i32, a: i32, b: i32, c: i32, d: i32) -> i32 {
pub fn ty_int(tys: &mut Vec<i32>, code: i32) -> i32 {
pub fn ty_float(tys: &mut Vec<i32>, code: i32) -> i32 {
pub fn ty_bool(tys: &mut Vec<i32>) -> i32 {
pub fn ty_char(tys: &mut Vec<i32>) -> i32 {
pub fn ty_unit(tys: &mut Vec<i32>) -> i32 {
pub fn ty_str(tys: &mut Vec<i32>) -> i32 {
pub fn ty_string(tys: &mut Vec<i32>) -> i32 {
pub fn ty_array(tys: &mut Vec<i32>, inner: i32, size: i32) -> i32 {
pub fn ty_slice(tys: &mut Vec<i32>, inner: i32) -> i32 {
pub fn ty_vec(tys: &mut Vec<i32>, inner: i32) -> i32 {
pub fn ty_box(tys: &mut Vec<i32>, inner: i32) -> i32 {
pub fn ty_ref(tys: &mut Vec<i32>, mutable: i32, inner: i32) -> i32 {
pub fn ty_tuple(tys: &mut Vec<i32>, tych: &mut Vec<i32>, elems: &Vec<i32>) -> i32 {
pub fn ty_named(tys: &mut Vec<i32>, tych: &mut Vec<i32>, ss: &mut Vec<String>, name: &str, args: &Vec<i32>) -> i32 {
pub fn ty_named0(tys: &mut Vec<i32>, ss: &mut Vec<String>, name: &str) -> i32 {
pub fn ty_range(tys: &mut Vec<i32>, inner: i32) -> i32 {
pub fn ty_never(tys: &mut Vec<i32>) -> i32 {
pub fn ty_error(tys: &mut Vec<i32>) -> i32 {
pub fn ty_kind(tys: &Vec<i32>, t: i32) -> i32 {
pub fn ty_a(tys: &Vec<i32>, t: i32) -> i32 {
pub fn ty_b(tys: &Vec<i32>, t: i32) -> i32 {
pub fn ty_c(tys: &Vec<i32>, t: i32) -> i32 {
pub fn ty_d(tys: &Vec<i32>, t: i32) -> i32 {
pub fn ty_count(tys: &Vec<i32>) -> i32 {
pub fn ty_nargs(tys: &Vec<i32>, t: i32) -> i32 {
pub fn ty_arg(tys: &Vec<i32>, tych: &Vec<i32>, t: i32, i: i32) -> i32 {
pub fn ty_named_name(tys: &Vec<i32>, ss: &Vec<String>, t: i32) -> String {
pub fn ty_is_named(tys: &Vec<i32>, ss: &Vec<String>, t: i32, name: &str) -> bool {
pub const TC_DEFS_STRIDE: i32 = 8;
pub const TC_DEF_FN: i32 = 0;
pub const TC_DEF_STRUCT: i32 = 1;
pub const TC_DEF_ENUM: i32 = 2;
pub const TC_DEF_CONST: i32 = 3;
pub fn ty_int_name(code: i32) -> String {
pub fn ty_int_from_name(name: &str) -> i32 {
pub fn ty_float_name(code: i32) -> String {
pub fn ty_float_from_name(name: &str) -> i32 {
pub fn ty_int_max_str(code: i32) -> String {
pub fn ty_int_in_range(digits: &str, code: i32) -> bool {
pub fn ty_split_suffix(lit: &str) -> i32 {
pub fn ty_substr(s: &str, start: i32, end: i32) -> String {
pub fn ty_is_int(tys: &Vec<i32>, t: i32) -> bool {
pub fn ty_is_float(tys: &Vec<i32>, t: i32) -> bool {
pub fn ty_is_numeric(tys: &Vec<i32>, t: i32) -> bool {
pub fn ty_eq(tys: &Vec<i32>, tych: &Vec<i32>, a: i32, b: i32) -> bool {
pub fn ty_match(tys: &Vec<i32>, tych: &Vec<i32>, a: i32, b: i32) -> bool {
pub fn ty_match_or_coerce(tys: &Vec<i32>, tych: &Vec<i32>, actual: i32, expected: i32) -> bool {
pub fn ty_is_copy(tys: &Vec<i32>, tych: &Vec<i32>, ss: &Vec<String>, t: i32) -> bool {
pub fn ty_contains_ref(tys: &Vec<i32>, tych: &Vec<i32>, t: i32) -> bool {
pub fn ty_contains_bare_str(tys: &Vec<i32>, tych: &Vec<i32>, t: i32) -> bool {
pub fn ty_strip_refs(tys: &Vec<i32>, t: i32) -> i32 {
pub fn ty_subst(tys: &mut Vec<i32>, tych: &mut Vec<i32>, ss: &mut Vec<String>, t: i32, subst: &Vec<i32>) -> i32 {
pub fn ty_to_string(tys: &Vec<i32>, tych: &Vec<i32>, ss: &Vec<String>, t: i32) -> String {
pub fn ty_mangle(tys: &Vec<i32>, tych: &Vec<i32>, ss: &Vec<String>, t: i32) -> String {
```

### ferra-src/types_typecheck.fer (4513 lines)
```
pub const TC_CK_OK: i32 = 0;
pub const TC_CK_ERR_LINE: i32 = 1;
pub const TC_CK_ERR_COL: i32 = 2;
pub const TC_CK_CUR_RET: i32 = 3;
pub const TC_CK_LOOP_DEPTH: i32 = 4;
pub const TC_CK_SCOPE_DEPTH: i32 = 5;
pub const TC_CK_CUR_FN: i32 = 6;
pub const TC_CK_CUR_MODULE: i32 = 7;
pub const TC_CK_VAR_LEN: i32 = 8;
pub const TC_CK_TP_START: i32 = 9;
pub const TC_CK_TP_LEN: i32 = 10;
pub const TC_CK_ERR_TY: i32 = 11;
pub const TC_CK_NSLOTS: i32 = 12;
pub const TC_VAR_STRIDE: i32 = 4;
pub const TC_VARTYPE_STRIDE: i32 = 4;
pub struct ProgramInfo {
pub fn tc_info_new(ok: bool, err_message: String, err_file: String, err_line: i32, err_col: i32, tys: Vec<i32>, tych: Vec<i32>, ss: Vec<String>, ch: Vec<i32>, defs: Vec<i32>, vartypes: Vec<i32>) -> ProgramInfo {
pub fn tc_info_to_error(info: &ProgramInfo) -> CompileError {
pub fn tc_info_fn(info: &ProgramInfo, name: &str) -> i32 {
pub fn tc_info_fn_ret(info: &ProgramInfo, f: i32) -> i32 {
pub fn tc_info_fn_nparams(info: &ProgramInfo, f: i32) -> i32 {
pub fn tc_info_fn_param_name(info: &ProgramInfo, f: i32, i: i32) -> String {
pub fn tc_info_fn_param_ty(info: &ProgramInfo, f: i32, i: i32) -> i32 {
pub fn tc_info_fn_type_params(info: &ProgramInfo, f: i32) -> Vec<String> {
pub fn tc_info_struct_field_ty(info: &ProgramInfo, name: &str, field: &str) -> i32 {
pub fn tc_info_struct_fields(info: &ProgramInfo, name: &str) -> Vec<String> {
pub fn tc_info_enum_variants(info: &ProgramInfo, name: &str) -> Vec<String> {
pub fn tc_info_const_ty(info: &ProgramInfo, name: &str) -> i32 {
pub fn tc_info_var_ty_by_ordinal(info: &ProgramInfo, fn_name: &str, ordinal: i32) -> i32 {
pub fn tc_info_var_ty(info: &ProgramInfo, fn_name: &str, var_name: &str, depth: i32) -> i32 {
pub fn tc_info_ty_string(info: &ProgramInfo, t: i32) -> String {
pub fn tc_info_ty_kind(info: &ProgramInfo, t: i32) -> i32 {
pub fn tc_info_ty_a(info: &ProgramInfo, t: i32) -> i32 {
pub fn tc_info_ty_b(info: &ProgramInfo, t: i32) -> i32 {
pub fn tc_info_ty_nargs(info: &ProgramInfo, t: i32) -> i32 {
pub fn tc_info_ty_arg(info: &ProgramInfo, t: i32, i: i32) -> i32 {
pub fn tc_info_ty_is_copy(info: &ProgramInfo, t: i32) -> bool {
pub fn tc_info_ty_contains_ref(info: &ProgramInfo, t: i32) -> bool {
pub fn tc_info_ty_strip_refs(info: &ProgramInfo, t: i32) -> i32 {
pub fn tc_info_ty_named_name(info: &ProgramInfo, t: i32) -> String {
pub fn tc_info_find_ty(info: &ProgramInfo, s: &str) -> i32 {
pub fn tc_info_enum_variant_field_tys(info: &ProgramInfo, enum_name: &str, variant: &str) -> Vec<i32> {
pub fn tc_info_struct_type_params(info: &ProgramInfo, name: &str) -> Vec<String> {
pub fn tc_info_is_enum(info: &ProgramInfo, name: &str) -> bool {
pub fn tc_info_is_struct(info: &ProgramInfo, name: &str) -> bool {
pub fn tc_info_enum_names(info: &ProgramInfo) -> Vec<String> {
pub fn tc_ok(ck: &Vec<i32>) -> bool {
pub fn tc_err_ty(ck: &Vec<i32>) -> i32 {
pub struct TcVariant {
pub fn tc_infer(p: &Program, ck: &mut Vec<i32>, em: &mut Vec<String>, tys: &mut Vec<i32>, tych: &mut Vec<i32>, ss: &mut Vec<String>, ch: &mut Vec<i32>, defs: &mut Vec<i32>, tnames: &Vec<i32>, vars: &mut Vec<i32>, vartypes: &mut Vec<i32>, expr: i32, expected: i32) -> i32 {
pub fn typecheck_check_with_info(p: &Program) -> ProgramInfo {
pub fn typecheck_check(p: &Program) -> ProgramInfo {
```

### ferra-src/types_exhaust.fer (414 lines)
```
pub fn exhaust_join(items: &Vec<String>, sep: &str) -> String {
pub fn exhaust_after_colon(name: &str) -> String {
pub fn exhaust_before_colon(name: &str) -> String {
pub fn exhaust_enum_def(defs: &Vec<i32>, name_ss: i32) -> i32 {
pub fn exhaust_enum_def_by_name(defs: &Vec<i32>, ss: &Vec<String>, name: &str) -> i32 {
pub fn exhaust_enum_variant_count(defs: &Vec<i32>, e: i32) -> i32 {
pub fn exhaust_enum_variant_name(defs: &Vec<i32>, ch: &Vec<i32>, ss: &Vec<String>, e: i32, v: i32) -> String {
pub fn exhaust_bare_unit_variant(defs: &Vec<i32>, ch: &Vec<i32>, ss: &Vec<String>, name: &str) -> i32 {
pub fn exhaust_pattern_is_irrefutable(p: &Program, defs: &Vec<i32>, ch: &Vec<i32>, ss: &Vec<String>, pat: i32) -> bool {
pub fn exhaust_missing(p: &Program, tys: &Vec<i32>, tych: &Vec<i32>, ss: &Vec<String>, defs: &Vec<i32>, ch: &Vec<i32>, scrut: i32, match_node: i32) -> Vec<String> {
pub fn exhaust_check(p: &Program, tys: &Vec<i32>, tych: &Vec<i32>, ss: &Vec<String>, defs: &Vec<i32>, ch: &Vec<i32>, scrut: i32, match_node: i32) -> String {
```

### ferra-src/borrowck_liveness.fer (847 lines)
```
pub const BC_MODE: i32 = 0;
pub const BC_SEQ: i32 = 1;
pub const BC_STMT_DEPTH: i32 = 2;
pub const BC_CUR_LINE: i32 = 3;
pub const BC_CUR_COL: i32 = 4;
pub const BC_CUR_FILE: i32 = 5;
pub const BC_NEXT_VAR: i32 = 6;
pub const BC_OK: i32 = 7;
pub const BC_ERR_LINE: i32 = 8;
pub const BC_ERR_COL: i32 = 9;
pub const BC_SCOPE_LEN: i32 = 10;
pub const BC_DEPTH: i32 = 11;
pub const BC_LOOP_LEN: i32 = 12;
pub const BC_LOOP_DEPTH: i32 = 13;
pub const BC_LOAN_LEN: i32 = 14;
pub const BC_NSLOTS: i32 = 15;
pub const BC_ANALYZE: i32 = 0;
pub const BC_CHECK: i32 = 1;
pub const BC_VAR_STRIDE: i32 = 8;
pub const BC_VAR_NAME: i32 = 0;
pub const BC_VAR_TY: i32 = 1;
pub const BC_VAR_DEPTH: i32 = 2;
pub const BC_VAR_MOVED: i32 = 3;
pub const BC_VAR_MOVED_LINE: i32 = 4;
pub const BC_VAR_NO_MOVE: i32 = 5;
pub const BC_VAR_BSTART: i32 = 6;
pub const BC_VAR_BLEN: i32 = 7;
pub const BC_SCOPE_STRIDE: i32 = 3;
pub const BC_ORIGIN_STRIDE: i32 = 4;
pub const BC_ORG_LOCAL: i32 = 0;
pub const BC_ORG_TEMP: i32 = 1;
pub const BC_ORG_UNKNOWN: i32 = 2;
pub const BC_LOOP_STRIDE: i32 = 2;
pub const BC_STEP_DEREF: i32 = 0;
pub const BC_STEP_INDEX: i32 = 1;
pub fn bc_state_new() -> Vec<i32> {
pub fn bc_node_file(p: &Program, node: i32) -> i32 {
pub fn bc_fail_at(p: &Program, bc: &mut Vec<i32>, em: &mut Vec<String>, node: i32, msg: String) {
pub fn bc_fail_cur(p: &Program, bc: &mut Vec<i32>, em: &mut Vec<String>, msg: String) {
pub fn bc_push_scope(bc: &mut Vec<i32>) {
pub fn bc_scopes_pop(bc: &mut Vec<i32>, scopes: &mut Vec<i32>) {
pub fn bc_lookup_var(p: &Program, scopes: &Vec<i32>, bc: &Vec<i32>, name_ss: i32) -> i32 {
pub fn bc_var_ty(info: &ProgramInfo, fname: &str, var_name: &str, depth: i32) -> i32 {
pub fn bc_declare_unbound(p: &Program, info: &ProgramInfo, bc: &mut Vec<i32>, fname: &str, vars: &mut Vec<i32>, origins: &mut Vec<i32>, name_ss: i32) -> i32 {
pub fn bc_declare(p: &Program, info: &ProgramInfo, bc: &mut Vec<i32>, fname: &str, vars: &mut Vec<i32>, scopes: &mut Vec<i32>, origins: &mut Vec<i32>, name_ss: i32) -> i32 {
pub fn bc_bind(bc: &mut Vec<i32>, scopes: &mut Vec<i32>, name_ss: i32, id: i32) {
pub fn bc_set_var_borrow(vars: &mut Vec<i32>, origins: &mut Vec<i32>, id: i32, new_origins: &Vec<i32>) {
pub fn bc_var_name(p: &Program, vars: &Vec<i32>, id: i32) -> String {
pub fn bc_record_use(bc: &mut Vec<i32>, live: &mut Vec<i32>, loopused: &mut Vec<i32>, id: i32) {
pub fn bc_enter_loop(bc: &mut Vec<i32>) {
pub fn bc_exit_loop(bc: &mut Vec<i32>, loopused: &mut Vec<i32>) {
pub fn bc_liveness_compute(p: &Program, info: &ProgramInfo, fn_node: i32) -> Vec<i32> {
```

### ferra-src/borrowck_borrowck.fer (3426 lines)
```
pub const BC_CTX_MOVE: i32 = 0;
pub const BC_CTX_READ: i32 = 1;
pub const BC_CTX_DROP: i32 = 2;
pub const BC_DEST_TRANSIENT: i32 = -1;
pub const BC_DEST_ESCAPED: i32 = -2;
pub const BC_USE_READ: i32 = 0;
pub const BC_USE_MOVE: i32 = 1;
pub const BC_USE_WRITE: i32 = 2;
pub const BC_ESC_RETURN: i32 = 0;
pub const BC_ESC_BLOCK_TAIL: i32 = 1;
pub const BC_LOAN_STRIDE: i32 = 9;
pub const BC_LOAN_ROOT: i32 = 0;
pub const BC_LOAN_PSTART: i32 = 1;
pub const BC_LOAN_PLEN: i32 = 2;
pub const BC_LOAN_MUT: i32 = 3;
pub const BC_LOAN_BKIND: i32 = 4;
pub const BC_LOAN_BVAR: i32 = 5;
pub const BC_LOAN_DERIVED: i32 = 6;
pub const BC_LOAN_FREEZE: i32 = 7;
pub const BC_LOAN_LINE: i32 = 8;
pub const BC_BORROWER_VAR: i32 = 0;
pub const BC_BORROWER_TRANSIENT: i32 = 1;
pub const BC_BORROWER_ESCAPED: i32 = 2;
pub struct BorrowckResult {
pub fn borrowck_result_new(ok: bool, err_message: String, err_file: String, err_line: i32, err_col: i32) -> BorrowckResult {
pub fn borrowck_to_error(r: &BorrowckResult) -> CompileError {
pub fn borrowck_check(p: &Program, info: &ProgramInfo) -> BorrowckResult {
```

### ferra-src/ir_ir.fer (1351 lines)
```
pub const IR_TY_STRIDE: i32 = 6;
pub const IR_TY_INT: i32 = 0;
pub const IR_TY_BOOL: i32 = 1;
pub const IR_TY_STR: i32 = 2;
pub const IR_TY_STRING: i32 = 3;
pub const IR_TY_PTR: i32 = 4;
pub const IR_TY_BOX: i32 = 5;
pub const IR_TY_ARRAY: i32 = 6;
pub const IR_TY_VEC: i32 = 7;
pub const IR_TY_MAP: i32 = 8;
pub const IR_TY_SLICE: i32 = 9;
pub const IR_TY_UNIT: i32 = 10;
pub const IR_TY_OPTION: i32 = 11;
pub const IR_TY_RESULT: i32 = 12;
pub const IR_TY_STRUCT: i32 = 13;
pub const IR_TY_TUPLE: i32 = 14;
pub const IR_TY_ENUM: i32 = 15;
pub const IR_BIN_ADD: i32 = 0;
pub const IR_BIN_SUB: i32 = 1;
pub const IR_BIN_MUL: i32 = 2;
pub const IR_BIN_DIV: i32 = 3;
pub const IR_BIN_MOD: i32 = 4;
pub const IR_BIN_EQ: i32 = 5;
pub const IR_BIN_NE: i32 = 6;
pub const IR_BIN_LT: i32 = 7;
pub const IR_BIN_LE: i32 = 8;
pub const IR_BIN_GT: i32 = 9;
pub const IR_BIN_GE: i32 = 10;
pub const IR_BIN_BITAND: i32 = 11;
pub const IR_BIN_BITOR: i32 = 12;
pub const IR_BIN_BITXOR: i32 = 13;
pub const IR_BIN_SHL: i32 = 14;
pub const IR_BIN_SHR: i32 = 15;
pub const IR_BIN_STREQ: i32 = 16;
pub const IR_BIN_STRNE: i32 = 17;
pub const IR_UN_NEG: i32 = 0;
pub const IR_UN_NOTBOOL: i32 = 1;
pub const IR_UN_NOTINT: i32 = 2;
pub const IR_DROP_STRING: i32 = 0;
pub const IR_DROP_BOX: i32 = 1;
pub const IR_DROP_VEC: i32 = 2;
pub const IR_DROP_SLICE: i32 = 3;
pub const IR_DROP_ENUM: i32 = 4;
pub const IR_DROP_VECSTR: i32 = 5;
pub const IR_PRINT_INT: i32 = 0;
pub const IR_PRINT_BOOL: i32 = 1;
pub const IR_PRINT_STR: i32 = 2;
pub const IR_INS_STRIDE: i32 = 8;
pub const IR_CONST: i32 = 0;
pub const IR_STRCONST: i32 = 1;
pub const IR_COPY: i32 = 2;
pub const IR_BIN: i32 = 3;
pub const IR_UN: i32 = 4;
pub const IR_LOAD: i32 = 5;
pub const IR_STORE: i32 = 6;
pub const IR_LOADOFF: i32 = 7;
pub const IR_STOREOFF: i32 = 8;
pub const IR_ADDROF: i32 = 9;
pub const IR_STRFROM: i32 = 10;
pub const IR_BOXNEW: i32 = 11;
pub const IR_INDEXADDR: i32 = 12;
pub const IR_STRLEN: i32 = 13;
pub const IR_VECNEW: i32 = 14;
pub const IR_VECPUSH: i32 = 15;
pub const IR_VECLEN: i32 = 16;
pub const IR_VECDATA: i32 = 17;
pub const IR_VECINDEXADDR: i32 = 18;
pub const IR_SLICENEW: i32 = 19;
pub const IR_SLICELEN: i32 = 20;
pub const IR_SLICEDATA: i32 = 21;
pub const IR_SLICEINDEXADDR: i32 = 22;
pub const IR_ENUMNEW: i32 = 23;
pub const IR_ENUMTAG: i32 = 24;
pub const IR_ENUMPAYLOAD: i32 = 25;
pub const IR_ENUMNEWMULTI: i32 = 26;
pub const IR_STRINDEX: i32 = 27;
pub const IR_SLICEOFARRAY: i32 = 28;
pub const IR_DROP: i32 = 29;
pub const IR_CALL: i32 = 30;
pub const IR_PRINT: i32 = 31;
pub const IR_PRINTLIT: i32 = 32;
pub const IR_PRINTNEWLINE: i32 = 33;
pub const IR_JUMP: i32 = 34;
pub const IR_JUMPIF: i32 = 35;
pub const IR_JUMPIFNOT: i32 = 36;
pub const IR_LABEL: i32 = 37;
pub const IR_RETURN: i32 = 38;
pub const IR_EXIT: i32 = 39;
pub const IR_FN_STRIDE: i32 = 9;
pub fn ir_ty_new(irt: &mut Vec<i32>, kind: i32, a: i32, b: i32, c: i32, d: i32) -> i32 {
pub fn ir_ty_int(irt: &mut Vec<i32>) -> i32 {
pub fn ir_ty_bool(irt: &mut Vec<i32>) -> i32 {
pub fn ir_ty_str(irt: &mut Vec<i32>) -> i32 {
pub fn ir_ty_string(irt: &mut Vec<i32>) -> i32 {
pub fn ir_ty_unit(irt: &mut Vec<i32>) -> i32 {
pub fn ir_ty_ptr(irt: &mut Vec<i32>, inner: i32) -> i32 {
pub fn ir_ty_box(irt: &mut Vec<i32>, inner: i32) -> i32 {
pub fn ir_ty_array(irt: &mut Vec<i32>, inner: i32, n: i32) -> i32 {
pub fn ir_ty_vec(irt: &mut Vec<i32>, inner: i32) -> i32 {
pub fn ir_ty_map(irt: &mut Vec<i32>, inner: i32) -> i32 {
pub fn ir_ty_slice(irt: &mut Vec<i32>, inner: i32) -> i32 {
pub fn ir_ty_option(irt: &mut Vec<i32>, inner: i32) -> i32 {
pub fn ir_ty_result(irt: &mut Vec<i32>, ok: i32, err: i32) -> i32 {
pub fn ir_ty_tuple(irt: &mut Vec<i32>, irch: &mut Vec<i32>, elems: &Vec<i32>) -> i32 {
pub fn ir_ty_struct(irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, name: &str, args: &Vec<i32>, fields: &Vec<i32>) -> i32 {
pub fn ir_ty_struct_nargs(irt: &Vec<i32>, t: i32) -> i32 {
pub fn ir_ty_struct_arg(irt: &Vec<i32>, irch: &Vec<i32>, t: i32, i: i32) -> i32 {
pub fn ir_ty_enum(irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, name: &str, pairs: &Vec<i32>) -> i32 {
pub fn ir_ss_intern(ss: &mut Vec<String>, s: &str) -> i32 {
pub fn ir_ty_kind(irt: &Vec<i32>, t: i32) -> i32 {
pub fn ir_ty_a(irt: &Vec<i32>, t: i32) -> i32 {
pub fn ir_ty_b(irt: &Vec<i32>, t: i32) -> i32 {
pub fn ir_ty_c(irt: &Vec<i32>, t: i32) -> i32 {
pub fn ir_ty_d(irt: &Vec<i32>, t: i32) -> i32 {
pub fn ir_ty_count(irt: &Vec<i32>) -> i32 {
pub fn ir_ty_nfields(irt: &Vec<i32>, t: i32) -> i32 {
pub fn ir_ty_field(irt: &Vec<i32>, irch: &Vec<i32>, t: i32, i: i32) -> i32 {
pub fn ir_ty_variant_start(irt: &Vec<i32>, irch: &Vec<i32>, t: i32, i: i32) -> i32 {
pub fn ir_ty_variant_len(irt: &Vec<i32>, irch: &Vec<i32>, t: i32, i: i32) -> i32 {
pub fn ir_ty_variant_field(irt: &Vec<i32>, irch: &Vec<i32>, t: i32, v: i32, i: i32) -> i32 {
pub fn ir_ty_name(irt: &Vec<i32>, iss: &Vec<String>, t: i32) -> String {
pub fn ir_ty_slot_count(irt: &Vec<i32>, irch: &Vec<i32>, t: i32) -> i32 {
pub fn ir_ty_field_offsets(irt: &Vec<i32>, irch: &Vec<i32>, t: i32) -> Vec<i32> {
pub fn ir_ty_is_heap(irt: &Vec<i32>, irch: &Vec<i32>, t: i32) -> bool {
pub fn ir_ty_drop_kind(irt: &Vec<i32>, irch: &Vec<i32>, t: i32) -> i32 {
pub fn ir_ty_eq(irt: &Vec<i32>, irch: &Vec<i32>, a: i32, b: i32) -> bool {
pub fn ir_ty_to_string(irt: &Vec<i32>, irch: &Vec<i32>, iss: &Vec<String>, t: i32) -> String {
pub fn ir_ty_mangle(irt: &Vec<i32>, irch: &Vec<i32>, iss: &Vec<String>, t: i32) -> String {
pub fn ir_ins_push(ins: &mut Vec<i32>, kind: i32, dest: i32, a: i32, b: i32, c: i32, d: i32, lst: i32, llen: i32) -> i32 {
pub fn ir_ich_append(ich: &mut Vec<i32>, items: &Vec<i32>) -> i32 {
pub fn ir_ins_count(ins: &Vec<i32>) -> i32 {
pub fn ir_ins_kind(ins: &Vec<i32>, i: i32) -> i32 {
pub fn ir_ins_dest(ins: &Vec<i32>, i: i32) -> i32 {
pub fn ir_ins_a(ins: &Vec<i32>, i: i32) -> i32 {
pub fn ir_ins_b(ins: &Vec<i32>, i: i32) -> i32 {
pub fn ir_ins_c(ins: &Vec<i32>, i: i32) -> i32 {
pub fn ir_ins_d(ins: &Vec<i32>, i: i32) -> i32 {
pub fn ir_ins_lst(ins: &Vec<i32>, i: i32) -> i32 {
pub fn ir_ins_llen(ins: &Vec<i32>, i: i32) -> i32 {
pub fn ir_ins_set(ins: &mut Vec<i32>, i: i32, slot: i32, v: i32) {
pub fn ir_emit(ins: &mut Vec<i32>, kind: i32, dest: i32, a: i32, b: i32, c: i32, d: i32) {
pub fn ir_emit_const(ins: &mut Vec<i32>, dest: i32, val: i32) {
pub fn ir_emit_copy(ins: &mut Vec<i32>, dest: i32, src: i32) {
pub fn ir_emit_call(ins: &mut Vec<i32>, ich: &mut Vec<i32>, cnames: &mut Vec<String>, dest: i32, name: &str, args: &Vec<i32>) {
pub fn ir_emit_multi(ins: &mut Vec<i32>, ich: &mut Vec<i32>, kind: i32, dest: i32, a: i32, items: &Vec<i32>) {
pub fn ir_binop_str(op: i32) -> String {
pub fn ir_drop_kind_str(kind: i32) -> String {
pub fn ir_print_kind_str(kind: i32) -> String {
pub fn ir_instr_to_string(ins: &Vec<i32>, ich: &Vec<i32>, call_names: &Vec<String>, i: i32) -> String {
pub struct IrProgram {
pub fn ir_program_new(fn_names: Vec<String>, fn_meta: Vec<i32>, fnch: Vec<i32>, fn_strs: Vec<String>, ins: Vec<i32>, ich: Vec<i32>, call_names: Vec<String>, irt: Vec<i32>, irch: Vec<i32>, iss: Vec<String>, strs: Vec<String>) -> IrProgram {
pub fn ir_program_fn_count(prog: &IrProgram) -> i32 {
pub fn ir_program_fn_name(prog: &IrProgram, f: i32) -> String {
pub fn ir_program_str_count(prog: &IrProgram) -> i32 {
pub fn ir_program_str_len(prog: &IrProgram, label: &str) -> i32 {
pub fn ir_quote_str(s: &str) -> String {
pub fn ir_print(prog: &IrProgram) -> String {
```

### ferra-src/ir_lower.fer (7176 lines)
```
pub const IR_ST_NTEMPS: i32 = 0;
pub const IR_ST_NLABELS: i32 = 1;
pub const IR_ST_LINE: i32 = 2;
pub const IR_ST_COL: i32 = 3;
pub const IR_ST_ERR: i32 = 4;
pub const IR_ST_EXPR_TY: i32 = 5;
pub const IR_ST_RET_TY: i32 = 6;
pub const IR_ST_RET_PTR: i32 = 7;
pub const IR_ST_DEPTH: i32 = 8;
pub const IR_ST_EXPECTED: i32 = 9;
pub const IR_ST_CTX: i32 = 10;
pub const IR_ST_CONST_KIND: i32 = 11;
pub const IR_ST_CONST_STR: i32 = 12;
pub const IR_ST_FL_KIND: i32 = 13;
pub const IR_ST_FL_TEMP: i32 = 14;
pub const IR_ST_FL_OFF: i32 = 15;
pub const IR_ST_FL_BASE: i32 = 16;
pub const IR_ST_FL_BASETY: i32 = 17;
pub const IR_ST_FL_ROOT: i32 = 18;
pub const IR_ST_NSLOTS: i32 = 19;
pub const IR_CTX_READ: i32 = 0;
pub const IR_CTX_MOVE: i32 = 1;
pub const IR_CONST_INT: i32 = 0;
pub const IR_CONST_BOOL: i32 = 1;
pub const IR_CONST_STR: i32 = 2;
pub const IR_CONST_FAIL: i32 = -1;
pub const IR_VAR_STRIDE: i32 = 5;
pub const IR_SCOPE_STRIDE: i32 = 2;
pub const IR_LOOP_STRIDE: i32 = 4;
pub const IR_MONO_STRIDE: i32 = 3;
pub struct IrLowerResult {
pub fn ir_lower_result_new(ok: bool, err_message: String, err_file: String, err_line: i32, err_col: i32, prog: IrProgram) -> IrLowerResult {
pub fn ir_lower_to_error(r: &IrLowerResult) -> CompileError {
pub fn ir_st_new() -> Vec<i32> {
pub fn ir_err(st: &mut Vec<i32>, errs: &mut Vec<String>, msg: String) {
pub fn ir_err_msg(errs: &Vec<String>) -> String {
pub fn ir_fresh_temp(st: &mut Vec<i32>) -> i32 {
pub fn ir_fresh_temps(st: &mut Vec<i32>, n: i32) -> i32 {
pub fn ir_fresh_label(st: &mut Vec<i32>) -> i32 {
pub fn ir_alloc_for_ty(st: &mut Vec<i32>, irt: &Vec<i32>, irch: &Vec<i32>, ty: i32) -> i32 {
pub fn ir_intern(strs: &mut Vec<String>, s: &str) -> i32 {
pub fn ir_parse_int_lit(text: &str) -> i32 {
pub fn ir_const_eval(p: &Program, st: &mut Vec<i32>, strs: &mut Vec<String>, e: i32) -> i32 {
pub fn ir_ty_from_tc(info: &ProgramInfo, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, t: i32, sname: &Vec<String>, sty: &Vec<i32>) -> i32 {
pub fn ir_ty_enum_of(info: &ProgramInfo, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, name: &str, sname: &Vec<String>, sty: &Vec<i32>) -> i32 {
pub fn ir_tc_is_float(info: &ProgramInfo, t: i32) -> bool {
pub fn ir_ast_ty(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, ty: i32, sname: &Vec<String>, sty: &Vec<i32>) -> i32 {
pub fn ir_unify_ty(info: &ProgramInfo, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, decl: i32, actual: i32, tps: &Vec<String>, sub_names: &mut Vec<String>, sub_tys: &mut Vec<i32>) {
pub fn ir_unify_arg(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, ty: i32, arg_ty: i32, tps: &Vec<String>, sname: &mut Vec<String>, sty: &mut Vec<i32>) -> i32 {
pub fn ir_trunc_i32_prefix(v: &mut Vec<i32>, n: i32) -> Vec<i32> {
pub fn ir_trunc_i32(v: &mut Vec<i32>, n: i32) {
pub fn ir_trunc_str_prefix(v: &mut Vec<String>, n: i32) -> Vec<String> {
pub fn ir_trunc_str(v: &mut Vec<String>, n: i32) {
pub fn ir_var_lookup(vars: &Vec<i32>, vnames: &Vec<String>, name: &str) -> i32 {
pub fn ir_var_temp(vars: &Vec<i32>, i: i32) -> i32 {
pub fn ir_var_ty(vars: &Vec<i32>, i: i32) -> i32 {
pub fn ir_var_owned(vars: &Vec<i32>, i: i32) -> i32 {
pub fn ir_var_depth(vars: &Vec<i32>, i: i32) -> i32 {
pub fn ir_var_declare(vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &Vec<i32>, name: &str, temp: i32, ty: i32, owned: i32) {
pub fn ir_var_mark_moved(vars: &mut Vec<i32>, vnames: &Vec<String>, irt: &Vec<i32>, irch: &Vec<i32>, name: &str) {
pub fn ir_var_set_owned(vars: &mut Vec<i32>, i: i32, owned: i32) {
pub fn ir_scope_push(scopes: &mut Vec<i32>, vars: &Vec<i32>, depth: i32) {
pub fn ir_scope_depth(scopes: &Vec<i32>) -> i32 {
pub fn ir_emit_copy_value(ins: &mut Vec<i32>, dest: i32, src: i32, ty: i32, irt: &Vec<i32>, irch: &Vec<i32>) {
pub fn ir_emit_drop_value(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, cnames: &mut Vec<String>, src: i32, ty: i32) {
pub fn ir_emit_drop_payload_if_tag(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, cnames: &mut Vec<String>, src: i32, tag: i32, live_tag: i32, payload_ty: i32) {
pub fn ir_emit_drop_enum_payload_if_tag(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, cnames: &mut Vec<String>, src: i32, tag: i32, live_tag: i32, fields: &Vec<i32>) {
pub fn ir_drop_scopes_above(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, cnames: &mut Vec<String>, vars: &Vec<i32>, scopes: &Vec<i32>, depth: i32, except: i32) {
pub fn ir_emit_return(st: &mut Vec<i32>, ins: &mut Vec<i32>, src: i32, ty: i32, irt: &Vec<i32>, irch: &Vec<i32>) {
pub fn ir_call_arg_temp(st: &mut Vec<i32>, ins: &mut Vec<i32>, t: i32, ty: i32, irt: &Vec<i32>, irch: &Vec<i32>) -> i32 {
pub fn ir_emit_call_with_ret(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, cnames: &mut Vec<String>, name: &str, args: &Vec<i32>, ret_ty: i32, irt: &Vec<i32>, irch: &Vec<i32>) -> i32 {
pub fn ir_const_val(st: &mut Vec<i32>, ins: &mut Vec<i32>, v: i32) -> i32 {
pub fn ir_call_runtime(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, cnames: &mut Vec<String>, name: &str, args: &Vec<i32>) -> i32 {
pub fn ir_call_runtime_0(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, cnames: &mut Vec<String>, name: &str) -> i32 {
pub fn ir_call_runtime_1(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, cnames: &mut Vec<String>, name: &str, a: i32) -> i32 {
pub fn ir_call_runtime_2(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, cnames: &mut Vec<String>, name: &str, a: i32, b: i32) -> i32 {
pub fn ir_call_runtime_3(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, cnames: &mut Vec<String>, name: &str, a: i32, b: i32, c: i32) -> i32 {
pub fn ir_fn_ret_ty(fmeta: &Vec<i32>, fi: i32) -> i32 {
pub fn ir_fn_param_ty(fmeta: &Vec<i32>, fch: &Vec<i32>, fi: i32, i: i32) -> i32 {
pub fn ir_coerce_vec_ptr_to_slice(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, cnames: &mut Vec<String>, t: i32, ty: i32, irt: &Vec<i32>, irch: &Vec<i32>) -> i32 {
pub fn ir_is_ref_vec(irt: &Vec<i32>, ty: i32) -> bool {
pub fn ir_ref_vec_slice(irt: &mut Vec<i32>, ty: i32) -> i32 {
pub fn ir_lower_expr_ctx(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, e: i32, ctx: i32) -> i32 {
pub fn ir_lower_expr_read(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, e: i32) -> i32 {
pub fn ir_lower_expr_move(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, e: i32) -> i32 {
pub fn ir_with_expected(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, e: i32, ctx: i32, expected: i32) -> i32 {
pub fn ir_fn_lookup(fnames: &Vec<String>, name: &str) -> i32 {
pub fn ir_gen_lookup(gnames: &Vec<String>, name: &str) -> i32 {
pub fn ir_const_lookup(p: &Program, st: &mut Vec<i32>, strs: &mut Vec<String>, name: &str) -> i32 {
pub fn ir_lower_fn(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, fn_root: i32, fn_idx: i32) {
pub fn ir_lower_block(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, list_start: i32, list_len: i32, ctx: i32) -> i32 {
pub fn ir_lower_block_stmts(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, list_start: i32, list_len: i32, ctx: i32) -> i32 {
pub fn ir_lower_stmt(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, stmt: i32) {
pub fn ir_lower_expr(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, e: i32) -> i32 {
pub fn ir_lower_ident(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, e: i32) -> i32 {
pub fn ir_split_path(s: &str) -> Vec<String> {
pub fn ir_lower_binary(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, op: i32, left: i32, right: i32) -> i32 {
pub fn ir_lower_if(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, cond: i32, then_start: i32, then_len: i32, else_e: i32, ctx: i32) -> i32 {
pub fn ir_lower_for(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, var: &str, iter: i32, body_start: i32, body_len: i32) -> i32 {
pub fn ir_lower_for_iter(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, var: &str, iter: i32, body_start: i32, body_len: i32) -> i32 {
pub fn ir_root_var_name(p: &Program, e: i32) -> String {
pub fn ir_field_loc(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, base: i32, name: &str) {
pub fn ir_load_field_value(st: &mut Vec<i32>, ins: &mut Vec<i32>, irt: &Vec<i32>, irch: &Vec<i32>) -> i32 {
pub fn ir_drop_field_value(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, cnames: &mut Vec<String>) {
pub fn ir_store_field_value(st: &mut Vec<i32>, ins: &mut Vec<i32>, src: i32, irt: &Vec<i32>, irch: &Vec<i32>) {
pub fn ir_lower_field(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, e: i32) -> i32 {
pub fn ir_lower_store(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, target: i32, src: i32) {
pub fn ir_lower_place_load(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, target: i32) -> i32 {
pub fn ir_lower_index_addr(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, e: i32) -> i32 {
pub fn ir_lower_index(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, e: i32) -> i32 {
pub fn ir_lower_ref(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, e: i32, mutable: i32) -> i32 {
pub fn ir_lower_struct_lit(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, e: i32) -> i32 {
pub fn ir_lower_tuple_lit(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, list_start: i32, list_len: i32) -> i32 {
pub fn ir_lower_array_lit(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, list_start: i32, list_len: i32) -> i32 {
pub fn ir_lower_try(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, inner: i32) -> i32 {
pub fn ir_format_walk(p: &Program, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, fmt: &str, arg_temps: &Vec<i32>, arg_tys: &Vec<i32>, stderr: i32, for_format: i32, result: i32) -> i32 {
pub fn ir_lower_print(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, list_start: i32, list_len: i32, no_newline: i32, stderr: i32) {
pub fn ir_format_placeholders(fmt: &str) -> i32 {
pub fn ir_lower_format(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, list_start: i32, list_len: i32) -> i32 {
pub fn ir_append_str(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, cnames: &mut Vec<String>, result: i32, piece: i32) {
pub fn ir_concat_into(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, cnames: &mut Vec<String>, a: i32, b: i32) -> i32 {
pub fn ir_lower_len(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, base: i32) -> i32 {
pub fn ir_lower_push(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, base: i32, list_start: i32, list_len: i32) -> i32 {
pub fn ir_lower_push_str(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, base: i32, list_start: i32, list_len: i32) -> i32 {
pub fn ir_lower_str_method(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, base: i32, name: &str, list_start: i32, list_len: i32) -> i32 {
pub fn ir_lower_trim(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, cnames: &mut Vec<String>, bt: i32, name: &str) -> i32 {
pub fn ir_is_ws(st: &mut Vec<i32>, ins: &mut Vec<i32>, ch: i32) -> i32 {
pub fn ir_lower_split(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, cnames: &mut Vec<String>, bt: i32, pat: i32) -> i32 {
pub fn ir_lower_call(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, e: i32) -> i32 {
pub fn ir_lower_vec_macro(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, e: i32, list_start: i32, list_len: i32) -> i32 {
pub fn ir_emit_tag_test(st: &mut Vec<i32>, ins: &mut Vec<i32>, tag: i32, variant_tag: i32, label: i32) {
pub fn ir_option_result_variant(irt: &Vec<i32>, sty: i32, name: &str) -> i32 {
pub fn ir_option_result_payload(irt: &Vec<i32>, sty: i32, name: &str) -> i32 {
pub fn ir_enum_arm_payload(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, irt: &Vec<i32>, irch: &Vec<i32>, sty: i32, arm_pat: i32) -> String {
pub fn ir_short_name(path: &str) -> String {
pub fn ir_lower_match(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, scrut: i32, lst: i32, llen: i32, ctx: i32) -> i32 {
pub fn ir_lower_match_enum(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, stemp: i32, sty_ty: i32, scrut: i32, lst: i32, llen: i32, ctx: i32) -> i32 {
pub fn ir_lower_match_user_enum(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, stemp: i32, sty_ty: i32, scrut: i32, lst: i32, llen: i32, ctx: i32) -> i32 {
pub fn ir_lower_match_composite(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, stemp: i32, sty_ty: i32, scrut: i32, lst: i32, llen: i32, ctx: i32) -> i32 {
pub fn ir_is_enum_variant_call(p: &Program, info: &ProgramInfo, name: &str) -> bool {
pub fn ir_lower_some_ok_err(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, lst: i32, llen: i32, name: &str) -> i32 {
pub fn ir_lower_enum_new(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, e: i32, lst: i32, llen: i32, name: &str) -> i32 {
pub fn ir_lower_generic_call(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, e: i32, lst: i32, llen: i32, name: &str) -> i32 {
pub const IR_MAP_BUCKETS_OFF: i32 = 8;
pub const IR_MAP_KEYS_OFF: i32 = 16;
pub const IR_MAP_VALS_OFF: i32 = 24;
pub const IR_MAP_NEXT_OFF: i32 = 32;
pub const IR_MAP_LIVE_OFF: i32 = 40;
pub const IR_MAP_LEN_OFF: i32 = 48;
pub const IR_MAP_CAP_OFF: i32 = 56;
pub const IR_MAP_INIT_CAP: i32 = 16;
pub fn ir_map_load(st: &mut Vec<i32>, ins: &mut Vec<i32>, map: i32, off: i32) -> i32 {
pub fn ir_map_store(st: &mut Vec<i32>, ins: &mut Vec<i32>, map: i32, off: i32, src: i32) {
pub fn ir_map_vec_load(st: &mut Vec<i32>, ins: &mut Vec<i32>, vec: i32, idx: i32) -> i32 {
pub fn ir_map_vec_store(st: &mut Vec<i32>, ins: &mut Vec<i32>, vec: i32, idx: i32, src: i32) {
pub fn ir_map_vec_push(st: &mut Vec<i32>, ins: &mut Vec<i32>, map: i32, off: i32, elem: i32) {
pub fn ir_map_hash(st: &mut Vec<i32>, ins: &mut Vec<i32>, key: i32) -> i32 {
pub fn ir_map_bucket(st: &mut Vec<i32>, ins: &mut Vec<i32>, map: i32, key: i32) -> i32 {
pub fn ir_map_find(st: &mut Vec<i32>, ins: &mut Vec<i32>, map: i32, key: i32) -> i32 {
pub fn ir_map_new_cap(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &Vec<i32>, irch: &Vec<i32>, cap: i32) -> i32 {
pub fn ir_map_new(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &Vec<i32>, irch: &Vec<i32>, vty: i32) -> i32 {
pub fn ir_map_rehash(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, cnames: &mut Vec<String>, map: i32, val_ty: i32) {
pub fn ir_map_insert(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, cnames: &mut Vec<String>, map: i32, key: i32, val: i32, val_ty: i32) {
pub fn ir_map_get(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, cnames: &mut Vec<String>, map: i32, key: i32, val_ty: i32) -> i32 {
pub fn ir_map_contains(st: &mut Vec<i32>, ins: &mut Vec<i32>, map: i32, key: i32) -> i32 {
pub fn ir_map_remove(st: &mut Vec<i32>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, cnames: &mut Vec<String>, map: i32, key: i32, val_ty: i32) -> i32 {
pub fn ir_lower_map_method(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, base: i32, name: &str, lst: i32, llen: i32) -> i32 {
pub fn ir_lower_contains(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, ins: &mut Vec<i32>, ich: &mut Vec<i32>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, strs: &mut Vec<String>, cnames: &mut Vec<String>, vars: &mut Vec<i32>, vnames: &mut Vec<String>, scopes: &mut Vec<i32>, loops: &mut Vec<i32>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groots: &Vec<i32>, gnames: &Vec<String>, mqueue: &mut Vec<i32>, mch: &mut Vec<i32>, mnames: &mut Vec<String>, sname: &Vec<String>, sty: &Vec<i32>, base: i32, lst: i32, llen: i32) -> i32 {
pub fn ir_lower_fail(errs: &Vec<String>, file: &str, line: i32, col: i32) -> IrLowerResult {
pub fn ir_register_fn(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, fn_root: i32, sname: &Vec<String>, sty: &Vec<i32>) -> i32 {
pub fn ir_register_mono(p: &Program, info: &ProgramInfo, st: &mut Vec<i32>, errs: &mut Vec<String>, irt: &mut Vec<i32>, irch: &mut Vec<i32>, iss: &mut Vec<String>, fmeta: &mut Vec<i32>, fch: &mut Vec<i32>, fnames: &mut Vec<String>, fstrs: &mut Vec<String>, groot: i32, sub_names: &Vec<String>, sub_tys: &Vec<i32>, mono_name: &str) -> i32 {
pub fn ir_lower(p: &Program, info: &ProgramInfo) -> IrLowerResult {
```

### ferra-src/ir_opt.fer (296 lines)
```
pub fn ir_opt_const_binop(op: i32, l: i32, r: i32) -> i32 {
pub fn ir_opt_binop_foldable(op: i32, r: i32) -> bool {
pub fn ir_opt_copy_i32(v: &Vec<i32>) -> Vec<i32> {
pub fn ir_opt_copy_str(v: &Vec<String>) -> Vec<String> {
pub fn ir_optimise(prog: &IrProgram) -> IrProgram {
```

### ferra-src/codegen_x86.fer (590 lines)
```
pub const X86_RAX: i32 = 0;
pub const X86_RCX: i32 = 1;
pub const X86_RDX: i32 = 2;
pub const X86_RBX: i32 = 3;
pub const X86_RSP: i32 = 4;
pub const X86_RBP: i32 = 5;
pub const X86_RSI: i32 = 6;
pub const X86_RDI: i32 = 7;
pub const X86_R8: i32 = 8;
pub const X86_R9: i32 = 9;
pub const X86_R10: i32 = 10;
pub const X86_R12: i32 = 12;
pub const X86_R13: i32 = 13;
pub const X86_R14: i32 = 14;
pub const X86_CC_JB: i32 = 130;
pub const X86_CC_JAE: i32 = 131;
pub const X86_CC_JE: i32 = 132;
pub const X86_CC_JNE: i32 = 133;
pub const X86_CC_JBE: i32 = 134;
pub const X86_CC_JA: i32 = 135;
pub const X86_CC_JS: i32 = 136;
pub const X86_CC_JNS: i32 = 137;
pub const X86_CC_JLE: i32 = 142;
pub const X86_BASE: i32 = 4194304;
pub const X86_TEXT_OFF: i32 = 128;
pub const X86_FX_CODE: i32 = 0;
pub const X86_FX_DATA: i32 = 1;
pub const X86_FX_LABEL: i32 = 2;
pub const X86_FX_LOCAL: i32 = 3;
pub fn x86_rex(w: i32, r: i32, b: i32) -> i32 {
pub fn x86_modrm(mode: i32, reg: i32, rm: i32) -> i32 {
pub fn x86_slot_disp(t: i32) -> i32 {
pub fn x86_b(code: &mut Vec<i32>, v: i32) {
pub fn x86_raw(code: &mut Vec<i32>, bs: &Vec<i32>) {
pub fn x86_u32(code: &mut Vec<i32>, v: i32) {
pub fn x86_u64(code: &mut Vec<i32>, v: i32) {
pub fn x86_put_u32_at(code: &mut Vec<i32>, pos: i32, v: i32) {
pub fn x86_syscall(code: &mut Vec<i32>) {
pub fn x86_ret(code: &mut Vec<i32>) {
pub fn x86_sym_find(names: &Vec<String>, offs: &Vec<i32>, name: &str) -> i32 {
pub fn x86_sym_add(names: &mut Vec<String>, offs: &mut Vec<i32>, code: &Vec<i32>, name: &str) {
pub fn x86_label_find(fns: &Vec<i32>, ids: &Vec<i32>, offs: &Vec<i32>, f: i32, label: i32) -> i32 {
pub fn x86_label_add(fns: &mut Vec<i32>, ids: &mut Vec<i32>, offs: &mut Vec<i32>, code: &Vec<i32>, f: i32, label: i32) {
pub fn x86_local_find(names: &Vec<String>, offs: &Vec<i32>, name: &str) -> i32 {
pub fn x86_local_add(names: &mut Vec<String>, offs: &mut Vec<i32>, code: &Vec<i32>, name: &str) {
pub fn x86_data_find(names: &Vec<String>, offs: &Vec<i32>, name: &str) -> i32 {
pub fn x86_fixup_add(code: &mut Vec<i32>, fx_pos: &mut Vec<i32>, fx_kind: &mut Vec<i32>, fx_name: &mut Vec<String>, fx_fn: &mut Vec<i32>, fx_label: &mut Vec<i32>, kind: i32, name: &str, f: i32, label: i32) {
pub fn x86_push_reg(code: &mut Vec<i32>, reg: i32) {
pub fn x86_pop_reg(code: &mut Vec<i32>, reg: i32) {
pub fn x86_mov_imm32_reg(code: &mut Vec<i32>, reg: i32, imm: i32) {
pub fn x86_mov_imm64_reg(code: &mut Vec<i32>, reg: i32, imm: i32) {
pub fn x86_rr(code: &mut Vec<i32>, op1: i32, op2: i32, reg: i32, rm: i32) {
pub fn x86_reg_op(code: &mut Vec<i32>, op1: i32, op2: i32, ext: i32, reg: i32) {
pub fn x86_imm8_reg(code: &mut Vec<i32>, ext: i32, reg: i32, imm: i32) {
pub fn x86_shift_imm8(code: &mut Vec<i32>, ext: i32, reg: i32, imm: i32) {
pub fn x86_shift_cl(code: &mut Vec<i32>, ext: i32, reg: i32) {
pub fn x86_mem_rbp(code: &mut Vec<i32>, op1: i32, op2: i32, reg: i32, disp: i32) {
pub fn x86_mem_base(code: &mut Vec<i32>, op1: i32, op2: i32, reg: i32, base: i32, disp: i32) {
pub fn x86_movzbq_indexed(code: &mut Vec<i32>, dst: i32, base: i32) {
pub fn x86_movzbq_base(code: &mut Vec<i32>, dst: i32, base: i32) {
pub fn x86_lea_rip(code: &mut Vec<i32>, fx_pos: &mut Vec<i32>, fx_kind: &mut Vec<i32>, fx_name: &mut Vec<String>, fx_fn: &mut Vec<i32>, fx_label: &mut Vec<i32>, reg: i32, symbol: &str) {
pub fn x86_store_rip(code: &mut Vec<i32>, fx_pos: &mut Vec<i32>, fx_kind: &mut Vec<i32>, fx_name: &mut Vec<String>, fx_fn: &mut Vec<i32>, fx_label: &mut Vec<i32>, reg: i32, symbol: &str) {
pub fn x86_load_rip(code: &mut Vec<i32>, fx_pos: &mut Vec<i32>, fx_kind: &mut Vec<i32>, fx_name: &mut Vec<String>, fx_fn: &mut Vec<i32>, fx_label: &mut Vec<i32>, reg: i32, symbol: &str) {
pub fn x86_call_sym(code: &mut Vec<i32>, fx_pos: &mut Vec<i32>, fx_kind: &mut Vec<i32>, fx_name: &mut Vec<String>, fx_fn: &mut Vec<i32>, fx_label: &mut Vec<i32>, name: &str) {
pub fn x86_jmp_code(code: &mut Vec<i32>, fx_pos: &mut Vec<i32>, fx_kind: &mut Vec<i32>, fx_name: &mut Vec<String>, fx_fn: &mut Vec<i32>, fx_label: &mut Vec<i32>, name: &str) {
pub fn x86_jmp_label(code: &mut Vec<i32>, fx_pos: &mut Vec<i32>, fx_kind: &mut Vec<i32>, fx_name: &mut Vec<String>, fx_fn: &mut Vec<i32>, fx_label: &mut Vec<i32>, f: i32, label: i32) {
pub fn x86_jcc_label(code: &mut Vec<i32>, fx_pos: &mut Vec<i32>, fx_kind: &mut Vec<i32>, fx_name: &mut Vec<String>, fx_fn: &mut Vec<i32>, fx_label: &mut Vec<i32>, cc: i32, f: i32, label: i32) {
pub fn x86_jcc_code(code: &mut Vec<i32>, fx_pos: &mut Vec<i32>, fx_kind: &mut Vec<i32>, fx_name: &mut Vec<String>, fx_fn: &mut Vec<i32>, fx_label: &mut Vec<i32>, cc: i32, name: &str) {
pub fn x86_jmp_local(code: &mut Vec<i32>, fx_pos: &mut Vec<i32>, fx_kind: &mut Vec<i32>, fx_name: &mut Vec<String>, fx_fn: &mut Vec<i32>, fx_label: &mut Vec<i32>, name: &str) {
pub fn x86_jcc_local(code: &mut Vec<i32>, fx_pos: &mut Vec<i32>, fx_kind: &mut Vec<i32>, fx_name: &mut Vec<String>, fx_fn: &mut Vec<i32>, fx_label: &mut Vec<i32>, cc: i32, name: &str) {
pub fn x86_mov_reg_to_slot(code: &mut Vec<i32>, reg: i32, t: i32) {
pub fn x86_mov_slot_to_reg(code: &mut Vec<i32>, t: i32, reg: i32) {
pub fn x86_patch_fixups(code: &mut Vec<i32>, fx_pos: &Vec<i32>, fx_kind: &Vec<i32>, fx_name: &Vec<String>, fx_fn: &Vec<i32>, fx_label: &Vec<i32>, sym_names: &Vec<String>, sym_off: &Vec<i32>, lab_fn: &Vec<i32>, lab_id: &Vec<i32>, lab_off: &Vec<i32>, loc_names: &Vec<String>, loc_off: &Vec<i32>, data_names: &Vec<String>, data_off: &Vec<i32>, text_vaddr: i32, data_vaddr: i32) -> i32 {
```

### ferra-src/codegen_elf.fer (118 lines)
```
pub fn elf_base() -> i32 {
pub fn elf_text_off() -> i32 {
pub fn elf_entry() -> i32 {
pub fn elf_put_u16(out: &mut Vec<i32>, off: i32, v: i32) {
pub fn elf_put_u32(out: &mut Vec<i32>, off: i32, v: i32) {
pub fn elf_put_u64(out: &mut Vec<i32>, off: i32, v: i32) {
pub fn elf_write(text: &Vec<i32>, rodata: &Vec<i32>) -> Vec<i32> {
```

### ferra-src/codegen_runtime.fer (1308 lines)
```
pub fn runtime_drop_helper(kind: i32) -> String {
pub fn runtime_print_helper(kind: i32) -> String {
pub fn runtime_alloc(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_free(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_realloc(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_write_i64(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_write_bool(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_write_str(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_str_eq(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_panic(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>, sym: &str, data: &str, len: i32) {
pub fn runtime_string_from(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_box_new(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_drop_string(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_drop(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>, sym: &str, done: &str) {
pub fn runtime_vec_new(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_vec_push(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_slice_new(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_slice_of_array(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_enum_new(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_drop_vec_string(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_string_from_cstr(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_string_from_bytes(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_str_concat(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_str_slice(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_string_from_char(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_int_to_string(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_bool_to_string(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_str_contains(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_str_find(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_path_to_cstr(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_write_to_string(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_write_bytes(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_set_executable(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_args(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_read_to_string(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
pub fn runtime_emit(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, ln: &mut Vec<String>, lo: &mut Vec<i32>) {
```

### ferra-src/codegen_codegen.fer (903 lines)
```
pub struct CodegenResult {
pub fn codegen_result_new(ok: bool, err_message: String, err_file: String, err_line: i32, err_col: i32, bytes: Vec<i32>) -> CodegenResult {
pub fn codegen_result_ok(bytes: Vec<i32>) -> CodegenResult {
pub fn codegen_empty_bytes() -> Vec<i32> {
pub fn codegen_result_err(message: String, file: String, line: i32, col: i32) -> CodegenResult {
pub fn codegen_arg_reg(i: i32) -> i32 {
pub fn codegen_rodata_str(rodata: &mut Vec<i32>, s: &str) {
pub fn codegen_rodata_lenpref(rodata: &mut Vec<i32>, s: &str) {
pub fn codegen_data_add(names: &mut Vec<String>, offs: &mut Vec<i32>, rodata: &Vec<i32>, name: &str) {
pub fn codegen_build_rodata(strs: &Vec<String>, rodata: &mut Vec<i32>, data_names: &mut Vec<String>, data_off: &mut Vec<i32>) {
pub fn codegen_emit_call(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, name: &str, args: &Vec<i32>) {
pub fn codegen_emit_bin(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, dest: i32, op: i32, lhs: i32, rhs: i32) {
pub fn codegen_emit_instr(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, labf: &mut Vec<i32>, labi: &mut Vec<i32>, labo: &mut Vec<i32>, ins: &Vec<i32>, ich: &Vec<i32>, call_names: &Vec<String>, strs: &Vec<String>, f: i32, row: i32) {
pub fn codegen_emit_fn(code: &mut Vec<i32>, fp: &mut Vec<i32>, fk: &mut Vec<i32>, fnm: &mut Vec<String>, ff: &mut Vec<i32>, fl: &mut Vec<i32>, sn: &mut Vec<String>, so: &mut Vec<i32>, labf: &mut Vec<i32>, labi: &mut Vec<i32>, labo: &mut Vec<i32>, ins: &Vec<i32>, ich: &Vec<i32>, call_names: &Vec<String>, strs: &Vec<String>, fn_names: &Vec<String>, fn_meta: &Vec<i32>, fnch: &Vec<i32>, f: i32) {
pub fn codegen_emit(prog: &IrProgram) -> CodegenResult {
```
