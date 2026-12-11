# Ferra v4.5.0 — Release Notes

> **Published 2026-12-11:** https://github.com/datnp1003/ferra/releases/tag/v4.5.0.
> The published asset was rebuilt and re-verified in Docker (`rust:latest`,
> Rust 1.100.1, OpenSSL 3.5.10) on a fresh clone: full `cargo test` 613/617
> before commit 858a122, then the 4 misses (2 TLS on OpenSSL 3.5 "Peer Temp Key",
> 2 crypto on the old 30 s limit) green after it (tls 23/23, crypto 12/12), gates, PE32+/Mach-O outputs, bootstrap stage2 == stage3
> (5,557,145 bytes) and the `ferra test` demo pass. LSP/port e2e harnesses,
> QEMU and real Windows/macOS hardware are NOT re-verified.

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
  `ferra 4.5.0`, the same as the Rust compiler.
- **Packages:** `ferra.toml` manifests, path/registry/git
  dependencies, workspaces, `ferra.lock`, `ferra publish`,
  incremental builds, Cargo-style `[features]`.

Repository: https://github.com/datnp1003/ferra

## 2. Changelog — v4.4.0 → v4.5.0

Unit tests (Dat's 2026-12-11 decision, roadmap §8.5; design
`docs/design/V4.5.md`, SPEC §8.3). Implemented in both the Rust
compiler and the Ferra-written compiler.

```ferra
fn add(a: i32, b: i32) -> i32 {
    return a + b;
}

#[test]
fn adds() {
    assert_eq!(add(2, 3), 5);
    assert!(add(1, 1) == 2, "one plus one");
}
```

```console
$ ferra test
running 1 test in target `app`
test app::adds ... ok

test result: ok. 1 passed; 0 failed; 0 filtered out
```

- **`#[test]` attribute** on free functions: parameterless,
  unit-returning, non-generic, not `async`/`unsafe`; may combine
  with `#[cfg(feature = "...")]` in any order. Invalid uses
  (other item kinds, duplicate `#[test]`, arguments, unknown
  attributes, same-file name collisions, reserved
  `__ferra_test__` prefix) are compile errors, never ignored.
- **`ferra test`** discovers tests in a package (library target
  first, then binaries, including modules; dependency tests do
  not run) or a single `.fer` file, with an optional
  name-substring filter, `--bin`, `-p`/`--workspace`, and the
  v4.3.1 feature flags. The target is checked with tests
  included, then each selected test is compiled into its own
  harness and run in its own process (sequential, deterministic
  order); stdout+stderr are captured and shown for failures.
  Exit 0 = all selected pass (including zero tests), 1 = test
  failure or compile error, 2 = usage error. Linux x86-64 only
  (harnesses execute on the host).
- **`assert!` / `assert_eq!`** macros, usable in any function:
  operands evaluated once and borrowed; optional format message
  evaluated only on failure; `assert_eq!` failure prints
  `left:`/`right:` for integers, `bool`, `char`, floats and
  strings (aggregates are rejected like `==`). Failure is a
  panic (exit 101). No file/line yet (expressions have no span).
- **Exclusion:** tests are not type-checked or included by
  normal `build`/`run`/`check` and are not callable; `ferra
  test` is the checker for tests, the LSP checks them in the
  editor (symbols under source names, completion excludes
  them), `ferra fmt` preserves them.
- **`std::process::run_capture(path, arg, capture) -> i32`**,
  the minimal Linux-only process builtin (fork/exec, merged
  stdout+stderr to a capture file, exit code / `128 + signal` /
  127 on exec failure / -1 on spawn failure) that lets the
  Ferra-written driver execute test harnesses. Compile error in
  freestanding mode and on Windows/macOS targets.

Not in v4.5: `#[should_panic]`, `#[ignore]`, `#[cfg(test)]`,
async/parameterized tests, fixtures, doctests, coverage,
benchmarks, a `tests/` integration directory, dependency
tests, parallel runner, timeouts, JUnit/JSON output.

## 3. Verified numbers (measured 2026-12-11)

| Check | Result |
|---|---|
| `cargo test --release --no-fail-fast -- --test-threads=1` | **617 passed** = 534 unit + 83 integration (crypto 12, tls 23, lsp_sessions 17, http 9, ui 9, registry 7, dns 2, json 2, regex 2). One earlier run failed only `crypto_basic` on its 31 s fixture timeout under load; rerun green |
| New fixtures (Rust + port-stage3) | pass 2/2, fail 1 passed/3 failed exact report, no-tests exit 0, compile-error exit 1 under `test` / 0 under `check`, exclusion marker absent from normal binary, `run_capture` 0/127 + capture contents, filter/package/features/`--bin`/usage cases identical (e2e harness) |
| Signal death (manual, both compilers) | `exit code: 139`, `(no output)`, other test reported, exit 1 |
| Gates (Rust + port-stage3) | fib `55`, wc `4 13 75`, package wc `4 13 75`, threads_spawn `5050`, threads_mutex `4000`, channels_mpsc `1000`, channels_pipeline `110`, threads_alloc `22000 22000` (also `--emit-asm`) |
| LSP / port e2e harnesses | LSP 144/144 under port-stage3 (7 new `unittest.*` cases); port e2e 175/175 (25 new v4.5 cases) |
| Re-bootstrap | stage-2 == stage-3 byte-identical (`cmp` exit 0) before and after the bump, 5,557,145 bytes; after bump SHA-256 `32bf7c4b8344af32ddca41256910c939d05c1ecadd81e915443f82dfaca99c41`, reports `ferra 4.5.0` |
| Release binary | `release/ferra-4.5.0-linux-x86_64`, 6,098,080 bytes, SHA-256 (published asset) `c7859bda0b79bb823eb0cc7ca5e53199938e05f524d20394ad7148911468f66b`, `--version` → `ferra 4.5.0` |
| Warnings | 32 Rust warnings (pre-existing; not warning-free) |

## 4. Deviations and open items

- Harness argv: the Ferra-written driver passes one empty
  argument via `run_capture`; the Rust driver passes none.
- Workspace `ferra test` continues to the next member after a
  member failure (compile error included); usage errors stop.
- No assert file/line, no `#[cfg(test)]`/test-only helpers, no
  `tests/` directory, no should_panic/ignore, no parallel
  runner/timeouts/structured output (design §1/§11).
- Hybrid TLS 1.3 negotiation (v4.4 follow-up) is unaffected.
- Earlier open items are unchanged (real-hardware execution
  for Windows/macOS, UDP `send_to`, real VS Code, FerOS
  display server for the GUI/QEMU gate; several earlier
  versions still unpublished — Dat decides publish order).

## 5. Dat's manual publish steps

The agent does not push, tag, or create releases. To publish:

1. Push the local commits to GitHub (`main`), text files only
   (binaries under `release/` and stage binaries are
   git-ignored; the logo PNG/ICO still need manual upload if
   not already present).
2. Create tag `v4.5.0` at the pushed head.
3. Create the GitHub release `v4.5.0` and upload
   `release/ferra-4.5.0-linux-x86_64` plus
   `release/ferra-4.5.0-SHA256SUMS` as assets.
4. Optionally announce; suggested one-liner: "Ferra 4.5.0 —
   unit tests: `#[test]` + `ferra test` with per-test process
   isolation, `assert!`/`assert_eq!`, in both compilers,
   re-bootstrap byte-identical."
