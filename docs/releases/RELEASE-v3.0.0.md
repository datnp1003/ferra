# Ferra v3.0.0 — Release Notes

Ferra is a memory-safe systems language that compiles straight to native
machine code — no LLVM, no external assembler or linker, no libc, no
garbage collector. Rust-like syntax and ownership, without lifetime
annotations. The compiler is self-hosted.

Repository: https://github.com/datnp1003/ferra

## Highlights

- **Networking — `std::net`.** `TcpListener`, `TcpStream` and `UdpSocket`:
  blocking sockets, errors as `Result<T, String>`.
  Design: `docs/design/NET.md`.
- **HTTP library — `packages/http/`.** Request parsing with header and
  body caps (8 KiB / 1 MiB → 413), response writer, minimal JSON
  helpers. Example server: `packages/hello-server/` (127.0.0.1:18080).
- **macOS ARM64 target.** `--target macos-aarch64` writes a Mach-O
  arm64 executable (structural verification only; ARM64 encodings
  cross-checked by `tools/verify_arm64_*.py`).
- **`ferra fmt` and `ferra lsp` ported** to the Ferra-written compiler
  (`docs/self-hosting/PORT-LSP-FMT.md`).
- **Allocator lock fix** for multithreaded allocation.
- **Repository cleanup.** Docs moved under `docs/` (`design/`,
  `self-hosting/`, `releases/`); new README.

No breaking language changes since v2.1.

## Verified numbers (2026-12-10)

Measured in this release run, in Docker `rust:latest` (Rust 1.100.1)
on a fresh clone of commit `fec41d8`:

| Check | Result |
|---|---|
| `cargo test` | **431 passed, 0 failed** (415 unit + 7 `http_e2e` + 9 `lsp_sessions`) |
| Release binary | `ferra-3.0.0-linux-x86_64`, 4,304,928 bytes, `ferra 3.0.0` |
| SHA-256 | `155ec3348b288f50eb05a8cb0220de69d3f00852344a78b9fd84ebb8b538b9c8` |
| fib / hello / wc | `55` / `hello, ferra` / `4 13 75` |
| traits | `21 (3, 4) 42 (6, 8) 42 (2, 4) HELLO 2 10` |
| floats | `3.75 … NaN … inf -inf pi=3.14159 …` |
| threads spawn / mutex | `5050` / `4000` |
| channels basic / mpsc / pipeline | `15` / `1000` / `110` |
| `packages/wc` (project mode) | `4 13 75` |
| `packages/hello-server` | `GET /api/hello` → `{"message":"hello, ferra"}` |
| `--target windows-x86_64` | PE32+ executable (console), x86-64, 3 sections |
| `--target macos-x86_64` | Mach-O 64-bit x86_64 executable |
| `--target macos-aarch64` | Mach-O 64-bit arm64 executable |
| Bootstrap | port-stage1 → stage2 (24.4 s, 846 MB RSS) → stage3 (16.4 s); **stage2 == stage3** (`cmp`, 3,518,839 bytes), both `ferra 3.0.0`; fib built by both byte-identical, prints `55` |

Not verified in this run: execution under Wine and on a real Mac
(macOS remains structural-only).

## Known limits

No `dyn Trait`, associated types, raw pointers, `async`/`await`,
atomics, non-blocking sockets or TLS, registry/git dependencies. Each
fails with a clear `error:`. Full list: `docs/FAQ.md`.

## Assets

- `ferra-3.0.0-linux-x86_64` — compiler binary (Linux x86-64)
- `ferra-3.0.0-SHA256SUMS` — checksum, verified by `tooling/install.sh`

```sh
curl -fsSL -o install.sh https://raw.githubusercontent.com/datnp1003/ferra/main/tooling/install.sh
sh install.sh --version v3.0.0
```
