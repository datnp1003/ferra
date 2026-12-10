# Ferra — Docs Index

All Ferra documentation is in English. Files live at the repo root
(`workspace/work/ferra-lang/`) unless noted.

## Core

- `SPEC.md` — language specification (current: v2.1)
- `PLAN.md` — original build plan (9 phases, Phase 0–8)
- `README.md` — project README, quick start
- `docs/FAQ.md` — frequently asked questions, Thagore style: every
  answer from verified state only, with shipped / not-yet tables
- `.agents/plan.md` — living project plan: verified state, done / in progress /
  roadmap, known limits (start here for project status)

## Version docs

- `V1.1.md` + `V1.1-WORKLOG.md` — v1.1 scope (traits, floats, generic methods)
- `V1.2.md` — v1.2 design (multithreading)
- `V1.3.md` — v1.3 design (channels)
- `V2.0.md` — v2.0 design (package manager) + implementation notes (§11)
- `NET.md` — `std::net` (TcpListener/TcpStream/UdpSocket) + HTTP library design: blocking sockets, thread-per-connection, exact example-server contract; §1 (socket layer) and §2 + §3 (HTTP library package `packages/http/` + example server `packages/hello-server/`) implemented 2026-12-10 — see NET.md §8 for the measured notes; blocked gates: smoke parity under both emitters (NET.md §7 Q15 + Q16)
- `LSP-FMT.md` — v2.0 design (formatter + LSP, incl. completion/snippets) + implementation notes
- `editors/vscode/README.md` — VS Code extension: install, settings, usage (not published to the marketplace)
- `tooling/README.md` — automatic installer (`tooling/install.sh` for
  Linux/macOS, `tooling/install.ps1` for Windows): downloads a release
  binary, verifies SHA-256, installs to `~/.local/bin`
- `PORT-V1.1.md` — porting v1.1 to the Ferra-written compiler
- `PORT-V1.2-V1.3.md` — porting v1.2 threads + v1.3 channels to the
  Ferra-written compiler (55 gaps, re-bootstrap stage-1→2→3)
- `PORT-V2.0.md` — porting v2.0 package manager to the Ferra-written
  compiler (55 gaps G01–G55, phases P0–P8; all done and verified
  2026-12-09: port-stage2 vs port-stage3 byte-identical, driver
  suite 94/94, e2e harness 59/59)
- `PORT-LSP-FMT.md` — porting `ferra lsp` + `ferra fmt` to the
  Ferra-written compiler (gaps G01–G24; fmt ported 2026-12-09,
  LSP ported 2026-12-10: P0 stdin std functions, JSON arena,
  analysis index, `ferra lsp` server, session harness
  `ferra-src-clean/check_lsp.sh` 60/60, stage-2 vs stage-3
  byte-identical 3,513,845 bytes)
- `BOOTSTRAP.md` — self-hosting gap assessment (38 verified gaps)
- `RELEASE-v1.0.md` — v1.0.0 release notes (prepared, not published)
- `RELEASE-v1.2.md` — v1.2.0 release notes (prepared, not published)

## Compiler internals

- `WINDOWS-MACOS.md` — Windows/macOS port design + implementation record (PE32+ first, Mach-O second): target flag, calling convention, syscall → Win32 API mapping, runtime changes, test plan, measured Wine results; macOS implemented structurally 2026-12-09 (execution on a real Mac unverified)
- `BENCHMARK.md` — formal benchmark pack: measured p50 table, machine/commit/binary, run-to-run variance, re-run rules; raw record `bench/results.json`, runner `bench/run.sh`
- `ferra-src/STRUCTURE.md` — canonical compiler structure (25 Ferra files)
- `ferra-src/STAGE1.md` — bootstrap profiling, RAM / freelist notes
- `RAM-OPT.md` — RAM optimisation: slab/arena allocator design + measured numbers (213 MB)
- `ferra-src-clean/REBUILD.md` — clean-rebuild audit
- `ferra-src-clean/CLEAN_BOOTSTRAP.md` — clean bootstrap gates

## FerOS

- `FEROS.md` — official design for FerOS, the OS to be written in
  Ferra (server first, monolithic kernel, QEMU virtio drivers,
  ELF64 only, v3.0 prerequisites). Restructured 2026-12-10 into
  10 module groups (M1 boot/core … M10 UI/GPU) with a dependency /
  impact table (§2) and a module-to-phase map (§13.1); M8 user
  management, directory tree (§8.2), M10 UI/GPU — all after F8.
  Design only, nothing implemented.

## Dogfood / limitations

- `DOGFOOD.md` — limitations actually hit writing real tools (items 1–13)

## Source layout

- `src/` — Rust-written compiler (~17,500 lines)
- `ferra-src/` — Ferra-written compiler, first lineage (~33,500 lines, 32 files)
- `ferra-src-clean/` — Ferra-written compiler, clean lineage (23 files)
- `examples/` — real CLI tools in Ferra: wc, grep, wordfreq, srep, sortuniq
- `packages/` — example packages (v2.0 dogfood): text-utils library + CLI tools using it, diamond fixture
- `tests/` — Ferra test programs (fib, traits, floats, threads, channels, …)
- `tests/packages/` — checked-in multi-package fixtures (T1–T5 of V2.0.md §8), built by the e2e harness in `src/main.rs`
