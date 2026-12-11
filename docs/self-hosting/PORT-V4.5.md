# Ferra v4.5 — Port verification (unit tests)

> v4.5 adds `#[test]` + `ferra test`, `assert!`/`assert_eq!`, and
> the `std::process::run_capture` builtin to **both** compilers.
> Design: `docs/design/V4.5.md` (semantics frozen before
> implementation; design commit `fa3d741`, Rust implementation
> `9b1c366`, Ferra-written port `233dc06`).

## What was ported

| Area | Ferra-written compiler (`ferra-src-clean/`) |
|---|---|
| `#[test]` parsing/validation | `parser_parser.fer`: attribute run parses `#[test]` beside `#[cfg(...)]`; duplicate/arguments/unknown attributes, non-fn kinds, `unsafe`/`async`, generic/params/non-unit return, same-file collisions (test-`main` exempt), reserved `__ferra_test__` prefix — same diagnostics as Rust; test renamed to the reserved internal name |
| Loader | `modules_loader.fer`: per-root test retention (normal load drops tests; `ferra test`/LSP keep them; dependency roots never), `loader_is_test_name`/`loader_strip_test_name`, `program_harness` (drop normal `main` + other tests, rename chosen test to `main` via a fresh interned string) |
| Typecheck/borrowck | `types_typecheck.fer`, `borrowck_borrowck.fer`: `assert!`/`assert_eq!` typing (bool condition, `==` comparability, optional string-literal message), `run_capture` typing + freestanding rejection; all arguments read-only, never moved |
| IR | `ir_lower.fer`: `assert!`/`assert_eq!` lowering (operands once, borrowed; message only on failure; left/right failure output; freestanding template halt), `run_capture` call |
| Runtime | `codegen_runtime.fer`: `ferra_process_run_capture` (fork/execve/wait4, merged capture file, `128 + signal`, exec failure 127) mirroring the Rust ELF helper |
| Driver | `driver.fer`: `ferra test` — single-file and package (library + binaries, modules, `--bin`, `-p`/`--workspace`, feature flags, substring filter), per-test harness compile + execute via `run_capture`, exact report format, exit codes 0/1/2, help text |
| Formatter | no change needed: generic attribute layout already puts `#[test]` on its own line above the fn, order/comments preserved, idempotent (golden pair `tests/fmt/test_attr.*` verified under stage-3) |
| LSP | `lsp_lsp.fer` loads with tests kept (own library included); `analysis_analysis.fer` strips the marker for symbol names/qualified names and excludes test fns from completion-visible and pub-item lists |

## What was checked (2026-12-11, measured in-run)

| Check | Result |
|---|---|
| `cargo test --release --no-fail-fast -- --test-threads=1` | **617 passed** = 534 unit + 83 integration (crypto 12, tls 23, lsp_sessions 17, http 9, ui 9, registry 7, dns 2, json 2, regex 2). First run: `crypto_basic` hit its 31 s fixture timeout under load; rerun green. `CARGO_BUILD_JOBS=2` OOM-killed the release build on this cell; `CARGO_BUILD_JOBS=1` used |
| New fixtures, Rust + port-stage3 | `tests/test_pass.fer` 2 passed; `test_fail.fer` 1 passed/3 failed (assert, assert_eq, panic) exact report; `test_none.fer` 0 tests exit 0; `test_compile_error.fer` exit 1 under `ferra test`, exit 0 under `ferra check`; `test_excluded.fer` normal build runs `normal main`, marker string absent from binary; `process_capture.fer` codes 0/127, capture `hello-child`; filter, package lib+module+bin, `--features extra`, `--bin`, usage errors — all identical via the e2e harness |
| Signal death (manual, both compilers) | null-pointer write in a test: `FAILED`, `(no output)`, `exit code: 139`, other test still reported, exit 1 |
| `--emit-asm` | Rust `ferra test --emit-asm` passes (harness `.s` left beside the harness, per design); Ferra-written compiler rejects `--emit-asm` as for `build` |
| Port e2e harness (`check_port_e2e.sh`, FERRA_BIN=port-stage3) | **175/175** (25 new v4.5 cases; 3 diagnostic cases compare message+exit only — location format differs between compilers, pre-existing) |
| LSP harness (`check_lsp.sh`, port-stage3) | **144/144** (7 new `unittest.*` cases: no diagnostics, document symbols `[add, adds, main]`, hover without marker, completion includes helper/excludes test, broken test diagnosed). Same harness against the Rust server: the 7 `unittest.*` cases pass; 4 pre-existing unrelated failures (`completion.enum-variants`, `completion.dot-dotted`, `refs.cross-file`, `docsym.make-point-no-children`) — the harness is written for the Ferra-written server |
| Gates under port-stage3 | fib `55`, wc `4 13 75`, package wc `4 13 75`, threads_spawn `5050`, threads_mutex `4000`, channels_mpsc `1000`, channels_pipeline `110`, threads_alloc `22000 22000` (also `--emit-asm` under Rust) |
| Re-bootstrap before bump | stage-2 == stage-3 byte-identical (`cmp` exit 0), 5,557,145 bytes, SHA-256 `f6262efcfcfa2132abbd0ee2f4167214cd2339a3afe1f9b5e5344905e7d4ca`, reports `ferra 4.4.0` |
| Re-bootstrap after 4.5.0 bump | stage-2 == stage-3 byte-identical (`cmp` exit 0), 5,557,145 bytes, SHA-256 `32bf7c4b8344af32ddca41256910c939d05c1ecadd81e915443f82dfaca99c41`, reports `ferra 4.5.0` |
| Release binary | `release/ferra-4.5.0-linux-x86_64`, 6,098,080 bytes, SHA-256 `21f774ed5e0ff5284f6110d08aa472e05f40188030ace1f9b5e5344905e7d4ca`, `--version` → `ferra 4.5.0` |
| Warnings | Rust release build emits 32 warnings (pre-existing dead-code/unused; not warning-free, not claimed) |
| `ferra fmt --check` | clean on the new fixtures; the `ferra-src-clean/*.fer` compiler sources are not fmt-clean (pre-existing, untouched files behave the same) |

## Deviations from the Rust compiler (documented, not silent)

- **Harness argv:** `run_capture` always passes one argument, so a
  harness run by the Ferra-written driver sees one empty argv entry
  (`std::env::args()` length 2) that the Rust driver does not pass.
  Observable only if a test reads its arguments.
- **Streams:** the Ferra-written driver prints errors/notices on
  stdout (existing convention); test reports are stdout in both.
  `ferra.lock updated` is stdout in both.
- **Workspace compile errors:** both drivers continue to the next
  workspace member after a member fails (test failure or compile
  error) and stop only on usage errors (exit 2); within one
  package a compile error stops that package. The design text is
  aligned to this in `docs/design/V4.5.md` outcome notes.
- **`--target windows-x86_64`/`macos-*` for `ferra test`:** the
  Ferra-written driver rejects the target at flag parsing with its
  supported-target message (exit 2); Rust parses it and then
  rejects with the linux-only `ferra test` message (exit 2).
- Diagnostic location formats differ (pre-existing), e.g. parse
  errors `at <line>:<col> in <path>` (Rust) vs
  `at <path>:<line>:<col>` (Ferra-written).
