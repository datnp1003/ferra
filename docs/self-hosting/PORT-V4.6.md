# Ferra v4.6 — Port verification (`std::time` + `std::fs` append)

> v4.6 completes `std::time` (wall-clock parts/millis,
> monotonic instant + elapsed) and adds `std::fs::append` /
> `append_bytes` to **both** compilers, and switches
> `packages/datetime` / `packages/log` onto them. Design:
> `docs/design/V4.6.md` (semantics frozen before
> implementation; design commit `7c5ea4a`, Rust implementation
> `5d1c28c`, Ferra-written port `5a16d33`, packages `c63b4ca`,
> SPEC `482ede3`). Dat's GitHub commits `858a1223`/`e735c2ce`/
> `7ebc58a5` were synced locally as `cacbf8c` before the
> implementation commits; v4.6 work is based on top of it and
> no synced content was overwritten.

## What was ported

| Area | Ferra-written compiler (`ferra-src-clean/`) |
|---|---|
| Typecheck | `types_typecheck.fer`: `unix_now_parts -> (i64, i32)`, `unix_now_millis`/`monotonic_nanos -> i64`, `elapsed_nanos`/`elapsed_millis(i64) -> i64`, `append`/`append_bytes` mirroring `write`/`write_bytes`; freestanding `std::time::` prefix rejection (also fixes the port's missing freestanding rejection of the v4.2 `unix_now`) |
| Borrowck | `borrowck_borrowck.fer`: time/append are owned results with no borrow origin; arguments read-only, never moved; expression types `i64` / `(i64, i32)` / `Result<(), String>` |
| IR | `ir_lower.fer`: one `ferra_clock_nanos(kind)` runtime call per time read, parts/millis/elapsed derived with divide/modulo/subtract in IR (same arithmetic as Rust); `append` → `ferra_append_to_string`, `append_bytes` → `ferra_append_bytes` |
| Runtime | `codegen_runtime.fer`: `ferra_clock_nanos` (raw `clock_gettime` syscall 228, `CLOCK_REALTIME`/`CLOCK_MONOTONIC`, 0 on failure, `sec * 1_000_000_000 + nsec`); write helpers parameterized on append (flags 1089 = `O_WRONLY\|O_CREAT\|O_APPEND` vs 577) |
| Analysis/LSP | `analysis_analysis.fer`: hover signatures for the new builtins |

The Rust compiler additionally covers the non-Linux targets:
macOS x86-64 `clock_gettime` via libSystem (Darwin
`CLOCK_MONOTONIC` = 6), append on Windows
(`FILE_APPEND_DATA` + `OPEN_ALWAYS`) and macOS ARM64
(flags `0x209`); `std::time` is a compile error on Windows,
macOS ARM64, and freestanding, consistent with the v4.2
`unix_now` gate. The Ferra-written compiler targets Linux
x86-64 only. Windows/macOS are structural verification only
(no Wine/Mac on this host).

## What was checked (2026-12-11, measured in-run)

| Check | Result |
|---|---|
| New fixtures, Rust direct + `--emit-asm`, and Ferra-written stage-1 | `tests/time_std.fer` → `ok` (parts/millis/unix_now agree, nanos in range, monotonic elapsed ≥ 40 ms after `sleep(50)`, non-decreasing); `tests/fs_append.fer` → `ok`, final content `one\ntwo\nthree\nAB\n`, append creates missing file, missing directory is `Err` |
| New Rust unit tests | `e2e_time_std`, `e2e_fs_append`, `time_windows_rejected_append_windows_builds` — 3 passed |
| `cargo test` (debug, `--test-threads=1`) | 537 unit passed; integration: tls 23/23, lsp_sessions 17/17, http 9/9, ui 9/9, registry 7/7, dns 2/2, json 2/2, regex 2/2, crypto 10/12 — `crypto_basic`/`crypto_basic_asm` OOM-killed in this shared cell (probe killed at the X25519 1000-iteration check; identical failure on the pre-v4.6 baseline `cacbf8c` in this cell; Dat's Docker verification of v4.5.0 had crypto 12/12). Release-profile `cargo test` OOM-killed while compiling; debug profile used, `CARGO_BUILD_JOBS=1` |
| Package tests | `packages/datetime` 38 passed, `packages/log` 16 passed (before and after the switch) |
| Gates under Rust + Ferra-written stage-1 | fib `55`, wc `4 13 75`, threads_spawn `5050`, threads_mutex `4000`, channels_mpsc `1000`, channels_pipeline `110`, threads_alloc `22000 22000` |
| Target structure | Windows: time build rejected (`std::time is not supported on Windows or macos-aarch64 yet`), append builds PE32+; macOS x86-64: time+append build Mach-O; macOS ARM64: append builds Mach-O arm64, time rejected. No execution on Windows/macOS |
| Re-bootstrap before bump | stage-2 == stage-3 byte-identical (`cmp` exit 0), 5,575,279 bytes, SHA-256 `a537bcee8080a3040d071e8f300a53be5f4cafe13c4806efaa2acba459eef6ba`, reports `ferra 4.5.0` |
| Re-bootstrap after 4.6.0 bump | stage-2 == stage-3 byte-identical (`cmp` exit 0), 5,575,504 bytes, SHA-256 `a0316dcdc74be3b13a4b2366660fcda60b3fcbd9abf886808e253f7b26ea41ca`, reports `ferra 4.6.0`; gates + time/append fixtures + datetime 38/38 + log 16/16 under stage-3 |
| Release binary | `release/ferra-4.6.0-linux-x86_64`, 6,152,192 bytes, SHA-256 `9ad9ab51c1a47f82369cd93b8af8dc7007690b8260faec0bba266abec0c6262b`, `--version` → `ferra 4.6.0` (built `CARGO_BUILD_JOBS=1 RUSTFLAGS="-C codegen-units=16"`; default release build OOM-killed in this cell) |
| `ferra fmt --check` | clean on the new fixtures and the datetime/log package sources; the `ferra-src-clean/*.fer` compiler sources are not fmt-clean (pre-existing, untouched files behave the same; not reformatted) |

## Alignment fix found by the TLS gate (`fbd27ad`)

The first v4.6 TLS e2e run timed out (handshake ~60 s vs
~2 s): the added runtime helpers shifted `.rodata` so the
writable-quads tail put `ferra_alloc_lock` at an unaligned
address crossing a cache line, turning every allocator
`xchg` into a split lock. Both compilers now pad code to
16-byte alignment before `.rodata`. After the fix tls_e2e
is 23/23 and the Ferra-to-Ferra handshake is ~3 s. This was
a latent layout bug (any code-size change could trigger
it), not a `std::time`/append semantics bug.

## Deviations from the Rust compiler (documented, not silent)

- The Ferra-written compiler has no Windows/macOS targets at
  all (driver rejects them wholesale), so the append/time
  target matrix beyond Linux is Rust-compiler-only.
- Pre-existing port behavior kept: `write_bytes`/`append_bytes`
  fresh slice-box drop handling differs from Rust (mirrored,
  not changed by v4.6).
- Diagnostic location formats differ (pre-existing).
