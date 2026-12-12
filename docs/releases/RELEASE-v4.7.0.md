# Ferra v4.7.0 — Release Notes

> **Not yet published.** Prepared locally 2026-12-11; Dat
> pushes, tags, and creates the GitHub release himself.
> Based on GitHub `main` `7ebc58a5` (synced locally as
> `cacbf8c`); the next push must be based on `7ebc58a5`.

## Changelog — v4.6.0 → v4.7.0

Language fixes + stdlib completion (Dat's 2026-12-11
decision, roadmap §8.7; design `docs/design/V4.7.md`, SPEC
§8). Implemented in both the Rust compiler and the
Ferra-written compiler.

- **DOGFOOD 15 fixed:** pushing to a `Vec` field of a struct
  persists (field/index/deref places write the header back).
- **DOGFOOD 1:** branch-sensitive moves were already fixed
  in v1.1; regression fixture added, use-after-merge still
  errors.
- **Struct payloads:** `Result<Struct, E>` /
  `Result<T, Struct>` / `Option<Struct>` (single-slot
  fields), including `?` propagation. `packages/pg` can now
  drop its out-parameter workaround (not yet refactored).
- **`std::path`:** join/parent/file_name/stem/extension/
  split/is_absolute, pure prelude, every target.
- **Float math:** `sqrt/pow/exp/log/sin/cos/tan/floor/ceil/
  round/abs` methods + `std::math::*`, `pi()`/`e()`, Ferra
  prelude, no libc, <1e-12 relative error (not
  correctly-rounded libm).
- **`HashMap::values()`** in insertion order (no
  `entries()` — `Vec<(String, V)>` is unsupported).
- **`Vec::sort()`:** stable, in place,
  `Vec<i32|i64|f64|f32|String|bool>`, NaN last.
- **`std::io`:** `read_all`, `read_fd`/`write_fd`/
  `close_fd`, buffered `BufReader`/`BufWriter` (8192-byte
  buffer, no drop-flush — call `flush()`). Linux + macOS
  x86-64 (macOS structural only); compile error on
  Windows/macOS ARM64/freestanding.
- **`std::process`** (Linux x86-64 only): `spawn`, `wait`,
  `spawn_pipe`, `id`, `exit`, plus existing `run_capture`.
  One argument only.
- **Iterator adapters:** `map`/`filter`/`fold` via bare fn
  names; no closures/function pointers, no `collect()`.

## Verification (2026-12-11, this host)

- Rust unit tests: 542 passed. Integration: tls 23/23,
  lsp 17/17, http 9/9, ui 9/9, registry 7/7, dns 2/2,
  json 2/2, regex 2/2; crypto 10/12 (crypto_basic +
  crypto_basic_asm OOM-killed in the shared cell, identical
  on the pre-v4.6 baseline; Dat's Docker run had 12/12).
- Gates under both compilers: fib 55, wc 4 13 75, threads
  spawn 5050, mutex 4000, channels mpsc 1000, pipeline
  110, threads_alloc 22000 22000.
- Re-bootstrap before bump: stage2 == stage3
  byte-identical, 5,769,712 bytes, SHA-256
  `974ed27a7a05e24457bfd389414fe8115d46bda9f6f6b11605f09408557c8a88`.
- Windows/macOS execution not verified (structural only).

## Publish steps for Dat

Push based on `7ebc58a5`, tag v4.7.0 (and v4.6.0 if not
yet tagged), create the GitHub releases, upload
`release/ferra-4.7.0-linux-x86_64` + SHA256SUMS.
