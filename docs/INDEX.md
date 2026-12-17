# Ferra — Documentation Index

All Ferra documentation is in English. Paths are relative to the repo root.
For current project status, start with `.agents/plan.md`.

## Reference

- `README.md` — overview, install, quick start
- `LICENSE` — MIT License
- `docs/SPEC.md` — language specification (current: v4.10.1)
- `docs/COMPATIBILITY.md` — compatibility, versioning, editions and deprecation policy from v4.9.0 onward
- `docs/ROADMAP.md` — development roadmap v3.2.0 → complete (v3.3–v4.5 milestones, open-bug register, definition of done)
- `docs/FAQ.md` — frequently asked questions; shipped / not-yet tables from verified state only
- `docs/BENCHMARK.md` — benchmark pack: measured p50 table, machine/commit/binary, variance, re-run rules (raw record `bench/results.json`, runner `bench/run.sh`)
- `docs/VERIFICATION.md` — v3.3 verification report: per-target what was executed where, measured outputs, and what remains unverified with the exact manual step for Dat (B1/B3/B5/B6)
- `docs/DOGFOOD.md` — limitations actually hit writing real tools (items 1–15)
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
- `docs/design/V4.2.md` — v4.2.0: standard library for servers — DNS + IPv6 in `std::net`, regex (linear-time, no backtracking), full JSON, crypto (SHA-256/384/512, HMAC/HKDF, AES-GCM, ChaCha20-Poly1305, X25519, P-256/P-384/P-521, RSA), TLS 1.3 from scratch in Ferra (3 cipher suites, ECDHE, ECDSA/RSA certs), HTTP library v2 (keep-alive, chunked, static files, router, middleware) (implemented + ported 2026-12-11; still missing: Ed25519, X448, PSK/0-RTT, client certs, ALPN, HRR, KeyUpdate)
- `docs/design/V4.3.md` — v4.3.0: GUI toolkit package (`packages/ui/` framebuffer/primitives, bitmap text, PNG decoder, themes/icons, widgets/layout, desktop shell; `packages/ui-demo/`); display-server protocol v0.1 defined, FerOS display server/framebuffer missing so QEMU gate blocked, Linux pixel-exact verification (implemented + port-verified 2026-12-11)
- `docs/design/V4.3.1.md` — v4.3.1: `[features]` in `ferra.toml` (v3.4 follow-up, Dat's 2026-12-11 decision) — optional dependencies (`dep:<name>`, no implicit features), feature requests + `default-features`, `#[cfg(feature = "...")]` item/module gating, feature unification, lockfile/fingerprint recording, `--features`/`--no-default-features`/`--all-features` (implemented + ported + verified 2026-12-11; see docs/self-hosting/PORT-V4.3.1.md)
- `docs/design/V4.4.md` — v4.4.0: post-quantum crypto in `packages/crypto` (SHA3-256/SHAKE128/256, ML-KEM-768, ML-DSA-65, hybrid X25519+ML-KEM combiner; full hybrid TLS negotiation is a follow-up) (implemented + port-verified 2026-12-11; ACVP KAT + PQClean interop; hybrid TLS negotiation is a follow-up)
- `docs/design/V4.5.md` — v4.5.0: unit tests — `#[test]`, `ferra test` discovery/harness/reporting, `assert!`/`assert_eq!`, normal-build exclusion, `std::process::run_capture` (implemented in both compilers + verified 2026-12-11)
- `docs/design/V4.6.md` — v4.7.0: `std::time` completed (wall-clock parts/millis, monotonic instant + elapsed) + `std::fs::append`/`append_bytes` (implemented in both compilers + verified 2026-12-11)
- `docs/design/V4.7.md` — v4.7.0: DOGFOOD 15/1 fixes, struct `Result` payloads, `std::path`, float math, HashMap `values()`, `Vec::sort`, iterator adapters (bare fn names), `std::io` buffered reader/writer, `std::process` spawn/wait/pipes (design frozen 2026-12-11, Dat's decision)
- `docs/design/V4.8.md` — v4.8.0: explicit SIMD vector types (`f32x4`/`f64x2`/`i32x4`/`i64x2`, SSE2 baseline, cmp masks, load/store; AVX2/NEON/auto-vectorization deferred) — implemented in both compilers + verified 2026-12-15; see docs/self-hosting/PORT-V4.8.md
- `docs/design/V4.9.md` — v4.9.0: compiler optimisation (IR pass, inlining, bounds-check elimination, LICM + copy-back, loop rotation + panic layout, PGO design deferred) — implemented in both compilers + verified 2026-12-15; see docs/self-hosting/PORT-V4.9.md
- `docs/design/V4.11.md` — v4.11.0: closures (capturing lambdas, `fn` types, bare-fn coercion, adapter/`sort_by` closures, `collect()`) — implemented in both compilers; see docs/self-hosting/PORT-V4.11.md
- `docs/design/V4.10.md` — v4.10.0: stdlib batch (String capacity/reserve/push_byte + amortized append, Vec pop/insert/remove/swap_remove/truncate/clear/capacity/reserve/sort_by, string slicing as owned copy, LICM stale-struct fix) — implemented in both compilers; see docs/self-hosting/PORT-V4.10.md
- `docs/design/NET.md` — `std::net` (TCP/UDP sockets) + HTTP library (`packages/http/`) and example server (`packages/hello-server/`)
- `docs/design/LSP-FMT.md` — v2.0: formatter + language server, plus implementation notes
- `docs/design/WINDOWS-MACOS.md` — Windows (PE32+) and macOS (Mach-O x86-64 + ARM64) targets: design + implementation record; macOS verified structurally only
- `docs/design/RAM-OPT.md` — slab/arena allocator design + measured numbers (213 MB)
- `docs/design/ALLOC-V2.md` — allocator v2: exact size-class free lists + quarantine ring (memory churn; supersedes RAM-OPT reuse policy, 2026-12-16)
- `docs/design/FEROS-TARGET.md` — FerOS user-program target (`--target feros-x86_64`, Stages 1+3 of compiler-on-FerOS, 2026-12-14): ELF64 at 0x2000000, `int 0x80` translation trampoline, bump heap, QEMU gate in the FerOS repo; both compilers since Stage 3 (compiler runs on FerOS, `--feros-heap`); `--emit-asm` port not done
- `docs/design/FEROS.md` — FerOS, the OS to be written in Ferra. Design only, nothing implemented
- `docs/design/STATIC-INDEX.md` — static package index (ecosystem wave 1, 2026-12-15): `index/<name>.json` in the separate `ferra-lang/registry` repo mapping versions to git URL/tag/checksum; `ferra add <name> [--index <dir>]` in both compilers writes a pinned git dependency; core entries await per-package repos; no fetch-time checksum enforcement yet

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
- `docs/self-hosting/PORT-V4.2.md` — porting v4.2.0 (net v4.2, tuple Result payloads, const str indexing, u64 literals above i64::MAX) to the Ferra-written compiler (tcp_accept operand swap, parse_addr6 encodings, u64-literal `v < 0` bug; re-bootstrap stage-2 vs stage-3 byte-identical 5,174,915 bytes; e2e harness 126/126; LSP harness 137/137; new-package checks 9/9)
- `docs/self-hosting/PORT-V4.3.md` — v4.3 port verification: no compiler changes; UI fixtures identical under port-stage3 (`check_port_ui.sh` 5/5), re-bootstrap byte-identical, Vec-field-push limitation recorded
- `docs/self-hosting/PORT-V4.4.md` — v4.4 port verification: no compiler changes; SHA3/PQC fixtures identical under port-stage3, re-bootstrap byte-identical 5,401,152 bytes
- `docs/self-hosting/PORT-V4.5.md` — porting v4.5.0 (unit tests) to the Ferra-written compiler (re-bootstrap stage-2 vs stage-3 byte-identical 5,557,145 bytes; e2e harness 175/175; LSP harness 144/144)
- `docs/self-hosting/PORT-V4.6.md` — porting v4.7.0 (`std::time` + `std::fs` append) to the Ferra-written compiler (re-bootstrap stage-2 vs stage-3 byte-identical; datetime 38/38, log 16/16)
- `docs/self-hosting/PORT-V4.3.1.md` — porting v4.3.1 (`[features]`, optional deps, `#[cfg(feature)]`) to the Ferra-written compiler (fixpoint resolver, cfg side-table; re-bootstrap stage-2 vs stage-3 byte-identical 5,401,152 bytes; e2e harness 150/150; LSP harness 137/137)
- `docs/self-hosting/PORT-V4.8.md` — porting v4.8.0 SIMD to the Ferra-written compiler (flat-arena IR_SIMD packing, direct SSE2 emission, LSP completion/hover/signature help; re-bootstrap stage-2 vs stage-3 byte-identical 5,982,616 bytes; Rust one-slot deref-store divergence recorded)
- `docs/self-hosting/PORT-V4.9.md` — v4.9.0 compiler optimisation in both compilers (stages 0–6: deref fix, IR optimiser, inlining, bounds-check elimination, LICM + copy-back, loop rotation + panic layout, PGO deferred; re-bootstrap stage-2 vs stage-3 byte-identical 6,780,624 bytes; bench scalar 767→391 ms, f32x4 549→360 ms, opt_kernel 779→337 ms)
- `docs/self-hosting/PORT-V4.11.md` — v4.11.0 closures in both compilers (re-bootstrap stage-2 vs stage-3 byte-identical)
- `docs/self-hosting/PORT-V4.10.md` — v4.10.0 stdlib batch in both compilers (re-bootstrap stage-2 vs stage-3 byte-identical; String push 200k 15.157s -> 0.002s measured)
- `ferra-src/STRUCTURE.md` — canonical compiler structure
- `ferra-src/STAGE1.md` — bootstrap profiling, RAM / freelist notes
- `ferra-src-clean/REBUILD.md` — clean-rebuild audit
- `ferra-src-clean/CLEAN_BOOTSTRAP.md` — clean bootstrap gates

## Release notes (`docs/releases/`)

- `docs/releases/RELEASE-v1.0.md`, `docs/releases/RELEASE-v1.2.md`, `docs/releases/RELEASE-v1.3.md`, `docs/releases/RELEASE-v2.0.md`, `docs/releases/RELEASE-v2.1.0.md`, `docs/releases/RELEASE-v3.0.0.md`, `docs/releases/RELEASE-v3.1.0.md`, `docs/releases/RELEASE-v3.2.0.md`, `docs/releases/RELEASE-v3.3.0.md`, `docs/releases/RELEASE-v3.4.0.md`, `docs/releases/RELEASE-v4.0.0.md`, `docs/releases/RELEASE-v4.1.0.md`, `docs/releases/RELEASE-v4.2.0.md`, `docs/releases/RELEASE-v4.3.0.md`, `docs/releases/RELEASE-v4.3.1.md`, `docs/releases/RELEASE-v4.4.0.md`, `docs/releases/RELEASE-v4.5.0.md`, `docs/releases/RELEASE-v4.7.0.md`, `docs/releases/RELEASE-v4.10.1.md`

## Tooling

- `tooling/README.md` — installer (`install.sh` for Linux/macOS, `install.ps1` for Windows): downloads a release binary, verifies SHA-256, installs to `~/.local/bin`
- `editors/vscode/README.md` — VS Code extension (not published to the marketplace)
- `bench/README.md` — benchmark runner
