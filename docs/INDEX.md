# Ferra — Documentation Index

All Ferra documentation is in English. Paths are relative to the repo root.
For current project status, start with `.agents/plan.md`.

## Reference

- `README.md` — overview, install, quick start
- `docs/SPEC.md` — language specification (current: v3.0)
- `docs/FAQ.md` — frequently asked questions; shipped / not-yet tables from verified state only
- `docs/BENCHMARK.md` — benchmark pack: measured p50 table, machine/commit/binary, variance, re-run rules (raw record `bench/results.json`, runner `bench/run.sh`)
- `docs/DOGFOOD.md` — limitations actually hit writing real tools (items 1–13)
- `.agents/plan.md` — living project plan: verified state, done / in progress / roadmap, known limits

## Design (`docs/design/`)

- `PLAN.md` — original build plan (Phase 0–8)
- `V1.1.md` + `V1.1-WORKLOG.md` — v1.1: traits, floats, generic methods
- `V1.2.md` — v1.2: multithreading
- `V1.3.md` — v1.3: channels
- `V2.0.md` — v2.0: package manager, plus implementation notes (§11)
- `NET.md` — `std::net` (TCP/UDP sockets) + HTTP library (`packages/http/`) and example server (`packages/hello-server/`)
- `LSP-FMT.md` — v2.0: formatter + language server, plus implementation notes
- `WINDOWS-MACOS.md` — Windows (PE32+) and macOS (Mach-O x86-64 + ARM64) targets: design + implementation record; macOS verified structurally only
- `RAM-OPT.md` — slab/arena allocator design + measured numbers (213 MB)
- `FEROS.md` — FerOS, the OS to be written in Ferra. Design only, nothing implemented

## Self-hosting (`docs/self-hosting/`)

- `BOOTSTRAP.md` — self-hosting gap assessment (38 verified gaps)
- `PORT-V1.1.md` — porting v1.1 to the Ferra-written compiler
- `PORT-V1.2-V1.3.md` — porting threads + channels (55 gaps, re-bootstrap stage-1→2→3)
- `PORT-V2.0.md` — porting the package manager (gaps G01–G55, phases P0–P8; port-stage2 vs port-stage3 byte-identical, driver suite 94/94, e2e harness 59/59, verified 2026-12-09)
- `PORT-LSP-FMT.md` — porting `ferra fmt` + `ferra lsp` (gaps G01–G24; session harness `ferra-src-clean/check_lsp.sh` 60/60, stage-2 vs stage-3 byte-identical)
- `ferra-src/STRUCTURE.md` — canonical compiler structure
- `ferra-src/STAGE1.md` — bootstrap profiling, RAM / freelist notes
- `ferra-src-clean/REBUILD.md` — clean-rebuild audit
- `ferra-src-clean/CLEAN_BOOTSTRAP.md` — clean bootstrap gates

## Release notes (`docs/releases/`)

- `RELEASE-v1.0.md`, `RELEASE-v1.2.md`, `RELEASE-v1.3.md`, `RELEASE-v2.0.md`, `RELEASE-v2.1.0.md`, `RELEASE-v3.0.0.md`

## Tooling

- `tooling/README.md` — installer (`install.sh` for Linux/macOS, `install.ps1` for Windows): downloads a release binary, verifies SHA-256, installs to `~/.local/bin`
- `editors/vscode/README.md` — VS Code extension (not published to the marketplace)
- `bench/README.md` — benchmark runner
