# Ferra — Project Plan

Living plan for the Ferra programming language. All docs in English.
Updated: 2026-12-09. Current version: **2.0.0** (SPEC v2.0).

## What Ferra is

A memory-safe, no-GC programming language compiling straight to machine code
(Linux x86-64 ELF, no LLVM, no `as`/`ld`). Rust-like syntax, ownership +
simplified borrow checker, no null, no raw pointers in safe code.
Compiler written in Rust first, then self-hosted in Ferra (stage-1 → 2 → 3).

## Verified state (2026-12-09)

- `cargo test`: **326/326 pass** (274 v2.0 baseline + 33 formatter + 19 LSP)
- `ferra --version`: `ferra 2.0.0`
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
- Bootstrap: clean-stage2 vs clean-stage3 byte-identical
  (2,081,489 bytes), built from the committed `ferra-src-clean/`
  source; test driver built by clean-stage2 runs 56/56.
  Port lineage: port-stage2 vs port-stage3 byte-identical
  (2,236,272 bytes) — the Ferra-written compiler now supports
  v1.2 threads + v1.3 channels (see `PORT-V1.2-V1.3.md` §0.5);
  test drivers under port-stage2: 308 passed + 2 documented
  differences, 0 failed.
- RAM: compiling large files peaks at **213 MB RSS** (was ~2.05 GB) —
  slab/arena allocator, see `RAM-OPT.md`; test-driver `check` 3.3 s
  (Rust compiler: ~61 MB, 1.5 s)
- GitHub: `datnp1003/ferra`, `main` at `1a78548c73d615100248565511de7712a698576c` (v2.0 package manager).
  Local HEAD: `3abeb66` (v2.0 package manager).
  v2.0 commits: `708c6e4` (phases 1–3), `252685d` (phase 4),
  `cb2a09f` (phase 5), `a8b1785` (phase 6), `3abeb66` (phases 7–8).
- Release v1.3.0: published by Dat on 2026-12-09
  (https://github.com/datnp1003/ferra/releases/tag/v1.3.0).
  Release v2.0.0: prepared (`RELEASE-v2.0.md`, binary
  `release/ferra-2.0.0-linux-x86_64`, SHA-256
  `b6663f7fb9f4c9ada12f3e3ae9e161703ae7994e167775b788d059e47e74f71e`),
  **not published** — the GitHub connector has no
  `create_release`/`create_tag`/upload tool, so Dat must tag + create
  the release manually.
- Release v1.2.0: prepared, **not published** — the GitHub connector has no
  `create_release`/`create_tag`/upload tool, so Dat must tag + create the
  release manually. Binary: `release/ferra-1.2.0-linux-x86_64`
  (SHA-256 `dd499d067b65d7ed3d573f1612fda20a70475fc666782143dc76b496655db632`).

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

## In progress

- macOS port (Mach-O): design sketched in `WINDOWS-MACOS.md` §2.5,
  not implemented; no runner on the Linux build host, so
  verification would be structural only.

## Roadmap

1. v1.3 — channels (done; release v1.3.0 published by Dat 2026-12-09)
2. RAM < 1 GB (done — 213 MB, see `RAM-OPT.md`)
3. Windows/macOS (Windows done; macOS remaining)
4. v2.0 — package manager (done; release v2.0.0 prepared, not published;
  LSP/formatter done, 326/326)
5. Libraries (separate, grouped in a monorepo): GUI, web server, network, game
6. Long term — freestanding mode, raw pointers, inline asm, so an OS can be
   written in Ferra

## Performance numbers (scattered, no formal benchmark pack yet)

Measured so far (2026-12-09, Linux x86-64):
- Release build of the compiler: 28.58 s
- `cargo test` (274 tests): ~1 s
- Check of the 1162-item test driver: 3.29–3.62 s, 213 MB max RSS
  (was 2055 MB before the RAM optimisation); Rust compiler: ~61 MB, 1.5 s
- Stage-1 builds stage-2: 13.22 s (was 116.92 s); v2.0 re-bootstrap:
  stage-1 1.8 s, stage-2 8.5 s, stage-3 8.4 s
- Correctness gates: fib = 55, wc = 4 13 75 (runtime not timed)

Not yet measured: CLI startup time, tiny-program build time, program
runtime. TODO (after the toolchain is complete): build a formal benchmark
pack like Thagore's — CLI startup p50, tiny build p50, native runtime p50,
with the benchmark commit recorded — and publish the numbers in the docs.

## Known limits

- Windows x86-64 only as a second target; no macOS, no GUI/web/network in core
- Windows: console subsystem only, unsigned `.exe`, no `--emit-asm`,
  no `ferra run` for Windows binaries on Linux; thread stack is the
  Windows default (1 MiB) vs Linux 8 MiB
- Channels: bounded only, no `try_send`/`try_recv`, no `select`, no unbounded
- Send on a closed channel panics (not `Result`)
- Ferra-written compiler does not yet support v2.0 projects
  (port deferred); it reports `ferra 1.3.0`, Rust compiler
  `ferra 2.0.0` (different feature levels by design;
  `s1-version` harness check fails)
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
