# Ferra v4.3.1 — Release Notes

> **Prepared 2026-12-11, not yet published.** Tag + release creation
> are Dat's manual steps (§4). The agent did not push to GitHub,
> did not tag, and did not create a release. The numbers below were
> all measured in this release-prep run (Rust 1.100.1).

## 1. What Ferra is

Ferra is a memory-safe programming language that compiles
**straight to x86-64 machine code** — a Linux ELF executable (and a
Windows PE executable too), with no LLVM, no external assembler or
linker, and no garbage collector. It is written in Rust, has
Rust-like syntax and ownership (moves, borrows, no null), and is
deliberately simpler than Rust: no lifetime annotations, no struct
holding a reference.

- **Self-hosting:** the Ferra compiler is itself written in Ferra
  and compiles itself — stage-2 and stage-3 binaries are
  byte-identical (see §3). The Ferra-written compiler supports
  v4.3.1 projects and reports `ferra 4.3.1`, the same as the Rust
  compiler.
- **Packages:** `ferra.toml` manifests, path/registry/git
  dependencies, workspaces, `ferra.lock`, `ferra publish`,
  incremental builds — and, new in v4.3.1, Cargo-style
  `[features]`.

Repository: https://github.com/datnp1003/ferra

## 2. Changelog — v4.3.0 → v4.3.1

### 2.1 `[features]` in `ferra.toml` (docs/design/V4.3.1.md)

The v3.4 follow-up Dat decided on 2026-12-11 (ROADMAP §13 item 3),
shipped as a patch release on top of 4.3.0 and done before v4.4
post-quantum crypto, as Dat ordered.

```toml
[dependencies]
tls = { path = "../tls", optional = true }

[features]
default = ["base"]
base = []
tls = ["dep:tls"]
full = ["tls", "base"]
```

```ferra
#[cfg(feature = "tls")]
pub fn secure() -> i32 { tls::handshake() }

#[cfg(not(feature = "tls"))]
pub fn secure() -> i32 { 0 }
```

- **Feature declarations:** `[features]` with `default = [...]`
  (declared default features auto-enable unless a dependent says
  `default-features = false` or the root build passes
  `--no-default-features`). Entries enable other features,
  optional dependencies (`dep:<name>`), dependency features
  (`dep/feature`, strong), or dependency features only when the
  dependency is included some other way (`dep?/feature`, weak).
  Feature cycles are legal (least fixpoint).
- **Optional dependencies:** `optional = true` dependencies are
  resolved, loaded, and compiled only when enabled via
  `dep:<name>`. There are **no implicit features**: a feature
  named like the dependency enables nothing by itself. A disabled
  optional dependency's manifest is not even read — its path need
  not exist — and referencing it from code is a dedicated compile
  error telling you how to enable or gate it.
- **Dependent-side requests:** `features = [...]` and
  `default-features = false` in the dependency table. Enabled
  features **unify by union** across the whole dependency graph
  (one version and one feature set per package), including across
  workspace members under `--workspace`.
- **Code gating:** `#[cfg(feature = "...")]` (also `not(...)`,
  `all(...)`, `any(...)`) before top-level items — `fn`, `struct`,
  `enum`, `const`, `mod`, `impl`, `trait`. Gated-off items are
  removed before module loading and type checking; a gated-off
  `mod foo;` does not load `foo.fer`. Unknown feature names are
  errors, never silently ignored. Complementary cfg variants of
  the same item are legal.
- **CLI:** `--features <a,b>` (repeatable), `--no-default-features`,
  `--all-features` for project `build`/`run`/`check`;
  `--features` also works in single-file mode as the cfg enabled
  set. `ferra add` gains `--features`, `--no-default-features`,
  and `--optional`, validating requested features against the
  target package before editing (path/registry; git at build).
  `ferra publish` validates `[features]` through the manifest
  parser and applies the existing rules to optional dependencies.
- **Reproducibility:** `ferra.lock` (still format version 1)
  records the enabled feature set per package; `--locked` compares
  it exactly. The incremental fingerprint mixes the feature set
  in, so changing `--features` rebuilds exactly the affected
  packages.
- **Formatter/LSP:** `ferra fmt` preserves cfg attributes on their
  own line above the item and never evaluates them; the LSP
  handles cfg-gated code with the default selection.

Implemented in both compilers: the Rust compiler first, then the
Ferra-written compiler in `ferra-src-clean/` to exactly the same
semantics (`docs/self-hosting/PORT-V4.3.1.md`).

### 2.2 Not in v4.3.1

cfg on statements/expressions/fields/variants/match arms/methods
inside `impl`/`trait`; non-feature cfg predicates (`target_os`
etc.); `cfg!()`; `cfg_attr`; build scripts; target-specific
dependency tables; renamed dependencies; dev/build dependencies.

## 3. Verified numbers (measured 2026-12-11)

| Gate | Result |
|---|---|
| `cargo test` | **607 passed** = 528 unit + 79 integration (dns 2, http 9, json 2, regex 2, registry 7, lsp_sessions 17, tls 23, ui 9, crypto 8), run in chunks at low parallelism |
| fib | `55` |
| wc (`examples/wc.fer` on `examples/wc_input.txt`) | `4 13 75` |
| threads spawn / mutex | `5050` / `4000` |
| channels mpsc / pipeline | `1000` / `110` |
| threads_alloc (direct emitter and `--emit-asm`) | `22000 22000` / `22000 22000` |
| Package wc (project mode) | `4 13 75` |
| Ferra test drivers | test_manifest 47/47, test_parser 34/34, test_resolve 33/33, test_fmt 286/286 |
| e2e harness (Rust vs Ferra-written, incl. v4.3.1 feature cases) | **150/150** under port-stage3 |
| LSP harness | **137/137** under port-stage3 |
| Gates under port-stage3 | fib `55`, wc `4 13 75`, spawn `5050`, mutex `4000`, mpsc `1000`, pipeline `110`, alloc `22000 22000` |
| Re-bootstrap | stage-2 == stage-3 byte-identical (`cmp` exit 0), **5,401,152 bytes**, SHA-256 `eb8b50206cca24684b7d5ba6930532791ab853132fe3592a51a4b22a213bb55e` |
| Release binary | `release/ferra-4.3.1-linux-x86_64`, **6,012,608 bytes**, SHA-256 `669c17cd32d175185eeaa4615e33b59a35ef3e299b772954f2f9617ec6b5f9c4`, reports `ferra 4.3.1`, builds fib → `55` |

Notes: `cargo build` succeeds with 30 pre-existing-style warnings
(not warning-free). `ferra fmt --check` is clean on the cfg
fixture; some pre-existing files under `examples/`/`packages/`
were already non-canonical before this release and are unchanged.
The VS Code extension version was bumped to 4.3.1 in
`editors/vscode/package.json`; it was not repackaged or run in
real VS Code in this prep.

## 4. Dat's manual publish steps

The agent did **not** push, tag, or create a release. To publish:

```sh
git push origin master
git tag v4.3.1
git push origin v4.3.1
```

Then create the GitHub release for tag `v4.3.1` and upload:

- `release/ferra-4.3.1-linux-x86_64`
- `release/ferra-4.3.1-SHA256SUMS`

(These live in the git-ignored `release/` directory, so they are
not in the push; upload them as release assets manually.)

## 5. Intro post

### Tiếng Việt

Ferra v4.3.1 ra mắt: `[features]` trong `ferra.toml` — tính năng
kiểu Cargo cho package Ferra. Khai báo feature, dependency tùy
chọn chỉ bật qua `dep:<name>`, gate code bằng
`#[cfg(feature = "...")]`, hợp nhất feature trên toàn bộ đồ thị
dependency, ghi vào `ferra.lock` và fingerprint build tăng dần.
Cả hai compiler (Rust và compiler viết bằng Ferra) đều hỗ trợ,
bootstrap stage-2 == stage-3 giống hệt từng byte, 607 test xanh.

### English

Ferra v4.3.1 is out: `[features]` in `ferra.toml` — Cargo-style
optional features for Ferra packages. Declare features, enable
optional dependencies only via `dep:<name>`, gate code with
`#[cfg(feature = "...")]`, unify features across the dependency
graph, and record the selection in `ferra.lock` and the
incremental fingerprint. Both compilers (Rust and the
Ferra-written one) support it, stage-2 == stage-3 byte-identical,
607 tests green.
