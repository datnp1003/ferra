# PORT-V4.10 — stdlib batch in both compilers

Date: 2026-12-16. Design: `docs/design/V4.10.md`.
Version: 4.10.0 (not yet released; Dat creates releases).

## What landed

- String: `String::new`, `String::with_capacity(n)`,
  `s.capacity()`, `s.reserve(additional)`, `s.push_byte(b)`.
  `push` / `push_str` / `+=` / `format!` accumulation now use
  amortized append helpers (`ferra_str_append`,
  `ferra_str_append_byte`): in place when capacity allows,
  geometric growth `max(2*len, len+additional, 16)` otherwise.
  Capacity is derived from the allocator block size at
  `[data - 16]` (usable bytes = stored - 16); no layout change.
- Vec: `pop() -> Option<T>`, `insert`, `remove`,
  `swap_remove`, `truncate`, `clear`, `capacity`, `reserve`,
  and `sort_by(cmp)` with a bare `fn(&T, &T) -> i32`
  comparator (stable bottom-up merge sort generated in IR).
- String slicing: `s[a..b]` and `&s[a..b]` on `String`/`&str`
  produce a bounds-checked owned `String` copy of the byte
  range (panic exit 101 out of bounds; may split UTF-8).
  Previously this did not compile despite SPEC listing it.
- LICM fix: a definition whose destination temp is
  address-taken is no longer hoisted out of a loop containing
  a barrier. This fixed stale struct-literal scalar fields
  when a fresh struct was built each iteration after the
  previous one was passed `&mut` to a function
  (`tests/struct_loop_stale.fer`).

Both compilers: Rust (`src/elf.rs`, `src/codegen.rs`,
`src/arm64_emit.rs`, `src/ir.rs`, `src/typecheck.rs`,
`src/borrowck.rs`, `src/expand.rs`, `src/analysis.rs`,
`src/opt.rs`) and Ferra-written (`ferra-src-clean/`
`codegen_runtime.fer`, `ir_lower.fer`, `ir_opt.fer`,
`types_typecheck.fer`, `borrowck_borrowck.fer`,
`expand_expand.fer`, `analysis_analysis.fer`, `driver.fer`
version strings).

## Measured gates (2026-12-16)

- String push performance, 200,000 x `s.push('a')`:
  15.157 s before -> 0.002 s after (same machine, release
  4.9.0 binary before, debug 4.10.0 binary after).
- `cargo test`: bin suite 564 passed / 0 failed;
  integration suites run serially (`--test-threads=1`) all
  green: crypto 12, dns 2, http 9, json 2, lsp 17, regex 2,
  registry 8, tls 23, ui 9 (84 total). One parallel full run
  hit an OOM kill in `crypto_e2e`; the suite passes serially.
- New fixtures `tests/stdlib_batch.fer` and
  `tests/struct_loop_stale.fer` pass under the Rust compiler,
  stage-1, and stage-2; `tests/fib.fer` under stage-2
  prints 55.
- Re-bootstrap: stage-1 (Rust-built) builds stage-2,
  stage-2 builds stage-3; `cmp` stage-2 vs stage-3
  byte-identical, 6,698,888 bytes,
  SHA-256 `3e66d560c400013b08527014fb10127532f27a33124abce33b9ecedd92cc0890`.
  Stage-2 reports `ferra 4.10.0`.

## Known limits

- `capacity()` is not available on `&str` (no allocator
  header); `reserve`/`push_byte` need an owned `String`
  mutable place, not `&mut String`.
- No `String::clear`/`truncate`/`pop` in this batch.
- `Vec::truncate`/`clear` frees `String` elements; other
  heap element types (e.g. `Vec<Vec<T>>`, `Box<T>`) may leak
  inner buffers.
- String slicing is a copy, not a borrowed view, and byte
  ranges may split UTF-8.
- ARM64 helpers are emitted by the same design but were not
  executed on ARM64 hardware in this run.
