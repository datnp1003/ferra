# Ferra — Project Plan

Living plan for the Ferra programming language. All docs in English.
Updated: 2026-12-16. Current version: **4.11.0** (gaps batch: Windows CI stub, `HashMap::entries`, ui widgets, `std::time`/`std::io` on Windows + macOS ARM64, closures; not yet released; v4.10.1/v4.10.0 also unreleased, v4.9.0 released).
v3.1.0 was released 2026-12-10 (freestanding mode, raw pointers,
inline asm, `volatile`); v3.2.0 adds concurrency complete
(atomics, `sleep`/`yield_now`, scoped threads, channel
`try_send`/`try_recv`/`select`/unbounded, `Mutex::try_lock`,
futex Mutex) + the `std::net` port to the Ferra-written compiler
(TCP only; implemented + ported + verified 2026-12-10, not yet
released — see below).

## What Ferra is

A memory-safe, no-GC programming language compiling straight to machine code
(Linux x86-64 ELF, no LLVM, no `as`/`ld`). Rust-like syntax, ownership +
simplified borrow checker, no null, no raw pointers in safe code.
Compiler written in Rust first, then self-hosted in Ferra (stage-1 → 2 → 3).

## Verified state (2026-12-15)

- **`std::net` on Windows x86-64 (Winsock) implemented +
  structural-verified locally (2026-12-17, Dat's order so
  FerBrowser can build as `.exe`; not pushed/released):**
  full current API (TCP/UDP, IPv4+IPv6, shutdown, try_clone,
  timeouts, non-blocking, local_addr) over `ws2_32.dll`
  (`emit_net_*_win` in `src/elf.rs`; lazy once-only
  `WSAStartup` under an SRWLOCK, `WSAEWOULDBLOCK`/
  `WSAETIMEDOUT` mapped through the same flags-word
  classification to `"would block"`/`"timed out"`, TCP bind
  `SO_EXCLUSIVEADDRUSE` instead of Windows `SO_REUSEADDR`
  to keep duplicate-bind failure, UDP `SIO_UDP_CONNRESET`
  disabled, `try_clone` via `WSADuplicateSocketW` +
  `WSASocketW`, accepted sockets forced blocking).
  Windows rejection removed in `src/main.rs` + `emit_windows`;
  macOS/FerOS rejection stays. Design/record:
  `docs/design/NET.md` §1.9. Measured: bin 571/571;
  integration crypto 12 / dns 2 / json 2 / lsp 17 / regex 2 /
  registry 8 / tls 25 / ui 10, http 8/9
  (`fmt_check_new_files` on `packages/crypto/src/lib.fer`,
  pre-existing); fib 55, wc 4 13 75, threads_spawn 5050,
  threads_mutex 4000 (Linux, final compiler); all 10 net
  fixtures + `packages/hello-server` build as PE32+ `.exe`
  importing `ws2_32.dll` (`file` + `objdump` imports/
  IAT-annotated disassembly checked); re-bootstrap stage2
  == stage3 byte-identical 7,041,760 bytes SHA-256
  `be31dee5…` (Linux runtime unchanged; the Ferra-written
  compiler has no PE emitter). **Not executed on real
  Windows or Wine** (Wine not installed on this host):
  `win_net_under_wine` skips here and is the remaining
  execution gate. Known platform difference: oversized
  UDP datagram truncates on Linux, `Err("recv failed")`
  (`WSAEMSGSIZE`) on Windows.

- **Allocator v2 (memory churn) implemented in all emitters
  + verified locally (2026-12-16, FerBrowser batch, not yet
  released):** exact size-class free lists (class = total/8
  up to 4096, 4 subclasses/octave above on freestanding)
  behind a 262,144-entry external quarantine ring (byte cap
  24 MiB hosted / 8 MiB freestanding; payload untouched so
  use-after-drop reads stay valid), 256 KiB bump chunks with
  tail recycling, realloc in place when it fits, double-free
  detection via header bit 63. Emitters: direct ELF
  (Linux/Windows/macOS/FerOS), asm hosted+freestanding,
  ARM64 macOS, Ferra-written compiler. Writable tail now
  5200 bytes (Intel Mach-O `__DATA` = 2 pages). Measured:
  offline Wikipedia fixture peak RSS 756.0 -> 169.2 MiB
  (PNG byte-identical), live Wikipedia 302.7 MiB (Stage 4
  baseline ~3 GB not re-run, shared VM), churn microbench
  ~2,094 -> 26.6 MiB; bin 565/565, http_e2e 8/9
  (pre-existing crypto fmt, see below); fib 55, wc 4 13 75,
  threads 5050/4000; bootstrap stage2 == stage3
  byte-identical 6,744,040 bytes SHA-256 `ab506fe9…`.
  Design + numbers: `docs/design/ALLOC-V2.md`. Windows/macOS
  structural only. FerOS `tools/patch-alloc.py` now only
  sizes heap/ring when it sees `ferra_buckets`.
- **Gaps batch part 3: closures (v4.11.0, 2026-12-16, local
  commits on `ferra-gaps-v4.11`, not pushed/released):**
  capturing lambdas `|x| expr` / `|x| { ... }`, capture by value
  only (Copy copied, heap moved, read-only inside, `Fn`-like),
  `fn(T, U) -> R` value type, bare-fn coercion, escaping closures
  (return/struct/`Vec`/`Option`/`HashMap`/`Box`), generic
  `fn(T) -> T` parameters, `map`/`filter`/`fold`/`sort_by`
  closures + `collect()`; no capture by reference, `FnMut`,
  `dyn Fn`, recursive closures, or closures in
  `thread::spawn`/`scope`. Both compilers (design
  `docs/design/V4.11.md`, port `docs/self-hosting/PORT-V4.11.md`,
  fixture `tests/closures.fer` identical under Rust direct,
  `--emit-asm`, stage1, stage2). Measured: bin 570/570;
  integration serial dns 2 / json 2 / lsp 17 / regex 2 /
  registry 8 / tls 25 / ui 10, http 8/9 (`fmt_check_new_files`,
  pre-existing), crypto 10/12 (`crypto_basic`/`_asm` OOM on
  shared host, pre-existing); fib 55, wc 4 13 75, threads_spawn
  5050, threads_mutex 4000 (Rust + stage1); re-bootstrap
  stage2 == stage3 byte-identical 6,995,664 bytes SHA-256
  `b32a84fb…`, `ferra 4.11.0` from both compilers (stage builds
  peak ~4.3 GB RSS; first attempts OOM-killed on the shared host,
  baseline identical). Notes: `docs/releases/RELEASE-v4.11.0.md`.
- **Gaps batch part 2 (v4.11, 2026-12-16, local commits on
  `ferra-gaps-v4.11`, not pushed/released):** `std::time` +
  `std::io` (stdin, fd APIs, buffered reader/writer) on
  Windows x86-64 and macOS ARM64, removing the compile-error
  gates (freestanding still rejects both in the type
  checker). Windows: `GetSystemTimeAsFileTime` wall clock
  (100 ns resolution), `QueryPerformanceCounter/Frequency`
  monotonic, HANDLE-backed fds (0/1/2 std handles, buffered
  file fd = the HANDLE, `CreateFileA` share-RW, pipe-EOF
  `ERROR_BROKEN_PIPE`/`ERROR_HANDLE_EOF` translated to
  `Ok("")`, `close_fd(0|1|2)` Ok without closing the std
  handle); macOS x86-64 stdin helpers switched from `Err`
  stubs to libSystem `_read`. macOS ARM64: `_clock_gettime`
  import (23 total), `ferra_unix_now`/`ferra_clock_nanos`
  (Darwin `CLOCK_MONOTONIC` = 6), real stdin + fd helpers
  replacing `Err` stubs; `std::process` and `sleep`/`yield`
  stay gated there. Fixture `tests/time_io_cross.fer`
  (no sleep/process, so it builds for all four hosted
  targets; Linux e2e direct + `--emit-asm`, stage1 + stage2
  identical output). Verification: Windows structural
  (PE32+ imports incl. the four new kernel32 entries,
  objdump disassembly of clock/read helpers) — Wine is not
  installed on this host, so no Windows execution (the
  `win_time_io_under_wine` test skips); macOS ARM64
  structural only (Mach-O lazy-bind imports, llvm-objdump
  disassembly of the clock helpers) — no Apple Silicon
  runner, execution unverified. Measured: bin 569/569;
  integration serial dns 2 / json 2 / lsp 17 / regex 2 /
  registry 8 / tls 25 / ui 10, http 8/9
  (`fmt_check_new_files`, pre-existing), crypto 10/12
  (`crypto_basic`/`_asm` OOM on shared host, pre-existing);
  fib 55, wc 4 13 75 (Rust + stage2), threads_spawn 5050,
  threads_mutex 4000; re-bootstrap stage2 == stage3
  byte-identical 6,738,008 bytes SHA-256 `9af55e32…`
  (unchanged from part 1 — Linux output untouched; the
  Ferra-written compiler has no PE/Mach-O emitter and still
  rejects the Windows/macOS targets, so parity is the
  unchanged Linux runtime + bootstrap).
- **Gaps batch part 1 (v4.11, 2026-12-16, local commits on
  `ferra-gaps-v4.11`, not pushed/released):** Windows CI fix
  (`reset_sigpipe` stub on non-Unix; `cargo check` Linux +
  `x86_64-pc-windows-gnu` pass, real Windows runtime not
  tested); `HashMap::entries() -> Vec<(String, V)>` in both
  compilers (boxed tuple elements; fixture
  `tests/hashmap_entries.fer` identical under Rust direct,
  `--emit-asm`, stage1, stage2); `packages/ui` checkbox,
  radio, slider, progress bar, tabs (kinds 11–16, fixture
  `tests/ui_controls.fer`). Measured: bin 566/566;
  integration serial dns 2 / json 2 / lsp 17 / regex 2 /
  registry 8 / tls 25 / ui 10, http 8/9 (`fmt_check_new_files`
  on `packages/crypto/src/lib.fer`, pre-existing), crypto
  10/12 (`crypto_basic`/`_asm` OOM on shared host,
  pre-existing; full parallel `cargo test` OOM-killed after
  bin + crypto, rest run serially); fib 55, wc 4 13 75 (both
  compilers), threads_spawn 5050, threads_mutex 4000;
  re-bootstrap stage2 == stage3 byte-identical 6,738,008
  bytes SHA-256 `9af55e32…`.

- **v4.10.1 `&struct.string_field` miscompile fixed in both
  compilers + verified locally (2026-12-16, not yet released):**
  `lower_ref`/`ir_lower_ref` field arm passed the field slot's
  address for a `String` field, but a `&String`/`&str` value is
  the String's heap pointer (length at ptr-8), so callees read
  the neighbouring slot as the length (garbage length,
  OOM/segfault; hit by the git package and FerBot libraries,
  workaround was clone-into-local). Fix loads the field value
  and returns it as `&str` (also nested/tuple/behind-`&T`
  fields, trait methods on a String field, and the trait
  fallback receiver). Fixture `tests/ref_string_field.fer`
  (`e2e_ref_string_field`, direct + `--emit-asm`, identical
  output under stage-1/stage-2). Measured: bin 565/565;
  integration serial dns 2 / json 2 / lsp 17 / regex 2 /
  registry 8 / tls 25 / ui 9, http 8/9 (`fmt_check_new_files`
  on crypto team's `packages/crypto/src/lib.fer`, commit
  `3ee2f15`), crypto 10/12 (`crypto_basic`/`_asm` OOM on
  shared host, pre-existing); fib 55, wc 4 13 75 (both
  compilers); re-bootstrap stage2 == stage3 byte-identical
  6,699,256 bytes SHA-256 `f3430240…`, `ferra 4.10.1` from
  both compilers. Notes: `docs/releases/RELEASE-v4.10.1.md`.

- **Static package index implemented in both compilers +
  verified locally (2026-12-15, Dat approved, ecosystem wave 1
  package 1/4; not pushed):** new separate index repo
  (`workspace/work/ferra-ecosystem/registry`, own git repo,
  Dat creates `ferra-lang/registry` on GitHub later):
  `index/<name>.json` per package (name, description,
  versions[{version, git, tag, checksum}]), entries for all
  19 core library packages in `packages/` (demos + `diamond`
  fixture excluded; checksums computed over current trees,
  URLs point at future `ferra-lang/<name>` repos — not
  fetchable until Dat creates/tags them and checksums are
  recomputed over the split trees), `tools/validate_index.py`
  (schema, duplicate names, semver, URL/tag/checksum form;
  `--strict` rejects local URLs) + 14 validator tests,
  README + CONTRIBUTING (PR flow, name policy), LICENSE
  placeholder (Dat to choose; CC0/MIT suggested). Ferra-side:
  `ferra add <name> [--index <dir>] [--version <req>]` in both
  compilers (bare add = `<ferra-home>/registry-index` clone;
  `--version` alone still = v3.4 local registry), resolving
  through the index and writing a pinned git dependency —
  package-manager layer only, no language/manifest change, no
  version bump. Design: `docs/design/STATIC-INDEX.md`.
  Measured: validator `--strict` OK 19 packages/19 versions,
  validator tests 14/14; unit 560/560, integration dns 2 /
  http 9 / json 2 / lsp 17 / regex 2 / registry 8 / tls 23 /
  ui 9 passed (`--test-threads=1`), crypto 10/12
  (`crypto_basic`/`_asm` OOM on shared host, pre-existing);
  `test_registry.fer` 12/12; gate fixture (local index +
  local git package → `ferra add --index` → hello build/run,
  lockfile checksum == indexed checksum) under both
  compilers; fib 55; re-bootstrap stage2 == stage3
  byte-identical 6,818,896 bytes SHA-256 `afb79b37…`.
  Limits: no fetch-time checksum enforcement (printed by
  `add`, recorded in `ferra.lock`), no remote index fetching
  (local clone + `git pull`), no yank/pre-release/subdir
  packages in index v1, Ferra-written compiler adds index
  entries unverified (no git spawning, same divergence as
  `--git`).

- **v4.10.0 stdlib batch implemented in both compilers +
  verified locally (2026-12-16, not yet released):** String
  capacity/reserve/push_byte + amortized append (200k pushes
  15.157s -> 0.002s measured), Vec pop/insert/remove/
  swap_remove/truncate/clear/capacity/reserve/sort_by (bare
  fn comparator), string slicing as bounds-checked owned
  copy, LICM stale struct-literal fix. Design:
  `docs/design/V4.10.md`; port record:
  `docs/self-hosting/PORT-V4.10.md`. Measured: bin 564/564,
  integration 84/84 serial (crypto 12, dns 2, http 9, json
  2, lsp 17, regex 2, registry 8, tls 23, ui 9); bootstrap
  stage2 == stage3 byte-identical 6,698,888 bytes SHA-256
  `3e66d560…`, `ferra 4.10.0`.

- **v4.9.0 compiler optimisation implemented in both
  compilers, verified and released (2026-12-15):** stages 0–6, each
  committed locally and re-bootstrapped byte-identical —
  multi-slot deref fix (`37e1d75`), IR optimiser
  fold/copy/alg/DCE/unreachable (`b97af39`), inlining
  (`745dce6`), bounds-check elimination under proof
  (`0144ff9`), LICM + copy-back elimination (`236256f`),
  loop rotation + panic-block layout (`1cde074`), PGO
  design with implementation explicitly deferred
  (`85e472f`), version bump after verification. Design +
  per-stage measured results: `docs/design/V4.9.md` §10;
  port record: `docs/self-hosting/PORT-V4.9.md`; SPEC
  §4.4 data-layout guidance. Bench medians vs baseline:
  simd scalar 767→391 ms, `f32x4` 549→360 ms, opt_kernel
  779→337 ms, checksums identical. Measured at 4.9.0:
  unit 558/558, integration dns 2 / http 9 / json 2 /
  lsp 17 / regex 2 / registry 7 / tls 23 / ui 9 passed
  (`--test-threads=1`); crypto 10/12 in the final run
  (`crypto_basic`/`_asm` OOM on the shared host; 12/12
  measured at stages 3 and 4 the same day); fib 55, wc
  4 13 75; bootstrap stage2 == stage3 byte-identical
  6,780,624 bytes SHA-256 `781d2728…`, `ferra 4.9.0`.
  Deferred, recorded in V4.9.md: full register allocator,
  codegen peepholes (compare/branch fusion, small-constant
  materialisation), PGO implementation, AVX2/NEON/
  auto-vectorization. Compiler binary grew
  5,982,616 → 6,780,624 bytes; self-build wall time noisy
  on shared host (54–79 s).


- **v4.8.0 SIMD implemented in both compilers + verified
  locally (2026-12-15, Dat approved; not yet
  pushed/tagged/released):** stage 1 Rust compiler, stage 2
  ported to `ferra-src-clean` (typecheck/IR/lowering/direct
  SSE2 codegen/LSP, `driver.fer` version 4.8.0; port record:
  `docs/self-hosting/PORT-V4.8.md`). builtin Copy vector types
  `f32x4`/`f64x2`/`i32x4`/`i64x2` (16 bytes, 2 IR slots, SSE2
  baseline, both emitters), lane-wise `+ - * / & | ^` + unary
  `-` + compound assignment, `cmp_*` mask methods +
  `any`/`all`/`select`, `splat`/`new`/`extract`/`insert`/
  `reduce_add`, bounds-checked `load`/`store` (gather/scatter
  over 8-byte element slots). Integer divide scalarized with
  div-by-zero panic; `i32x4` multiply via `pmuludq` (no
  SSE4.1); `i64x2` multiply/compare scalarized. AVX2/256-bit,
  NEON (compile error on macos-aarch64) and auto-vectorization
  deferred. Design: `docs/design/V4.8.md`; SPEC §4.3.
  Measured: unit 553/553 (4 new SIMD tests), integration dns 2 /
  http 9 / json 2 / lsp 17 / regex 2 / registry 7 / tls 23 /
  ui 9 passed, crypto 10/12 (`crypto_basic`/`_asm` OOM on this
  host, pre-existing at clean HEAD), fib 55, wc 4 13 75,
  dot-product bench scalar median 766 ms vs `f32x4` 551 ms
  (~1.4x, identical checksum). Stage 2 measured: bootstrap
  stage2 == stage3 byte-identical (`cmp`), 5,982,616 bytes,
  SHA-256 `ca15999e…`; fib 55 + wc 4 13 75 under stage3;
  `tests/simd_basic.fer` output identical under Rust (direct
  + `--emit-asm`) and stage3; negative fixtures rejected and
  panic fixtures exit 101 under stage3; LSP completion/hover/
  signature help verified under stage3. Divergence found:
  Rust `*rp = vector` through `&mut` moves one slot only
  (pre-existing multi-slot deref bug); the Ferra port moves
  all slots — Rust fix is a follow-up decision. Ferra
  compiler stays direct-ELF only (no `--emit-asm`, no
  macOS/Windows target).

## Verified state (2026-12-11)

- **v4.7.0 `std::time` + `std::fs` append implemented in both
  compilers + verified locally (2026-12-11, not yet
  pushed/tagged/released):** `unix_now_parts`/`unix_now_millis`/
  `monotonic_nanos`/`elapsed_nanos`/`elapsed_millis` beside the
  v4.2 `unix_now` (Linux + macOS x86-64; compile error on
  Windows/macOS ARM64/freestanding), `append`/`append_bytes`
  on every hosted target; `packages/datetime` off `/proc`
  (38/38), `packages/log` on real append (16/16). Design:
  `docs/design/V4.6.md`; port: `docs/self-hosting/PORT-V4.6.md`;
  numbers: `docs/releases/RELEASE-v4.7.0.md`. Based on GitHub
  `7ebc58a5` (synced as `cacbf8c`).

- **v4.5.0 unit tests implemented in both compilers + verified
  locally (2026-12-11, not yet pushed/tagged/released):**
  `#[test]` attribute, `ferra test` (package lib+bin targets and
  modules, single-file, substring filter, `-p`/`--workspace`,
  feature flags; per-test harness process, captured output,
  exit 0/1/2), `assert!`/`assert_eq!`, tests excluded from
  normal build/run/check (LSP checks them, completion excludes
  them), `std::process::run_capture` Linux-only builtin.
  Design: `docs/design/V4.5.md`; port:
  `docs/self-hosting/PORT-V4.5.md`. Measured: `cargo test
  --release` 617 (534 unit + 83 integration), port e2e 175/175,
  LSP 144/144 under port-stage3, re-bootstrap byte-identical
  5,557,145 bytes SHA-256 `32bf7c4b…`, release binary 6,098,080
  bytes SHA-256 `21f774ed…`. Release prep/numbers:
  `docs/releases/RELEASE-v4.5.0.md`. Next: Dat decides publish
  order / hybrid TLS negotiation timing.

- **v4.4.0 post-quantum crypto implemented + port-verified
  locally (2026-12-11, not yet pushed/tagged/released):**
  `packages/crypto` 0.2.0 (no `std::crypto` builtin) —
  SHA3-256/512 + SHAKE128/256, ML-KEM-768 only (ek 1184 /
  dk 2400 / c 1088 / K 32, implicit rejection), ML-DSA-65
  only (pk 1952 / sk 4032 / sig 3309, hedged + deterministic,
  context, internal variants), hybrid X25519+ML-KEM combiner
  API (TLS negotiation is the follow-up, not claimed).
  Design: `docs/design/V4.4.md`; port:
  `docs/self-hosting/PORT-V4.4.md`. Measured: `cargo test
  --release -- --test-threads=1` 611 (528 unit + 83
  integration), ACVP vsId 42 KAT subset + 51-check PQC
  fixture and 39-check SHA3 fixture (direct, `--emit-asm`,
  port-stage3), PQClean interop both directions
  (`tools/pqc_interop.py`), LSP 137/137, port e2e 150/150
  (pre-bump), re-bootstrap byte-identical 5,401,152 bytes
  SHA-256 `3105fe91…`, release binary 6,012,576 bytes
  SHA-256 `1cce8f00…`. Release prep/numbers:
  `docs/releases/RELEASE-v4.4.0.md`. Next: hybrid TLS 1.3
  negotiation follow-up (Dat to decide timing).

- **v4.3.1 `[features]` implemented + ported + verified locally
  (2026-12-11, not yet pushed/tagged/released):** the v3.4
  follow-up Dat decided on 2026-12-11 (ROADMAP §13 item 3),
  done before v4.4 PQC. Cargo-style `[features]` with
  `default = [...]`, optional dependencies enabled only via
  `dep:<name>` (no implicit features), strong/weak dependency
  feature references, dependent-side `features = [...]` /
  `default-features = false`, feature unification (union,
  fixpoint resolver), `#[cfg(feature = "...")]` item/module
  gating (`not`/`all`/`any`; unknown features are errors),
  `--features` / `--no-default-features` / `--all-features`,
  `ferra add --features/--no-default-features/--optional`,
  feature selection in `ferra.lock` + incremental fingerprint.
  Design: `docs/design/V4.3.1.md`; port:
  `docs/self-hosting/PORT-V4.3.1.md`. Measured: `cargo test`
  607 (528 unit + 79 integration), e2e harness 150/150 and LSP
  137/137 under port-stage3, re-bootstrap stage-2 == stage-3
  byte-identical 5,401,152 bytes. Release prep/numbers:
  `docs/releases/RELEASE-v4.3.1.md`.

- **v4.3.0 GUI toolkit implemented + verified locally (2026-12-11,
  not yet released):** `packages/ui/` 0.1.0 (framebuffer/primitives,
  8×8 bitmap font, PNG decoder with DEFLATE inflate, file themes +
  generated icons, widget arena, layout, desktop shell) and
  `packages/ui-demo/`. Pixel-exact fixtures pass in `tests/ui_e2e.rs`
  (9/9, including local-registry publish + version dependency and
  fmt) and under port-stage3 (`check_port_ui.sh` 5/5). No compiler
  changes were needed; the Vec-field-push limitation is DOGFOOD
  item 15. **QEMU desktop gate blocked, not claimed:** FerOS F8 is
  done, but display server + GPU framebuffer driver do not exist
  (M10 design-only); protocol v0.1 and missing FerOS pieces are in
  `docs/design/V4.3.md` §0.1/§1. Release prep/numbers:
  `docs/releases/RELEASE-v4.3.0.md`.

- **v3.0.0 released 2026-12-10** (`docs/releases/RELEASE-v3.0.0.md`): Docker
  rust:latest on a fresh clone, `cargo test` 431/431 (415 + 7 + 9), all gates
  green, port-stage2 == port-stage3 (3,518,839 bytes, `ferra 3.0.0`), binary
  `ferra-3.0.0-linux-x86_64` SHA-256 `155ec334…b538b9c8`.

- `cargo test`: **438/438 pass** in the unit binary + 7/7 in
  `tests/http_e2e.rs` + 9/9 in `tests/lsp_sessions.rs` (454
  total, measured 2026-12-10 after the v3.1.0 Rust-compiler
  implementation; baseline before v3.1.0 was 431)
- v3.1.0 (Rust compiler + Ferra-written compiler port, 2026-12-10;
- v3.0 (Rust compiler + Ferra-written compiler port, 2026-12-10;
  not yet released (see below):
  freestanding mode (`--target freestanding-x86_64`,
  `freestanding = true`, `--boot multiboot2`,
  `--linker-script` subset, hosted-only items as compile
  errors), raw pointers (`*const T` / `*mut T`, `&raw`,
  `Box::into_raw` / `from_raw`, `unsafe fn`), inline asm
  (`asm!`, placeholders, in/out/inout, options,
  direct-emitter whitelist), `volatile`
  (`read_volatile` / `write_volatile`), OS-free runtime
  (single `PT_LOAD` RWE ELF, `.bss` 64 KiB stack, 16 MiB bump
  heap, generated `_start`, `ferra_boot_info()`,
  panic-to-halt, no `syscall`/`int 0x80` in `.text`).
  Gates measured 2026-12-10: fib 55, wc 4 13 75,
  threads_alloc `22000 22000` (both emitters), threads spawn
  5050, mutex 4000, channels mpsc 1000, pipeline 110,
  package wc 4 13 75, `ferra fmt --check` clean on all 25 new
  v3.0 fixtures, freestanding hello/VGA/heap build in both
  emitters with structural ELF checks (entry, sections,
  symbols, Multiboot2 header, no-syscall scan) passing in
  Rust tests. **QEMU boot is unverified** — QEMU is not
  installed on this host; that gate is Dat's manual step.
  Deviations from docs/design/V3.1.md as designed are recorded in
  docs/design/V3.1.md §14 (IR `RawPtr` spelling, 60-byte Multiboot2
  header, asm-path `load_addr`, stack-array layout, `as`
  precedence, contextual `&raw`, asm whitelist subset).
  docs/SPEC.md is v3.2.
- `ferra --version`: `ferra 4.3.1`
- HTTP library + example server (docs/design/NET.md §2 + §3, 2026-12-10,
  released in v3.0.0): Ferra package `packages/http/` — `Request` /
  `Response` structs (`HashMap<String, String>` headers,
  lower-cased keys), `read_request` / `parse_request` with the
  8 KiB header cap and 1 MiB body cap (→ 413), hand-rolled
  Content-Length digit parse, chunked → 400, `write_response`
  with fixed header order (always Content-Length +
  `Connection: close`), minimal JSON (fragment-composing encode
  helpers + flat-object-only `json_get_string` /
  `json_get_int`); example server `packages/hello-server/`
  (127.0.0.1:18080; `GET /` → 200 HTML, `GET /api/hello` →
  200 JSON `{"message":"hello, ferra"}`, unknown → 404, wrong
  method → 405). Verified: live `curl -i` diffs byte-identical
  to the golden files (166 / 116 / 116 / 134 bytes), survival
  gates pass (malformed input + client disconnect + SIGPIPE
  leave the server answering 200), fixtures
  `tests/http_parse.fer` / `tests/http_json.fer` /
  `tests/net_http_smoke.fer` (`ok` ×3) pass under the direct
  emitter, `ferra fmt --check` clean on all new `.fer` files;
  end-to-end tests in `tests/http_e2e.rs` (6 tests).
  As-built API differs from the docs/design/NET.md §2 contract where the
  language does not support the design's spelling — see docs/design/NET.md
  §7 Q9–Q14 (no string slicing, no associated functions, no
  `mut` params, no struct `Result` payloads, never `&` of a
  struct field, explicit `[[bin]]` name). **Fixed 2026-12-10
  (allocator-lock phases 1–2, Rust compiler + Ferra-written
  compiler):** docs/design/NET.md §5.2
  smoke parity — the pre-existing compiler bug that corrupted
  the heap when spawned threads allocated heap values
  concurrently is fixed (direct emitter: `ferra_alloc` /
  `ferra_free` under a `ferra_alloc_lock` futex lock;
  `--emit-asm`: the asm emitter now uses the same locked
  `ferra_alloc` instead of libc `malloc`, whose per-thread
  `tcache` was shared across raw-`clone` threads — see
  docs/design/NET.md §7 Q15 + Q16). The smoke test in `tests/http_e2e.rs`
  runs un-ignored in both emitters (`net_http_smoke_fixture`
  + `net_http_smoke_fixture_asm`, 10/10 `ok` ×3 each), and
  the library-free repro `tests/threads_alloc.fer` (`22000
  22000`) passes 12/12 under both emitters (it crashed 10/10
  before). Phase 2 ported the same lock to the Ferra-written
  compiler (`ferra-src-clean/codegen_runtime.fer`,
  `codegen_x86.fer`, `codegen_codegen.fer`; re-bootstrap
  port-stage2 vs port-stage3 byte-identical, 3,518,839
  bytes); the repro passes 10/10 under port-stage3 (it
  crashed 10/10 under the pre-fix port-stage2: 2× bus error,
  5× SIGSEGV, 3× exit 101). The smoke fixture itself cannot
  run under the Ferra compiler (`std::net` is
  Rust-compiler-only).
- `std::net` (docs/design/NET.md §1, Linux-only v1): `TcpListener` /
  `TcpStream` / `UdpSocket` + `String::from_utf8`, raw syscalls in
  both emitters, SIGPIPE ignored in `_start`; loopback echo,
  bind-fail, connect-refused, UDP recv (host-side sender) and
  from_utf8 valid/invalid all verified in both emitters;
  `std::net` is a compile error on Windows/macOS. Note: the
  dev sandbox blocks UDP `sendto` with a destination (EPERM),
  so Ferra `send_to` could not be verified end-to-end there —
  its emitted syscall arguments were verified correct via
  strace, and the echo test accepts the `udp send blocked`
  fallback. HTTP library + example server are phase 2 (docs/design/NET.md
  §2) — done 2026-12-10, see the entry above (the smoke-parity
  gate, blocked by docs/design/NET.md §7 Q15 + Q16, was fixed 2026-12-10
  by the allocator lock — see the entry above).
- Formatter (`ferra fmt`): idempotent, `ferra fmt --check` clean on
  `examples/` + `tests/`; 10 golden pairs in `tests/fmt/`
- LSP (`ferra lsp`, stdio): diagnostics, hover, go-to-definition,
  completion — all 12 snippet templates verified live over stdio
  (`fn`/`struct`/`enum`/`impl`/`trait`/`match`/`println!`/
  `eprintln!`/`let`/`for`/`while`/`if`), symbol + method completion;
  9 scripted session tests in `tests/lsp_sessions.rs`
- `fib` = 55, `wc` = 4 13 75
- Traits, floats, generic methods: pass
- Threads: spawn = 5050, mutex = 4000
- Channels (v1.3): mpsc 4×250 = 1000, pipeline = 110
- Package manager (v2.0): `ferra new` / `init` / `add`, project
  `build` / `run` / `check`, `--locked`, `--workspace`, `-p`,
  `--bin`, workspaces, `ferra.lock`; T1–T8 fixtures in
  `tests/packages/`; T1 rebuilds byte-identically under `--locked`
- Windows (`--target windows-x86_64`, Wine 9.0): fib = 55,
  hello = `hello, ferra`, wc = 4 13 75, threads spawn = 5050,
  mutex = 4000, channels mpsc = 1000, pipeline = 110; PE32+
  structural test parses headers + import table in Rust.
  Wine is not installed on the current build host, so the v2.0
  T8 Wine run could not be re-executed here — the project-mode
  `.exe` is verified structurally (MZ magic); re-run under Wine
  before release.
- macOS (`--target macos-x86_64`, Intel only, 2026-12-09):
  **implemented, structural verification only.** Mach-O writer
  (`write_macho` in `src/elf.rs`), macOS runtime helpers
  (`_mmap`/`_munmap` allocator, `_write`/`_read`/`_open`/
  `_close`/`_chmod` file IO, `_pthread_create`/`_pthread_join`
  with explicit 8 MiB stacks, `pthread_mutex_t` /
  `pthread_cond_t` via pointer-indirection lock layout),
  LC_MAIN entry (`push %rbp` first — dyld enters with
  `%rsp % 16 == 8`), ad-hoc code signature (SHA-256 page
  hashes, recomputed by the test). `file` recognises the fib
  Mach-O (`Mach-O 64-bit x86-64 executable,
  flags:<NOUNDEFS|DYLDLINK|TWOLEVEL|PIE>`, 26,288 bytes).
  Structural fixtures: fib, hello, wc, threads_spawn,
  threads_mutex, channels_mpsc, channels_pipeline; project
  mode writes `target/<name>` (bare, no `.exe`). **No binary
  has been executed on a real Mac** — no macOS runner on the
  Linux build host; execution is Dat's manual step
  (docs/design/WINDOWS-MACOS.md §7.5). Q10 resolved in docs/design/WINDOWS-MACOS.md
  §9: entry registers verified from `dyldStartup.s`,
  stub-helper shape corrected (15-byte header +
  `dyld_stub_binder` bind into `__got`), CodeDirectory
  assumptions (0x20200, big-endian fields, 20-byte SuperBlob
  header), cpusubtype 3, setstacksize failure panics OOM.
  Known limits: no `__unwind_info`,
  `create_dir_all` / `read_dir` / `current_dir` return `Err`
  on macOS, signature not yet validated with
  `codesign --verify`.
- macOS aarch64 (`--target macos-aarch64`, Apple Silicon only,
  2026-12-10): **implemented, structural verification only.**
  AArch64 encoder (`src/arm64.rs`, phase 2) + IR emitter +
  runtime (`src/arm64_emit.rs`, phase 3) + Mach-O arm64 writer
  (`src/arm64_macho.rs`, phase 4: 16 KiB pages, `__text` at file
  offset 0x4000, 12-byte `adrp`/`ldr`/`br` stubs, 24-byte
  stub-helper header + 12-byte entries, `LC_BUILD_VERSION`
  min 11.0, deterministic `LC_UUID`, CodeDirectory `0x20400`
  ad-hoc signature). `file` recognises the fib Mach-O
  (`Mach-O 64-bit arm64 executable,
  flags:<NOUNDEFS|DYLDLINK|TWOLEVEL|PIE>`, 51,104 bytes).
  Structural fixtures: fib, hello, wc, threads_spawn,
  threads_mutex, channels_mpsc, channels_pipeline; project
  mode writes `target/<name>` (bare, no `.exe`); builds are
  byte-identical across runs (deterministic UUID + signature).
  **No binary has been executed on a real Mac** — no macOS
  runner on the Linux build host; execution is Dat's manual
  step (docs/design/WINDOWS-MACOS.md §7.7). Known limits: same as Intel
  (no `__unwind_info`, `create_dir_all` / `read_dir` /
  `current_dir` return `Err`, signature not yet validated
  with `codesign --verify`); the LC_MAIN entry emits no
  frame (it never returns — it exits via `_exit`).
- Bootstrap (current lineage, re-bootstrapped 2026-12-10 for
  the allocator-lock phase 2): port-stage1 (3,520,673 bytes,
  built by the Rust compiler) → port-stage2 (15.7 s) →
  port-stage3 (15.6 s); port-stage2 vs port-stage3
  byte-identical (3,518,839 bytes), both `ferra 2.1.0`;
  test driver built by port-stage2 runs 94/94; e2e harness
  59/59 under port-stage2. (Older lineages: clean-stage2 vs
  clean-stage3 byte-identical, 2,081,489 bytes, test driver
  56/56; v1.2/v1.3 port-stage2 vs port-stage3 byte-identical,
  2,236,272 bytes, drivers 308 passed + 2 documented
  differences.)
- v3.1.0 port to the Ferra-written compiler (see `docs/self-hosting/PORT-V3.1.md`,
  done and verified 2026-12-10, local commits `85d7890` +
  `92ca5c1` + `78688b3` + `54b07e6` + `60d4a90`): re-bootstrap
  port-stage1 (3,994,356 bytes) → port-stage2 (29.9 s) →
  port-stage3 (28.4 s); port-stage2 vs port-stage3
  byte-identical (3,991,597 bytes), both `ferra 3.0.0` (version
  strings were 3.0.0 at port time; re-versioned to 3.1.0 after
  the v3.0.0 release collision — see below).
  Freestanding hello/VGA/heap ELFs byte-identical under the
  Rust compiler and port-stage3 (13,267 / 13,043 / 13,579
  bytes); hosted gates under port-stage3: fib 55, wc 4 13 75,
  spawn 5050, mutex 4000, mpsc 1000, pipeline 110, threads_alloc
  `22000 22000`, package wc 4 13 75, driver 94/94, e2e 59/59,
  LSP 60/60. Two bugs fixed in the port (both with regression
  tests): `IR_PRINTLIT` not remapped by `ir_split_asm_strs`
  (a `println!` after `asm!` printed the wrong string), and a
  pre-existing AST/IR binop-code confusion in the lowering
  const fold (`1792 | 65` folded as `1792 << 65` = 3584).
  QEMU boot remains unverified (no QEMU on this host).
- v2.0 port to the Ferra-written compiler (see `docs/self-hosting/PORT-V2.0.md`):
  P0 DONE (three new std functions + docs/SPEC.md:289 fix, verified
  2026-12-09), P1 DONE (manifest model + TOML-subset parser,
  `ferra-src-clean/manifest_manifest.fer` + `test_manifest.fer`,
  43/43 under both the Rust compiler and stage-1), P2 DONE
  (resolution + lockfile, `test_resolve.fer` 26/26), P3 DONE
  (loader: collect + index + checks + merge), and P4 DONE
  (the rewriter + builtin-impl rename, verified 2026-12-09:
  `test_loader_project.fer` 13/13 under both the Rust compiler
  and a fresh stage-1; two pre-existing `loader_remap` bugs
  fixed — the type-param walk and TraitMethod param remap).
  P5 DONE and verified 2026-12-09
  (`test_loader_project.fer` 26/26, `test_typecheck.fer` 63/63
  under both the Rust compiler and a fresh stage-1; `cargo test`
  329+9; fib 55, wc 4 13 75, spawn 5050, mutex 4000, mpsc 1000,
  pipeline 110, driver 56/56 under stage-1; no `__ferra__` in
  e2e outputs). Two latent bugs fixed in P5: expand now records
  `vis_packages` for generated method fns (plus defensive
  `program_vis_*` accessors), and `tc_disp` call sites pass a
  `&str` binding directly instead of `&`-ing it (which
  segfaulted). Key P1 findings (silent miscompiles,
  load-bearing for later phases): never take `&` of a struct
  field / match-bound variable / `&str`-typed binding; never
  destructure a tuple under `mod` (use field access); tuples
  have no partial moves; `String` methods do not work through
  `&mut String`.
  P6 DONE and verified 2026-12-09
  (driver/CLI: T1–T7 pass under a fresh stage-1, driver suite
  94/94, `cargo test` 329+9, version 2.0.0; three bugs fixed —
  flat loader roots for own-lib+bin, `&` of a String struct
  field in the workspace path, diverging `match` arm).
  P7 DONE and verified 2026-12-09 (e2e harness 59/59: T1–T7
  + §8.2 negatives 1–16; `program_to_error` double-prefix
  bug fixed; symlink case 11 asserted as the documented G22
  divergence).
  P8 DONE and verified 2026-12-09 (re-bootstrap:
  port-stage2 vs port-stage3 byte-identical, 2,931,165 bytes,
  stage-3 kept; full gates under port-stage2 incl. driver
  suite 94/94 and e2e harness 59/59; `packages/wc` 4 13 75).
  All of P0–P8 DONE and verified; single final local commit
  pending.
- RAM: compiling large files peaks at **213 MB RSS** (was ~2.05 GB) —
  slab/arena allocator, see `docs/design/RAM-OPT.md`; test-driver `check` 3.3 s
  (Rust compiler: ~61 MB, 1.5 s)
- GitHub: `datnp1003/ferra`, `main` at `cd46c8f` (v2.1.0 release, pushed 2026-12-10).
  Local HEAD: `32107f2` (v3.0.0 version bump + release prep, 2026-12-10 —
  superseded by the v3.0.0 release collision; see below).
  v2.0 commits: `708c6e4` (phases 1–3), `252685d` (phase 4),
  `cb2a09f` (phase 5), `a8b1785` (phase 6), `3abeb66` (phases 7–8),
  `cd7ac61` (LSP + formatter).
- Release v1.3.0: published by Dat on 2026-12-09
  (https://github.com/datnp1003/ferra/releases/tag/v1.3.0).
- Release v1.2.0: prepared, **not published** — the GitHub connector has no
  `create_release`/`create_tag`/upload tool, so Dat must tag + create the
  release manually. Binary: `release/ferra-1.2.0-linux-x86_64`
  (SHA-256 `dd499d067b65d7ed3d573f1612fda20a70475fc666782143dc76b496655db632`).
- v2.1.0: version bump from 2.0.0 (no feature changes), local commit
  `d66b0b4` — Cargo.toml, SPEC header (v2.1), both compilers' `--version`,
  README, FAQ, VS Code extension package version, plan. Ferra-written
  compiler re-bootstrapped (port-stage2 vs port-stage3 byte-identical,
  2,931,165 bytes). Release v2.1.0 prepared from `d66b0b4` (see below);
  the v2.0.0 release was skipped by Dat's decision.
- Release v2.1.0: **prepared from HEAD `d66b0b4`** (`docs/releases/RELEASE-v2.1.0.md`,
  binary `release/ferra-2.1.0-linux-x86_64`, 3,633,328 bytes, SHA-256
  `cd1b3ce4ae29fe936322c73ae8e2b0c13aa08576561f13441d063e01633883c2`,
  `cargo test` 338/338, all gates green 2026-12-10), **published by
  Dat on 2026-12-10** (tag v2.1.0 + binary + SHA256SUMS on GitHub).
- Release v2.0.0: **skipped by Dat's decision** (2026-12-10) — no
  separate v2.0.0 release; v2.1.0 is the first published release
  after v1.3.0. The v2.0.0 preps (commit `37189d2`, binary SHA-256
  starting `868692f8…`, and commit `658118f`, 274 tests, binary
  SHA-256 starting `b6663f7f…`) are superseded — do not use those
  binaries or tag `37189d2` / `658118f`.
- v3.0.0: **published by Dat on 2026-12-10** (tag v3.0.0 + binary +
  SHA256SUMS on GitHub, built from his tree `fec41d8d0` +
  `7ca6dee03`): std::net, HTTP library, macOS ARM64, fmt/lsp port,
  allocator lock fix. Binary `release/ferra-3.0.0-linux-x86_64`,
  4,304,928 bytes, SHA-256
  `155ec3348b288f50eb05a8cb0220de69d3f00852344a78b9fd84ebb8b538b9c8`,
  `cargo test` 431/431. **Version collision, resolved 2026-12-10:**
  Luna had prepared the same number for different content
  (freestanding mode, raw pointers, inline asm, `volatile` —
  local commit `32107f2`, binary SHA-256 `f1e97988…`, `cargo test`
  454/454). The published release stands; Luna's work was
  re-versioned to v3.1.0 instead of replacing it (see below).
- Release v3.1.0: **released 2026-12-10** — freestanding
  mode, raw pointers, inline asm, `volatile`
  (`docs/releases/RELEASE-v3.1.0.md`, binary
  `release/ferra-3.1.0-linux-x86_64`, 4,548,616 bytes, SHA-256
  `8468905a61ae7ee5372c30025f4bb8dc997cf599f778eacfb8805756d6ea7fd8`,
  `cargo test` 454/454, re-bootstrap stage2==stage3 byte-identical
  3,991,701 bytes, all gates green 2026-12-10). Re-versioned from
  the superseded v3.0.0 prep (`32107f2`); re-bootstrap re-run after
  the re-versioning (stage1 3,994,460 bytes, stage2/3 3,991,701
  bytes). **QEMU boot is NOT verified** (no QEMU on the build
  host); the F0 32-bit Multiboot stub / long-mode switch is still
  open (docs/design/V3.1.md §10 Q1). (QEMU boot later closed by
  FerOS F0 — boots on QEMU 8.2.2.)
- Release v3.2.0: **prepared, not yet published** — concurrency
  complete + `std::net` port to the Ferra-written compiler
  (`docs/releases/RELEASE-v3.2.0.md`, `docs/design/V3.2.md`,
  `docs/self-hosting/PORT-V3.2.md`; `cargo test` 474/474,
  re-bootstrap stage2==stage3 byte-identical 4,231,583 bytes, all
  gates green under port-stage3 2026-12-10, contended-mutex
  benchmark 0% CPU). Send-on-closed (Q7/B8) still open pending
  Dat's decision.
- v3.3.0 verification milestone (2026-12-10, `docs/VERIFICATION.md`,
  local commits `daf33d6` + `e9110d7` + `f8cd282`, version bumped
  to 3.3.0 after verification — release prep, not yet published):
  B1 fixed in code + regression test (`cargo test`
  475/475: 459 unit + 7 http_e2e + 9 lsp_sessions); all §0.1 gates
  green on Linux; re-bootstrap stage2==stage3 byte-identical
  4,231,583 bytes (stage-1 4,231,640); LSP harness 60/60 under
  port-stage3 (harness stale-`3.1.0` expectation fixed; Rust
  compiler scores 58/60 — two completions where the Ferra LSP is
  ahead); e2e 59/59; bench re-run (`docs/BENCHMARK.md`: startup
  p50 1.44 ms, tiny build 4.01 ms, fib(30) 11.87 ms, wc 10.80 ms,
  test-driver check 1740 items 0.69 s / 120.4 MB); `install.sh`
  verified end-to-end against a local mirror of the published
  v3.1.0 binary (SHA-256 verified, tamper + missing-asset cases
  pass; real-GitHub download unproven — repo private from this
  host); VS Code extension typecheck/compile/activation-under-stub
  verified, real VS Code still open; UDP `send_to` re-attempted —
  still sandbox-`EPERM`, B5 stays open. No target moved to
  "shipped": real-Intel-Mac, real-Apple-Silicon, real-Windows,
  `install.ps1`, and real-VS-Code execution are Dat's manual
  steps (exact steps in `docs/VERIFICATION.md`). v3.2.0 itself is
  still unpublished — Dat decides whether to publish v3.2.0 first
  or skip straight to v3.3.0 (see `docs/releases/RELEASE-v3.3.0.md`
  §4). Post-bump re-verification at 3.3.0: `cargo test --release`
  475/475, re-bootstrap byte-identical 4,231,583 bytes (stage-1
  4,231,640), LSP 60/60, e2e 59/59 under port-stage3, release
  binary `release/ferra-3.3.0-linux-x86_64` 4,769,120 bytes,
  SHA-256 `1e2b767ffd76c8b0f521cd91293a5c4466109ee746247e970e21127476af5e07`.
- v3.4.0 packages that scale (2026-12-10, `docs/design/V3.4.md`,
  local commits `b10b842` + `7b20ac3` + `d1b4f76` (Rust) +
  `527cbd5` + `e2ca7e1` + `f3b3c95` + `75d7dde` + `a01688e`
  (port), version bumped to 3.4.0 after verification — release
  prep, not yet published): registry dependencies (local
  file-based registry, FNV-1a checksum verified) + git
  dependencies (`rev`/`tag`/`branch`), `ferra publish`
  (version rules, `--dry-run`), `ferra clean`, incremental
  builds (fingerprint = source hash + compiler version; second
  build prints `fresh target/app` — measured no-op), caching
  under `~/.ferra/` with `--offline`; `std::fs::remove_file` /
  `remove_dir`; `[features]` deferred to v4.x. `cargo test`
  497/497 (474 unit + 7 http_e2e + 9 lsp_sessions + 7
  registry_e2e); all §0.1 gates green; re-bootstrap
  stage2==stage3 byte-identical 4,470,453 bytes (stage-1
  4,470,149); LSP harness 60/60, e2e 81/81 under port-stage3.
  The `&tuple.N` miscompile (§2 of
  `docs/self-hosting/PORT-V3.4.md`) was found by the stale
  second build and fixed in the port. v3.2.0 and v3.3.0 are
  still unpublished — Dat decides the publish order (see
  `docs/releases/RELEASE-v3.4.0.md` §4). Post-bump
  re-verification at 3.4.0: `cargo test --release` 497/497,
  re-bootstrap byte-identical 4,470,453 bytes (stage-1
  4,470,149), LSP 60/60, e2e 81/81 under port-stage3, release
  binary `release/ferra-3.4.0-linux-x86_64` 4,951,792 bytes,
  SHA-256 `789e1ee7e0432061190da5bb14103be06ea67ce3fbc37c01f7d659db953959b8`;
  bench re-run (`docs/BENCHMARK.md`: startup p50 1.42 ms, tiny
  build 3.39 ms, fib(30) 11.84 ms, wc 10.62 ms).
- v4.0.0 a more expressive language (2026-12-11,
  `docs/design/V4.0.md`, local commits `527f65a` + `9ab49b1` +
  `04a8242` + `80f864a` + `e91eae4` (Rust) + `e48f54d` +
  `4822f42` + `2416c7c` + `c2d42fc` + `7be889c` + `52b9ad3` +
  `9891794` + `3c49545` + `f48f4fa` (port), version bumped to
  4.0.0 after verification — release prep, not yet published):
  `async fn` / `.await` with `std::future::block_on` (eager
  thread-backed futures — one OS thread per live future, no
  state-machine executor yet), `dyn Trait` trait objects
  (vtable dispatch, kind word, object-safety rules), `impl Trait`
  return types, associated types/constants, default trait method
  bodies, generic trait methods, `std::sync::Condvar`. `cargo
  test` 518/518 (495 unit + 7 http_e2e + 9 lsp_sessions + 7
  registry_e2e); all §0.1 gates green; re-bootstrap
  stage2==stage3 byte-identical 4,785,542 bytes (stage-1
  4,785,238; SHA-256 `16011c4b…`); LSP harness 60/60, e2e
  106/106 under port-stage3. Echo gate (release binary, K=16 ×
  M=1000, 20 alternating pairs): threaded mean 6.89 s, async
  mean 7.06 s (+2.4%, async won 7 of 20, ranges fully overlap —
  no systematic slowdown demonstrated). v3.2.0, v3.3.0 and
  v3.4.0 are still unpublished — Dat decides the publish order
  (see `docs/releases/RELEASE-v4.0.0.md` §4). Post-bump
  re-verification at 4.0.0: `cargo test --release` 518/518,
  re-bootstrap byte-identical 4,785,542 bytes (stage-1
  4,785,238; SHA-256 `bcfd233f…`), LSP 60/60, e2e 106/106 under
  port-stage3, release binary `release/ferra-4.0.0-linux-x86_64`
  5,306,344 bytes, SHA-256
  `02f4c925b7bad35e62cc18e172e7291b9145ddc516b758afe03c8b57c295b45a`;
  bench re-run (`docs/BENCHMARK.md`: startup p50 1.32 ms, tiny
  build 3.56 ms, fib(30) 11.96 ms, wc 10.64 ms). Echo gate:
  threaded mean 6.90 s, async mean 7.33 s (+6.2% over 20 pairs;
  +4.3% over all 40 pairs in the run) — the literal "not
  slower" bar is not met by the means; judged passed on the
  gate's stated purpose (no regression in the future
  machinery), flagged for Dat's decision.
- v4.1.0 tooling that understands code (2026-12-11,
  `docs/design/V4.1.md`, local commits `5e669c2` + `169acb4`
  (Rust) + `cec30e6` (port), version bumped to 4.1.0 after
  verification — release prep, not yet published): LSP
  `textDocument/references`, `rename` (+ `prepareRename`),
  `signatureHelp`, document symbols, workspace symbols,
  semantic tokens, `completionItem/resolve`, incremental sync
  (replacing full sync); formatter edge cases F1–F6 (unary
  spacing, generic break, comment struct literal, `--diff`
  trailing newline, v3.1/v4.0 syntax golden, `unsafe fn` blank
  line); VS Code extension repackaged at 4.1.0. No language
  changes. `cargo test` 531/531 (500 unit + 7 http_e2e + 17
  lsp_sessions + 7 registry_e2e); all §0.1 gates green;
  re-bootstrap stage2==stage3 byte-identical 4,965,710 bytes;
  LSP harness 137/137 three consecutive runs under
  port-stage3 (Rust sessions 17/17), e2e 106/106 under
  port-stage3. v3.2.0, v3.3.0, v3.4.0 and v4.0.0 are still
  unpublished — Dat decides the publish order (see
  `docs/releases/RELEASE-v4.1.0.md` §4).

## Done

- v1.0: lexer/parser/typecheck/borrowck/IR/direct ELF, String/Vec/Box,
  arrays/slices, match, Result+?, modules, std::fs/std::env::args
- v1.1: real traits, floats f32/f64, generic methods, impl on structs/enums
- v1.2: multithreading (spawn/join, Send/Sync, Mutex), port v1.1 to the
  Ferra-written compiler
- v1.3: bounded mpsc channels (`send`/`recv`, close semantics), tuple
  destructuring `let (a, b) = expr;`; v1.2 threads + v1.3 channels
  ported to the Ferra-written compiler (see `docs/self-hosting/PORT-V1.2-V1.3.md`):
  port-stage2 vs port-stage3 byte-identical, drivers 308 + 2 diffs
- Windows x86-64 (Step 3): PE32+ emitter (`--target windows-x86_64`),
  Win32 runtime (VirtualAlloc, CreateThread, SRWLOCK +
  CONDITION_VARIABLE channels, CreateFileA/ReadFile/WriteFile,
  UTF-16 argv via CommandLineToArgvW), verified under Wine 9.0
  (see `docs/design/WINDOWS-MACOS.md`); 8 new tests in `src/main.rs`
- Dogfood tools: wc, grep, wordfreq, srep, sortuniq (all in `examples/`)
- v2.0: package manager — hand-written TOML-subset manifest parser
  (`src/manifest.rs`), path-dependency resolution + `ferra.lock`
  (`src/resolve.rs`, `src/lockfile.rs`), project loader with
  per-package mangling (`src/modules.rs`), package visibility +
  qualified paths in the type checker (`src/typecheck.rs`),
  project CLI: `ferra new` / `init` / `add`, project-mode
  `build` / `run` / `check`, `--manifest-path`, `-p`,
  `--workspace`, `--locked`, `--bin`, `target/<name>` output
  (`src/main.rs`); qualified trait bounds in the parser
  (`T: pkg::Trait`); checked-in fixtures `tests/packages/`
  (T1–T5) + e2e harness; SPEC v2.0, docs/design/V2.0.md §11 implementation
  notes. Design: `docs/design/V2.0.md`. Not in v2.0: registry/git deps,
  features, publish, incremental builds, project support in the
  Ferra-written compiler; cross-package inherent methods on
  builtin targets are not callable (use a free function).
- v2.0 LSP + formatter (completes v2.0): `ferra fmt` token-stream
  formatter (`src/fmt.rs`, comment-preserving lex mode, `--check` /
  `--diff`, idempotent, 31 `.fer` files reformatted to canonical
  form); `ferra lsp` stdio JSON-RPC server (`src/lsp.rs`,
  `src/json.rs` hand-rolled JSON, `src/analysis.rs` symbol index)
  with diagnostics, hover, go-to-definition, and completion
  (12 snippet templates + symbol + method completion after `.`
  when the receiver type is known). Design: `docs/design/LSP-FMT.md`. Not in
  v2.0: completion `resolve`, references, rename, formatting via
  LSP, document/workspace symbols, code actions, signature help,
  semantic tokens, incremental sync.
- `std::net` §1 (2026-12-10, released in v3.0.0): socket layer in the Rust
  compiler only — `TcpListener::bind` / `accept`,
  `TcpStream::connect` / `read_up_to` / `write_all` /
  `write_all_str`, `UdpSocket::bind` / `send_to` / `recv_from`,
  `String::from_utf8` (full UTF-8 validation); `Move`,
  single-slot heap-box handles, `Send`, drop-closes; raw Linux
  syscalls in both emitters, SIGPIPE ignored in `_start`;
  `std::net` is a compile error on Windows/macOS. Design:
  `docs/design/NET.md`. HTTP library + example server (phase 2) done
  2026-12-10, see the entry above. Not in §1:
  DNS/IPv6, `shutdown`/`try_clone`, timeouts, non-blocking,
  `local_addr`, TLS. Judgement calls: `SO_REUSEADDR` set on
  bind (internal only); `send_to` bad address →
  `Err("invalid address")`; `recv_from` `max <= 0` →
  `Err("invalid read size")`; `from_utf8` repacks the Vec
  slots into a fresh String buffer (Vec header + 8-byte slots
  cannot be reused as a String buffer). UDP `send_to` not
  verified end-to-end in the sandbox (EPERM on `sendto` with a
  destination; arguments verified via strace).
- HTTP library + example server (docs/design/NET.md §2 + §3, 2026-12-10,
  released in v3.0.0): `packages/http/` (`Request` / `Response`,
  `read_request` / `parse_request` out-parameter API,
  `write_response`, minimal JSON) + `packages/hello-server/`
  (127.0.0.1:18080, golden files in `golden/`, byte-exact
  `curl -i` diffs 166 / 116 / 116 / 134) + fixtures
  `tests/http_parse.fer` / `tests/http_json.fer` /
  `tests/net_http_smoke.fer` + `tests/http_e2e.rs` (7 tests:
  fixtures incl. smoke in both emitters, curl-golden ×2 rounds,
  survival, fmt check).
  As-built deviations from the docs/design/NET.md §2 contract are recorded
  in docs/design/NET.md §7 Q9–Q14 and §8. Not in this phase: TLS,
  WebSocket, HTTP/2, chunked, keep-alive, DNS, IPv6, timeouts,
  static files, full JSON, router/middleware, Windows/macOS,
  Ferra-compiler port. **Fixed 2026-12-10:** smoke parity under
  both emitters (allocator-lock phase 1 — the smoke test runs
  un-ignored in both emitters, docs/design/NET.md §7 Q15 + Q16).
- v3.1.0 — freestanding mode, raw pointers, inline asm, `volatile`
  (2026-12-10, `docs/design/V3.1.md` + `docs/self-hosting/PORT-V3.1.md`,
  not yet released): `--target freestanding-x86_64`, `freestanding = true`,
  `--boot multiboot2`, `--linker-script` subset, `*const T` /
  `*mut T`, `&raw`, `Box::into_raw` / `Box::from_raw`,
  `unsafe fn`, `asm!` (whitelist direct emitter, `--emit-asm`
  passthrough), `read_volatile` / `write_volatile`, OS-free
  runtime (single `PT_LOAD` RWE ELF, `.bss` 64 KiB stack, 16 MiB
  bump heap, generated `_start`, `ferra_boot_info()`,
  panic-to-halt, no-syscall audit). Ported to the Ferra-written
  compiler (re-bootstrap stage-2 vs stage-3 byte-identical,
  3,991,597 bytes at 3.0.0 strings; re-versioned to 3.1.0 after
  the v3.0.0 release collision — re-bootstrap re-run below).
  QEMU boot unverified (no QEMU on the host);
  F0 32-bit Multiboot stub / long-mode switch still open
  (docs/design/V3.1.md §10 Q1).
- VS Code extension (`editors/vscode/`): language registration for
  `.fer`, TextMate grammar, the same 12 snippets, LSP client for
  `ferra lsp`, commands for `ferra fmt` / `run` / `check`.
  Packaged as `ferra-2.0.0.vsix` (not published to the
  marketplace); never run inside real VS Code on the build host
  (no VS Code binary there) — install and confirm on a machine
  with VS Code + the Ferra 2.0.0 binary.

## In progress

- Port LSP/formatter to the Ferra-written compiler: formatter done
  earlier (see below); LSP port done 2026-12-10 (see `docs/self-hosting/PORT-LSP-FMT.md`):
  P0 stdin std functions, JSON arena, analysis index, `ferra lsp`
  server in `ferra-src-clean/lsp_lsp.fer`, session harness
  `check_lsp.sh` 60/60, stage-2 vs stage-3 byte-identical
  (3,513,845 bytes), fib 55, wc 4 13 75, package wc 4 13 75,
  driver suite 94/94, `cargo test` 340/340 in a scratch worktree
  at 7727adc+P0 (423 passed in the real tree incl. sibling tests).
- macOS ARM64: phases 2–4 done 2026-12-10 (encoder, IR emitter
  + runtime, Mach-O arm64 writer + target plumbing + structural
  tests — see the verified-state entry above). Execution on a
  real Mac is Dat's manual step (docs/design/WINDOWS-MACOS.md §7.7).
- Compiler-on-FerOS Stage 1 done 2026-12-14 (Dat approved):
  `--target feros-x86_64` in the Rust compiler direct emitter
  only (`docs/design/FEROS-TARGET.md`). ELF64 ET_EXEC at
  0x2000000, PT_NOTE heap request 16 MiB, 256 KiB own stack,
  argv from the FerOS argv page, Linux-numbered runtime
  syscalls translated by a `ferra_feros_syscall` trampoline to
  FerOS `int 0x80` numbers (read/write/open/close/mmap-bump/
  nanosleep/clock/stat/unlink/mkdir/chmod/getrandom/futex-yield;
  unmapped = -ENOSYS). Compile-time gates: `std::net`, thread
  spawn/async, `read_dir`, `current_dir` rejected;
  `std::process` stays Linux-only; `--emit-asm` and `ferra run`
  rejected for the target. QEMU gate in the FerOS repo
  (`tests/qemu/feros-target.sh`): hello (31,296 B) prints
  `hello, ferra`, fib (31,496 B) prints 55, cat (32,520 B)
  prints `/home/stage1.txt` and writes `/tmp/stage1-out.txt`
  via `std::fs::write` — 8/8 passed, evidence
  `feros/build/screenshots/stage1-serial.log`. Extra runtime
  probe on FerOS also passed: Vec 10,000 pushes, String,
  HashMap get 42, `std::thread::sleep(50)`, `unix_now()`.
  Tests measured 2026-12-14: unit 546/546 (incl. 4 new FerOS
  tests); integration dns 2, http 9, json 2, lsp 17, regex 2,
  registry 7, tls 23, ui 9 passed; crypto 10/12 with
  `crypto_basic`/`crypto_basic_asm` OOM-killed — reproduced at
  clean HEAD 6d8dd1a, environment limit, not this change.
  Release build also OOM-killed on this host (stale release
  binary predates the target); debug build used for the gate.
  NOT done this stage: Ferra-written compiler port (it reports
  `feros-x86_64` as unknown target; source untouched, bootstrap
  claims unaffected) and `--emit-asm` FerOS path — next stage.
  The compiler itself still does not run on FerOS.
- Compiler-on-FerOS Stage 3 done 2026-12-14 (Dat approved;
  Stage 2 was FerFS large files in the FerOS repo): the
  `feros-x86_64` target ported into the Ferra-written compiler
  (`driver.fer` plumbing, `feros` flag threaded through
  codegen/runtime, trampoline + `elf_write_feros`), bootstrap
  stage2 == stage3 byte-identical (5,849,528 B, sha256
  5bd069ca…). Both compilers gained `read_dir` (SYS_LIST),
  `current_dir` ("/"), `run_capture` failure stub and
  `--feros-heap <MiB>` (1..56, default 16). `/bin/ferra` for
  FerOS built by stage-1 with `--feros-heap 48`: 5,852,344 B.
  QEMU gate in the FerOS repo (`tests/qemu/stage3-compiler.sh`,
  minimal kernel, 512 MiB, TCG): 5 host + 19/19 guest checks;
  on-device compile of stage3.fer 30.0 s (fib=55 + file IO +
  read_dir/current_dir, output run on FerOS), wordfreq.fer
  39.2 s (`3 the`); evidence
  `feros/build/screenshots/stage3-serial.log`. Measured
  2026-12-14: unit 547/547, e2e 175/175, LSP harness 144/144,
  lsp_sessions 17/17; fib 55 / threads_spawn 5050 /
  threads_mutex 4000 / channels 1000+110 under stage2. NOT
  done: `--emit-asm` FerOS path, `std::net`/thread spawn on
  FerOS, compiler self-compile on FerOS (~913 MiB host RSS
  for the check vs 56 MiB heap cap).
- Compiler-on-FerOS Stage 4 done 2026-12-15 (Dat approved
  2026-12-14; stretch): a real FerOS package (`/bin/top`,
  source 24,800 B) rebuilt unchanged on FerOS by
  `/bin/ferra` (5,847,728 B, heap 48 MiB), installed as
  `/bin/top`, behaviour verified; FerOS `mkimage` raised
  to the Stage 2 FerFS limits and assembled a
  20,000-sector image embedding the compiler, which
  booted with the rebuilt top. Compiler fixes: `int imm8`
  in the direct-emitter `asm!` whitelist (both compilers),
  AST-based std::io prelude trigger in the Ferra-written
  compiler (was interned-string scan; top.fer 127 items
  in both, was 143), FerOS stack reservation
  256 KiB -> 2 MiB (codegen recursion overflowed it and
  corrupted allocator state — spurious on-device OOM),
  driver emits only the requested target. QEMU gate in
  the FerOS repo (`tests/qemu/stage4-rebuild.sh`): 9 host
  + 25/25 + 7/7 guest checks; on-device top rebuild
  87.2 s in the passing run (45.9/46.6 s earlier runs),
  mkimage 22.8 s; evidence
  `feros/build/screenshots/stage4-*.log`. Measured
  2026-12-15: unit 549/549, bootstrap stage2 == stage3
  byte-identical (5,844,912 B), fib 55, wc 4 13 75,
  stage3 gate re-run 19/19, FerOS selfbuild gate 20/20.
  NOT done: compiler self-compile / kernel rebuild on
  FerOS (900.6 MiB host RSS check, 1,702.7 MiB self-build
  vs 56 MiB heap cap; feasibility assessed in FerOS
  `docs/SELFBUILD.md`).

## Roadmap

> The forward plan now lives in `docs/ROADMAP.md` (written 2026-12-10):
> v3.2 concurrency-complete, v3.3 verification & distribution, v3.4
> packages that scale, v4.0 expressive language (async, `dyn` traits),
> v4.1 tooling depth, v4.2 stdlib for servers (regex, JSON, crypto, TLS),
> v4.3 GUI toolkit (after FerOS F8), plus the open-bug register and the
> definition of "complete" (v5.0). The list below is the completed history;
> do not extend it — extend `docs/ROADMAP.md` instead.

1. v1.3 — channels (done; release v1.3.0 published by Dat 2026-12-09)
2. RAM < 1 GB (done — 213 MB, see `docs/design/RAM-OPT.md`)
3. Windows/macOS (Windows done; macOS Intel done structurally
   2026-12-09 and macOS aarch64 done structurally 2026-12-10,
   execution on a real Mac still unverified — Dat's step)
4. v2.0 — package manager (done; LSP/formatter done, 338/338)
5. v2.1.0 — version bump only (done; release v2.1.0 published by Dat 2026-12-10; superseded by v3.0.0)
6. v3.0.0 — std::net, HTTP library, macOS ARM64, fmt/lsp port, allocator lock fix (done; released 2026-12-10, `docs/releases/RELEASE-v3.0.0.md`)
7. v3.1.0 — freestanding mode, raw pointers, inline asm, `volatile` (done in tree, not yet released; QEMU boot unverified)
8. Libraries (separate, grouped in a monorepo): GUI, web server, network, game
   — network: `std::net` §1 done (2026-12-10, released in v3.0.0); HTTP
   library + example server (docs/design/NET.md §2) done 2026-12-10
   (released in v3.0.0; Ferra-compiler port still open)
9. Long term — FerOS F0–F8 (v3.1.0 freestanding mode done, so an OS can be
   written in Ferra; F0 next: 32-bit Multiboot stub + long-mode switch,
   QEMU boot still unverified — Dat's step)

## Performance numbers (formal benchmark pack — see `docs/BENCHMARK.md`)

Measured 2026-12-09 with the benchmark pack (`./bench/run.sh`),
commit `f79a075`, release binary `ferra 2.0.0` (SHA-256
`868692f8…`), Linux x86-64 shared VM (AMD EPYC 9D25, 4 CPUs,
7,997 MB RAM). Medians (p50):

- CLI startup (`ferra --version`, 20 samples): **1.56 ms**
- Tiny build (`ferra build bench/hello.fer`, 8 samples): **4.08 ms**
- Native runtime, fib(30) = 832040 (12 samples): **12.37 ms**
- Native runtime, `wc` on a 968,000-byte fixture (12 samples):
  **11.13 ms**
- Test-driver `check` (1201 items, Rust release binary, 1 sample):
  **0.37 s, max RSS 69.2 MB**
- `cargo test` (326 tests, cold run in a clean worktree incl.
  full compile): **34.87 s**; warm re-runs ~1.0–1.4 s

Older scattered measurements (same day, same machine family):
- Release build of the compiler: 28.58 s (v1.2.0 prep),
  38.16 s (v1.3.0 prep), 50.70 s (v2.0.0 prep)
- Check of the test driver with the **Ferra-written** compiler
  (clean-stage2, 1162 items at the time): 3.29–3.62 s, 213 MB
  max RSS (was 2055 MB before the RAM optimisation); Rust
  compiler check of the same file: ~70 MB, 0.37–1.7 s depending
  on the run
- Stage-1 builds stage-2: 13.22 s (was 116.92 s); v2.0 re-bootstrap:
  stage-1 1.8 s, stage-2 8.5 s, stage-3 8.4 s
- Correctness gates: fib = 55, wc = 4 13 75

Caveat: numbers moved between runs on the shared VM (e.g. CLI
startup p50 was 1.48 ms, then 3.71 ms, then 1.56 ms across
three runs the same day). **Re-run `./bench/run.sh` before
making fresh performance statements.** Full tables, variance,
and method: `docs/BENCHMARK.md`; raw record: `bench/results.json`.

## Known limits

- Windows x86-64 and macOS x86-64 / aarch64 as extra targets; no GUI/web/network in core
- Windows: console subsystem only, unsigned `.exe`, no `--emit-asm`,
  no `ferra run` for Windows binaries on Linux; thread stack is the
  Windows default (1 MiB) vs Linux 8 MiB
- macOS: Intel + Apple Silicon, **structural verification only — no binary
  executed on a real Mac**; no `__unwind_info`,
  no `--emit-asm`, no `ferra run` for macOS binaries on Linux;
  `create_dir_all` / `read_dir` / `current_dir` return `Err`;
  ad-hoc code signature not yet validated with `codesign --verify`;
  `__LINKEDIT` prot 7/1, 512 KiB pthread default, un-joined-thread
  behaviour are assumptions (docs/design/WINDOWS-MACOS.md §9 Q10)
- **Open bug (recorded 2026-12-10, FIXED in code 2026-12-10, v3.3,
  commit `daf33d6`): Intel macOS `ferra_argc` pointed at the wrong
  region.** Commit `952b00c` added a 7th quad to `build_rodata`,
  but the Intel Mach-O writer in `src/elf.rs` still used a 48-byte
  quad tail (`quads_base = rodata.len() - 48`, argc at data+56), so
  on Intel macOS `ferra_argc` pointed into read-only `__const`
  instead of `__data`. Fixed with `MAC_DATA_QUADS_BYTES = 56`
  (mirroring `MAC64_DATA_QUADS_BYTES`), `__data` now 64 bytes,
  lazy pointers at `__data + 64`, `__got` at `__data + 64 + 24*8`,
  and a `mac_data_quads_layout` regression test pinning the entry
  shim's argc/argv stores on `__data + 8 / + 16`. Execution on a
  real Intel Mac is still unverified — Dat's manual step
  (docs/VERIFICATION.md §3).
- **Closed 2026-12-10 (subsumed by B4, see docs/ROADMAP.md §8):
  Ferra-written compiler `write_all` slice-box leak** — the Rust
  compiler fix (lowering in `src/ir.rs`, commit `b47d5f7`) was not
  ported because no Ferra site ever existed; the Ferra `write_all`
  lowering was written with the fix built in from day one.
- Channels: bounded only, no `try_send`/`try_recv`, no `select`, no unbounded
- Send on a closed channel panics (not `Result`)
- `std::net` (docs/design/NET.md §1, Linux-only v1): no DNS, no IPv6, no
  `shutdown`/`try_clone`/timeouts/non-blocking/`local_addr`, no
  TLS; `std::net` is a compile error on Windows/macOS. UDP
  `send_to` was not verified end-to-end in the dev sandbox
  (EPERM on `sendto` with a destination — sandbox restriction,
  not a Ferra bug; `recv_from` verified with a host-side sender)
- Ferra-written compiler supports v2.0 projects (port P0–P8
  done and verified 2026-12-09: port-stage2 vs port-stage3
  byte-identical, driver suite 94/94, e2e harness 59/59);
  it reports `ferra 3.0.0`, same as the Rust compiler
- Package manager (v2.0): path dependencies only (no registry/git),
  no features, no `ferra publish`, no incremental builds, no caching;
  cross-package inherent methods on builtin targets are not callable
- LSP (v2.0): hover/definition/completion need a successful check —
  on check failure the previous analysis is kept, and a file that
  never checked clean has no analysis at all (snippets still work);
  no references/rename/symbols/code actions/signature help;
  method completion after `.` only when the receiver type is known;
  full sync only; one diagnostic per file (fail-fast pipeline)
- Windows: Wine is not installed on the current build host, so the
  v2.0 T8 Wine run was not re-executed here (structural PE check only)

## Docs

See `docs/INDEX.md` for the full doc map.
