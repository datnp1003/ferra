# Ferra — Documentation Index

All Ferra documentation is in English. Paths are relative to the repo root.
For current project status, start with `.agents/plan.md`.

## Reference

- `README.md` — overview, install, quick start
- `docs/SPEC.md` — language specification (current: v4.0)
- `docs/ROADMAP.md` — development roadmap v3.2.0 → complete (v3.3–v4.3 milestones, open-bug register, definition of done)
- `docs/FAQ.md` — frequently asked questions; shipped / not-yet tables from verified state only
- `docs/BENCHMARK.md` — benchmark pack: measured p50 table, machine/commit/binary, variance, re-run rules (raw record `bench/results.json`, runner `bench/run.sh`)
- `docs/VERIFICATION.md` — v3.3 verification report: per-target what was executed where, measured outputs, and what remains unverified with the exact manual step for Dat (B1/B3/B5/B6)
- `docs/DOGFOOD.md` — limitations actually hit writing real tools (items 1–13)
- `.agents/plan.md` — living project plan: verified state, done / in progress / roadmap, known limits

## Design (`docs/design/`)

- `docs/design/PLAN.md` — original build plan (Phase 0–8)
- `docs/design/V1.1.md` + `docs/design/V1.1-WORKLOG.md` — v1.1: traits, floats, generic methods
- `docs/design/V1.2.md` — v1.2: multithreading
- `docs/design/V1.3.md` — v1.3: channels
- `docs/design/V2.0.md` — v2.0: package manager, plus implementation notes (§11)
- `docs/design/V3.1.md` — v3.1.0: freestanding mode, raw pointers, inline asm, `volatile`, OS-free runtime (the FerOS prerequisites; implemented + ported 2026-12-10, QEMU boot closed by FerOS F0)
- `docs/design/V3.2.md` — v3.2.0: concurrency, complete — atomics, `sleep`/`yield_now`, scoped threads, channel `try_send`/`try_recv`/`select`/unbounded, `Mutex::try_lock` + poisoning rule, futex Mutex (implemented + ported 2026-12-10; send-on-closed Q7/B8 still open pending Dat)
- `docs/design/V3.4.md` — v3.4.0: packages that scale — registry + git dependencies, `ferra publish`, `ferra clean`, incremental builds (fingerprint), caching under `~/.ferra/`, `--offline`; `[features]` deferred to v4.x (implemented + ported 2026-12-10)
- `docs/design/V4.1.md` — v4.1.0: tooling that understands code — LSP references/rename/signature help/document + workspace symbols/semantic tokens/completion resolve/incremental sync, formatter edge cases F1–F6, VS Code extension repackaged at 4.1.0 (implemented + ported 2026-12-11)
- `docs/design/NET.md` — `std::net` (TCP/UDP sockets) + HTTP library (`packages/http/`) and example server (`packages/hello-server/`)
- `docs/design/LSP-FMT.md` — v2.0: formatter + language server, plus implementation notes
- `docs/design/WINDOWS-MACOS.md` — Windows (PE32+) and macOS (Mach-O x86-64 + ARM64) targets: design + implementation record; macOS verified structurally only
- `docs/design/RAM-OPT.md` — slab/arena allocator design + measured numbers (213 MB)
- `docs/design/FEROS.md` — FerOS, the OS to be written in Ferra. Design only, nothing implemented

## Self-hosting (`docs/self-hosting/`)

- `docs/self-hosting/BOOTSTRAP.md` — self-hosting gap assessment (38 verified gaps)
- `docs/self-hosting/PORT-V1.1.md` — porting v1.1 to the Ferra-written compiler
- `docs/self-hosting/PORT-V1.2-V1.3.md` — porting threads + channels (55 gaps, re-bootstrap stage-1→2→3)
- `docs/self-hosting/PORT-V2.0.md` — porting the package manager (gaps G01–G55, phases P0–P8; port-stage2 vs port-stage3 byte-identical, driver suite 94/94, e2e harness 59/59, verified 2026-12-09)
- `docs/self-hosting/PORT-LSP-FMT.md` — porting `ferra fmt` + `ferra lsp` (gaps G01–G24; session harness `ferra-src-clean/check_lsp.sh` 60/60, stage-2 vs stage-3 byte-identical)
- `docs/self-hosting/PORT-V3.1.md` — porting v3.1.0 (freestanding, raw pointers, inline asm, `volatile`) to the Ferra-written compiler (gaps G01–G07; re-bootstrap stage-2 vs stage-3 byte-identical, freestanding ELFs byte-identical to the Rust compiler's; QEMU boot closed by FerOS F0)
- `docs/self-hosting/PORT-V3.2.md` — porting v3.2.0 (concurrency + `std::net` TCP) to the Ferra-written compiler (B2 subsumed by B4, loader let-tuple bug, Never-block fix, net port issues; re-bootstrap stage-2 vs stage-3 byte-identical 4,231,583 bytes; UDP remains)
- `docs/self-hosting/PORT-V3.4.md` — porting v3.4.0 (registry/git deps, publish/clean, incremental builds) to the Ferra-written compiler (`&tuple.N` miscompile found by the stale-second-build diagnosis; re-bootstrap stage-2 vs stage-3 byte-identical 4,470,453 bytes; e2e harness 81/81)
- `docs/self-hosting/PORT-V4.0.md` — porting v4.0.0 (async/dyn/assoc/defaults/generic trait methods/Condvar/impl Trait) to the Ferra-written compiler (kind-word load-from-vtable bug, async-name arena bug, Let-arm annotation bug; re-bootstrap stage-2 vs stage-3 byte-identical 4,785,542 bytes; e2e harness 106/106; LSP harness 60/60)
- `ferra-src/STRUCTURE.md` — canonical compiler structure
- `ferra-src/STAGE1.md` — bootstrap profiling, RAM / freelist notes
- `ferra-src-clean/REBUILD.md` — clean-rebuild audit
- `ferra-src-clean/CLEAN_BOOTSTRAP.md` — clean bootstrap gates

## Release notes (`docs/releases/`)

- `docs/releases/RELEASE-v1.0.md`, `docs/releases/RELEASE-v1.2.md`, `docs/releases/RELEASE-v1.3.md`, `docs/releases/RELEASE-v2.0.md`, `docs/releases/RELEASE-v2.1.0.md`, `docs/releases/RELEASE-v3.0.0.md`, `docs/releases/RELEASE-v3.1.0.md`, `docs/releases/RELEASE-v3.2.0.md`, `docs/releases/RELEASE-v3.3.0.md`, `docs/releases/RELEASE-v3.4.0.md`, `docs/releases/RELEASE-v4.0.0.md`, `docs/releases/RELEASE-v4.1.0.md`

## Tooling

- `tooling/README.md` — installer (`install.sh` for Linux/macOS, `install.ps1` for Windows): downloads a release binary, verifies SHA-256, installs to `~/.local/bin`
- `editors/vscode/README.md` — VS Code extension (not published to the marketplace)
- `bench/README.md` — benchmark runner
