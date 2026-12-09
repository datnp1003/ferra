# Ferra — Project Plan

Living plan for the Ferra programming language. All docs in English.
Updated: 2026-12-09. Current version: **1.3.0** (SPEC v1.3).

## What Ferra is

A memory-safe, no-GC programming language compiling straight to machine code
(Linux x86-64 ELF, no LLVM, no `as`/`ld`). Rust-like syntax, ownership +
simplified borrow checker, no null, no raw pointers in safe code.
Compiler written in Rust first, then self-hosted in Ferra (stage-1 → 2 → 3).

## Verified state (2026-12-09)

- `cargo test`: **220/220 pass** (212 + 8 new Windows tests)
- `ferra --version`: `ferra 1.3.0`
- `fib` = 55, `wc` = 4 13 75
- Traits, floats, generic methods: pass
- Threads: spawn = 5050, mutex = 4000
- Channels (v1.3): mpsc 4×250 = 1000, pipeline = 110
- Windows (`--target windows-x86_64`, Wine 9.0): fib = 55,
  hello = `hello, ferra`, wc = 4 13 75, threads spawn = 5050,
  mutex = 4000, channels mpsc = 1000, pipeline = 110; PE32+
  structural test parses headers + import table in Rust
- Bootstrap: clean-stage2 vs clean-stage3 byte-identical (2,081,489 bytes)
- RAM: compiling large files peaks at **213 MB RSS** (was ~2.05 GB) —
  slab/arena allocator, see `RAM-OPT.md`; test-driver `check` 3.3 s
- GitHub: `datnp1003/ferra`, `main` at `6c200910` (v1.2.0 prep).
  Local HEAD: `bb262b3` (RAM optimisation, not pushed yet).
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
  destructuring `let (a, b) = expr;`
- Windows x86-64 (Step 3): PE32+ emitter (`--target windows-x86_64`),
  Win32 runtime (VirtualAlloc, CreateThread, SRWLOCK +
  CONDITION_VARIABLE channels, CreateFileA/ReadFile/WriteFile,
  UTF-16 argv via CommandLineToArgvW), verified under Wine 9.0
  (see `WINDOWS-MACOS.md`); 8 new tests in `src/main.rs`
- Dogfood tools: wc, grep, wordfreq, srep, sortuniq (all in `examples/`)

## In progress

- macOS port (Mach-O): design sketched in `WINDOWS-MACOS.md` §2.5,
  not implemented; no runner on the Linux build host, so
  verification would be structural only.

## Roadmap

1. v1.3 — channels (done, needs push + release)
2. RAM < 1 GB (done — 213 MB, see `RAM-OPT.md`)
3. Windows/macOS (Windows done; macOS remaining)
4. v2.0 — package manager + LSP/formatter
5. Libraries (separate, grouped in a monorepo): GUI, web server, network, game
6. Long term — freestanding mode, raw pointers, inline asm, so an OS can be
   written in Ferra

## Known limits

- Windows x86-64 only as a second target; no macOS, no GUI/web/network in core
- Windows: console subsystem only, unsigned `.exe`, no `--emit-asm`,
  no `ferra run` for Windows binaries on Linux; thread stack is the
  Windows default (1 MiB) vs Linux 8 MiB
- Channels: bounded only, no `try_send`/`try_recv`, no `select`, no unbounded
- Send on a closed channel panics (not `Result`)
- Ferra-written compiler does not yet support v1.2 threads / v1.3 channels
  (port deferred)
- Ferra driver reports `ferra 1.2.0`, Rust compiler `ferra 1.3.0`
  (version strings not yet synced; `s1-version` harness check fails)

## Docs

See `docs/INDEX.md` for the full doc map.
