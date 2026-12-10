# Ferra — Project Plan

Living plan for the Ferra programming language. All docs in English.
Updated: 2026-12-10. Current version: **2.1.0** (SPEC v2.1).

## What Ferra is

A memory-safe, no-GC programming language compiling straight to machine code
(Linux x86-64 ELF, no LLVM, no `as`/`ld`). Rust-like syntax, ownership +
simplified borrow checker, no null, no raw pointers in safe code.
Compiler written in Rust first, then self-hosted in Ferra (stage-1 → 2 → 3).

## Verified state (2026-12-09)

- `cargo test`: **338/338 pass** (326 baseline + 12 new: 1 SHA-256
  unit test + 8 macOS structural tests in `src/main.rs` + 3 from
  the parallel port coordinator's uncommitted work)
- `ferra --version`: `ferra 2.1.0`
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
  (WINDOWS-MACOS.md §7.5). Q10 resolved in WINDOWS-MACOS.md
  §9: entry registers verified from `dyldStartup.s`,
  stub-helper shape corrected (15-byte header +
  `dyld_stub_binder` bind into `__got`), CodeDirectory
  assumptions (0x20200, big-endian fields, 20-byte SuperBlob
  header), cpusubtype 3, setstacksize failure panics OOM.
  Known limits: no `macos-aarch64`, no `__unwind_info`,
  `create_dir_all` / `read_dir` / `current_dir` return `Err`
  on macOS, signature not yet validated with
  `codesign --verify`.
- Bootstrap: clean-stage2 vs clean-stage3 byte-identical
  (2,081,489 bytes), built from the committed `ferra-src-clean/`
  source; test driver built by clean-stage2 runs 56/56.
  Port lineage: port-stage2 vs port-stage3 byte-identical
  (2,236,272 bytes) — the Ferra-written compiler now supports
  v1.2 threads + v1.3 channels (see `PORT-V1.2-V1.3.md` §0.5);
  test drivers under port-stage2: 308 passed + 2 documented
  differences, 0 failed.
- v2.0 port to the Ferra-written compiler (see `PORT-V2.0.md`):
  P0 DONE (three new std functions + SPEC.md:289 fix, verified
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
  slab/arena allocator, see `RAM-OPT.md`; test-driver `check` 3.3 s
  (Rust compiler: ~61 MB, 1.5 s)
- GitHub: `datnp1003/ferra`, `main` at `b70bbd4f3e77011b404b04653b4e8ad7078f88f2` (v2.1.0 bump, pushed 2026-12-10).
  Local HEAD: `d66b0b4` (v2.1.0 version bump, no feature changes).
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
- Release v2.1.0: **prepared from HEAD `d66b0b4`** (`RELEASE-v2.1.0.md`,
  binary `release/ferra-2.1.0-linux-x86_64`, 3,633,328 bytes, SHA-256
  `cd1b3ce4ae29fe936322c73ae8e2b0c13aa08576561f13441d063e01633883c2`,
  `cargo test` 338/338, all gates green 2026-12-10), **not published**
  — Dat must tag v2.1.0 and create the release manually, and upload
  the binary + SHA256SUMS so the installer can fetch it.
- Release v2.0.0: **skipped by Dat's decision** (2026-12-10) — no
  separate v2.0.0 release; v2.1.0 is the first published release
  after v1.3.0. The v2.0.0 preps (commit `37189d2`, binary SHA-256
  starting `868692f8…`, and commit `658118f`, 274 tests, binary
  SHA-256 starting `b6663f7f…`) are superseded — do not use those
  binaries or tag `37189d2` / `658118f`.

## Done

- v1.0: lexer/parser/typecheck/borrowck/IR/direct ELF, String/Vec/Box,
  arrays/slices, match, Result+?, modules, std::fs/std::env::args
- v1.1: real traits, floats f32/f64, generic methods, impl on structs/enums
- v1.2: multithreading (spawn/join, Send/Sync, Mutex), port v1.1 to the
  Ferra-written compiler
- v1.3: bounded mpsc channels (`send`/`recv`, close semantics), tuple
  destructuring `let (a, b) = expr;`; v1.2 threads + v1.3 channels
  ported to the Ferra-written compiler (see `PORT-V1.2-V1.3.md`):
  port-stage2 vs port-stage3 byte-identical, drivers 308 + 2 diffs
- Windows x86-64 (Step 3): PE32+ emitter (`--target windows-x86_64`),
  Win32 runtime (VirtualAlloc, CreateThread, SRWLOCK +
  CONDITION_VARIABLE channels, CreateFileA/ReadFile/WriteFile,
  UTF-16 argv via CommandLineToArgvW), verified under Wine 9.0
  (see `WINDOWS-MACOS.md`); 8 new tests in `src/main.rs`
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
  (T1–T5) + e2e harness; SPEC v2.0, V2.0.md §11 implementation
  notes. Design: `V2.0.md`. Not in v2.0: registry/git deps,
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
  when the receiver type is known). Design: `LSP-FMT.md`. Not in
  v2.0: completion `resolve`, references, rename, formatting via
  LSP, document/workspace symbols, code actions, signature help,
  semantic tokens, incremental sync.
- VS Code extension (`editors/vscode/`): language registration for
  `.fer`, TextMate grammar, the same 12 snippets, LSP client for
  `ferra lsp`, commands for `ferra fmt` / `run` / `check`.
  Packaged as `ferra-2.0.0.vsix` (not published to the
  marketplace); never run inside real VS Code on the build host
  (no VS Code binary there) — install and confirm on a machine
  with VS Code + the Ferra 2.0.0 binary.

## In progress

- Port v2.0 to the Ferra-written compiler (parallel coordinator;
  uncommitted changes in `ferra-src-clean/` and `src/ir.rs` /
  `src/typecheck.rs` — not mine, do not stage).
- VS Code extension (parallel coordinator).

## Roadmap

1. v1.3 — channels (done; release v1.3.0 published by Dat 2026-12-09)
2. RAM < 1 GB (done — 213 MB, see `RAM-OPT.md`)
3. Windows/macOS (Windows done; macOS done structurally 2026-12-09,
   execution on a real Mac still unverified — Dat's step)
4. v2.0 — package manager (done; LSP/formatter done, 338/338)
5. v2.1.0 — version bump only (done; release v2.1.0 prepared, not published)
5. Libraries (separate, grouped in a monorepo): GUI, web server, network, game
6. Long term — freestanding mode, raw pointers, inline asm, so an OS can be
   written in Ferra

## Performance numbers (formal benchmark pack — see `BENCHMARK.md`)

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
and method: `BENCHMARK.md`; raw record: `bench/results.json`.

## Known limits

- Windows x86-64 and macOS x86-64 as extra targets; no GUI/web/network in core
- Windows: console subsystem only, unsigned `.exe`, no `--emit-asm`,
  no `ferra run` for Windows binaries on Linux; thread stack is the
  Windows default (1 MiB) vs Linux 8 MiB
- macOS: Intel only, **structural verification only — no binary
  executed on a real Mac**; no `macos-aarch64`, no `__unwind_info`,
  no `--emit-asm`, no `ferra run` for macOS binaries on Linux;
  `create_dir_all` / `read_dir` / `current_dir` return `Err`;
  ad-hoc code signature not yet validated with `codesign --verify`;
  `__LINKEDIT` prot 7/1, 512 KiB pthread default, un-joined-thread
  behaviour are assumptions (WINDOWS-MACOS.md §9 Q10)
- Channels: bounded only, no `try_send`/`try_recv`, no `select`, no unbounded
- Send on a closed channel panics (not `Result`)
- Ferra-written compiler supports v2.0 projects (port P0–P8
  done and verified 2026-12-09: port-stage2 vs port-stage3
  byte-identical, driver suite 94/94, e2e harness 59/59);
  it reports `ferra 2.1.0`, same as the Rust compiler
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
