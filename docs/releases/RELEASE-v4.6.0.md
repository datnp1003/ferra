# Ferra v4.6.0 — Release Notes

> **Not yet published.** Prepared locally 2026-12-11; Dat
> pushes, tags, and creates the GitHub release himself
> (see §5). Based on GitHub `main` `7ebc58a5` (synced locally
> as `cacbf8c`).

## 1. What Ferra is

Ferra is a memory-safe programming language that compiles
**straight to x86-64 machine code** — a Linux ELF executable
(and a Windows PE executable too), with no LLVM, no external
assembler or linker, and no garbage collector. It is written
in Rust, has Rust-like syntax and ownership (moves, borrows,
no null), and is deliberately simpler than Rust: no lifetime
annotations, no struct holding a reference.

- **Self-hosting:** the Ferra compiler is itself written in
  Ferra and compiles itself — stage-2 and stage-3 binaries are
  byte-identical (see §3). The Ferra-written compiler reports
  `ferra 4.6.0`, the same as the Rust compiler.
- **Packages:** `ferra.toml` manifests, path/registry/git
  dependencies, workspaces, `ferra.lock`, `ferra publish`,
  incremental builds, Cargo-style `[features]`, `#[test]` +
  `ferra test` (v4.5.0).

Repository: https://github.com/datnp1003/ferra

## 2. Changelog — v4.5.0 → v4.6.0

`std::time` completed + `std::fs` append (Dat's 2026-12-11
decision, roadmap §8.6; design `docs/design/V4.6.md`, SPEC
§8). Implemented in both the Rust compiler and the
Ferra-written compiler. Dat asked why Ferra has no
`std::time`; in fact `std::time::unix_now()` (whole epoch
seconds) existed since v4.2 for TLS/DNS but was undocumented
in SPEC §8, with no nanoseconds and no monotonic clock — so
`packages/datetime` read `/proc/stat` + `/proc/uptime`
(≈1 s accuracy) and `packages/log` appended by
read-modify-write. Both workarounds are gone.

```ferra
fn main() {
    let (seconds, nanos) = std::time::unix_now_parts();
    println!("{}.{}", seconds, nanos);
    let start = std::time::monotonic_nanos();
    std::thread::sleep(50);
    println!("elapsed {} ms", std::time::elapsed_millis(start));
    let _ = std::fs::append("app.log", "started\n");
}
```

- **`std::time::unix_now_parts() -> (i64, i32)`** — wall
  clock as epoch seconds + nanoseconds (`0..=999999999`)
  from one `clock_gettime(CLOCK_REALTIME)` read, so the
  parts always belong to the same instant.
- **`std::time::unix_now_millis() -> i64`** — epoch
  milliseconds. Existing **`unix_now() -> i64`** (v4.2)
  unchanged.
- **`std::time::monotonic_nanos() -> i64`** — a monotonic
  instant value (`CLOCK_MONOTONIC`, unspecified origin,
  never goes backwards); duration arithmetic is subtraction.
  **`elapsed_nanos(start)` / `elapsed_millis(start)`**
  measure from a captured instant. No
  `Instant`/`Duration`/`SystemTime` builtin types, and no
  `std::time::sleep` — sleeping stays
  `std::thread::sleep` / `std::future::sleep`.
- **`std::fs::append(path, content)` /
  `append_bytes(path, bytes)`** — the `write`/`write_bytes`
  shapes and error strings, with append semantics: created
  if missing, never truncated, writes land at the
  then-current end of file (`O_APPEND`; Windows
  `FILE_APPEND_DATA` + `OPEN_ALWAYS`).
- **`packages/datetime`** `now_utc()` now reads
  `std::time::unix_now_parts` (nanosecond wall clock; the
  `/proc` clock is deleted; `try_*` keep their `bool` shape
  and always succeed on supported targets).
  **`packages/log`** timestamps inherit that, and its file
  sink appends with `std::fs::append` (the separator-newline
  check still reads the existing file; no rotation,
  buffering, fsync, or locking).
- **Target support:** `std::time` is Linux + macOS x86-64
  only — a compile error on Windows, macOS ARM64, and in
  freestanding mode, consistent with the v4.2 `unix_now`
  gate. Append works on every hosted target. Consequently
  `packages/datetime` and `packages/log` now compile only
  where `std::time` exists (previously they compiled
  elsewhere and fell back to the epoch — compile-time
  honesty over a silently wrong clock). Windows/macOS are
  structural verification only; no execution there.

Not in v4.6: `Instant`/`Duration`/`SystemTime` types,
calendar/time-zone logic in `std::time` (that is
`packages/datetime`), Windows/ARM64/freestanding clocks,
file handles/`OpenOptions`/seek/fsync.

## 3. Verified numbers (measured 2026-12-11)

| Check | Result |
|---|---|
| `cargo test` | 537 unit passed; integration: tls 23/23, lsp_sessions 17/17, http 9/9, ui 9/9, registry 7/7, dns 2/2, json 2/2, regex 2/2, crypto 10/12 — `crypto_basic`/`crypto_basic_asm` OOM-killed in this shared cell (probe killed at the X25519 1000-iteration check; identical failure on the pre-v4.6 baseline `cacbf8c` in this cell; Dat's Docker verification of v4.5.0 had crypto 12/12). Release-profile `cargo test` OOM-killed while compiling; debug profile used, `CARGO_BUILD_JOBS=1` |
| New fixtures (Rust direct + `--emit-asm`, Ferra-written stage-1) | `tests/time_std.fer` → `ok`; `tests/fs_append.fer` → `ok`, content `one\ntwo\nthree\nAB\n` |
| Package tests | datetime 38 passed, log 16 passed |
| Gates (Rust + Ferra-written) | fib `55`, wc `4 13 75`, threads_spawn `5050`, threads_mutex `4000`, channels_mpsc `1000`, channels_pipeline `110`, threads_alloc `22000 22000` |
| Re-bootstrap | stage-2 == stage-3 byte-identical before and after the bump; after bump 5,575,504 bytes, SHA-256 `a0316dcdc74be3b13a4b2366660fcda60b3fcbd9abf886808e253f7b26ea41ca`, reports `ferra 4.6.0` |
| Release binary | `release/ferra-4.6.0-linux-x86_64`, 6,152,192 bytes, SHA-256 `9ad9ab51c1a47f82369cd93b8af8dc7007690b8260faec0bba266abec0c6262b`, `--version` → `ferra 4.6.0` (built `CARGO_BUILD_JOBS=1 RUSTFLAGS="-C codegen-units=16"`; default release build OOM-killed in this cell) |
| Warnings | 32 Rust warnings (pre-existing; not warning-free) |

## 4. Deviations and open items

- `packages/log`'s separator check still reads the existing
  file (no seek/tell API yet); the append write itself is
  O(line).
- `.rodata` is now 16-byte aligned in both compilers: the
  v4.6 code-size shift had put the allocator lock word
  across a cache line (split-lock `xchg`, ~15x slower
  allocation-heavy programs, TLS timeouts); fixed and
  re-verified (tls 23/23).
- Windows/macOS execution remains unverified (structural
  builds only); earlier open items unchanged (real-hardware
  execution, UDP `send_to`, real VS Code, FerOS display
  server, hybrid post-quantum TLS negotiation).

## 5. Dat's manual publish steps

The agent does not push, tag, or create releases. To publish:

1. Push the local commits to GitHub (`main`, based on
   `7ebc58a5`), text files only (binaries under `release/`
   and stage binaries are git-ignored).
2. Create tag `v4.6.0` at the pushed head.
3. Create the GitHub release `v4.6.0` and upload
   `release/ferra-4.6.0-linux-x86_64` plus
   `release/ferra-4.6.0-SHA256SUMS` as assets.
4. Optionally announce; suggested one-liner: "Ferra 4.6.0 —
   `std::time` completed (wall clock with nanoseconds,
   monotonic clock) and `std::fs::append`, in both
   compilers, re-bootstrap byte-identical."
