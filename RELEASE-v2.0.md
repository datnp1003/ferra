# Ferra v2.0.0 — Release Notes

> **Status: ready to publish.** Everything in this file was verified on
> Luna's server on 2026-12-09 (Rust 1.100.1, `PATH` includes
> `$HOME/.cargo/bin`). Nothing in this file has been published yet —
> publishing is Dat's step (see §4). Do not edit `ferra-logo-final.png`;
> it is the official logo.
>
> **Why v2.0.0:** this release is cut from the latest code (local HEAD
> `3abeb66`) and numbered **2.0.0**. The crate version is already
> `2.0.0` (bumped during the v2.0 implementation, verified here);
> `SPEC.md` is v2.0 and `README.md` shows `ferra 2.0.0`. The v1.3.0
> release was published by Dat on 2026-12-09
> (https://github.com/datnp1003/ferra/releases/tag/v1.3.0); the
> never-published v1.2.0 release is superseded and can be skipped.
> LSP and formatter are **not** in this release — they are being built
> separately and will land in a later v2.x release.

## 1. What Ferra is

Ferra is a memory-safe programming language that compiles **straight to
x86-64 machine code** — a Linux ELF executable (and a Windows PE
executable too), with no LLVM, no external assembler or linker, and no
garbage collector. It is written in Rust, has Rust-like syntax and
ownership (moves, borrows, no null), and is deliberately simpler than
Rust: no lifetime annotations, no struct holding a reference.

- **Fast like C:** native machine code, direct ELF/PE emission, no VM,
  no bytecode, no interpreter.
- **Safe like Rust:** ownership + a borrow checker that rejects
  use-after-move, dangling references and double mutable borrows at
  compile time; bounds checks panic at runtime (exit 101).
- **Self-hosting:** the Ferra compiler is itself written in Ferra and
  compiles itself — stage-2 and stage-3 binaries are byte-identical
  (see §3).
- **Multithreaded:** `std::thread::spawn` / `join` and `Mutex<T>` (v1.2),
  bounded multi-producer channels (v1.3), with `Send`/`Sync` enforced
  by the compiler — no data races in safe code.
- **Packages (new in v2.0):** projects with `ferra.toml` manifests,
  path dependencies, a `ferra.lock` lockfile and workspaces — the
  foundation for grouping GUI / web / network / game libraries.

Repository: https://github.com/datnp1003/ferra

## 2. Changelog — v1.3 → v2.0

### v2.0 — package manager (2026-12-09, `V2.0.md`, `SPEC.md` §8.1)

- **Manifests:** every package has a `ferra.toml` with `[package]`
  (name, semver version, optional `edition` default `"1"`, minimum
  `ferra` compiler version), `[dependencies]`, and `[lib]` /
  `[[bin]]` targets with Cargo-style defaults. The manifest parser
  is a hand-written TOML subset (`src/manifest.rs`) — Ferra uses no
  Rust crates, so there is no TOML dependency.
- **Path dependencies:** `[dependencies]` resolve to local paths
  only in v2.0 (`text-utils = { path = "../text-utils" }`), with
  caret (`^`, including pre-1.0 rules), exact (`=`) or absent
  version requirements and a single-version rule — a conflict errors
  naming both requirers. Cycles and same-name-different-paths are
  errors; `..` / absolute paths are canonicalized.
- **Lockfile:** `ferra.lock` (`version = 1`, `[[package]]` entries
  sorted by name with `name` / `version` / `source = "path+..."`)
  is written after every successful resolution and left untouched
  when unchanged. `--locked` errors on a missing or stale lockfile.
  No content hash in v2.0 (documented limitation).
- **Namespaces:** per-package mangling
  `__ferra__{pkg}__{module}__{item}` in the loader, qualified paths
  `pkg::item` in source; the root `fn main` is unmangled and
  single-file mode has **no mangling** (v1.3 compatibility). Bare
  names resolve only within the current package; transitive
  dependencies are not visible; only `pub` items are visible across
  packages. Errors show qualified names, never mangled ones.
- **Workspaces:** `[workspace] members` with single-segment `*`
  globs, virtual roots, root packages, `-p` / `--workspace`
  selection, and a merged workspace `ferra.lock`.
- **CLI:** `ferra new [--lib]` / `init` / `add <name> --path <dir>`,
  project-mode `build` / `run` / `check` with manifest walk-up,
  `--manifest-path`, `-p`, `--workspace`, `--locked`, `--bin`;
  output to `target/<name>` (`.exe` on Windows). No caching in v2.0.
- **Dogfood:** the `wc` tool rebuilt as a package
  (`packages/wc`, using the `text-utils` lib) outputs `4 13 75`,
  byte-identical to `examples/wc.fer`; a diamond workspace builds
  with exactly one `d` in `ferra.lock`.
- **Not in v2.0:** registry / git dependencies, version ranges
  beyond caret/exact, features, `ferra publish` / `ferra clean`,
  incremental builds, project loading in the Ferra-written
  compiler, cross-package inherent methods on builtin targets
  (use a free function instead). LSP and formatter are **not** in
  this release — a separate team is building them now.

### Carried over from v1.3 (unchanged in this release)

- Bounded mpsc channels, tuple destructuring, RAM optimisation
  (213 MB), Windows PE32+ target, `srep` / `sortuniq` tools,
  `.agents/` docs — see `RELEASE-v1.3.md`.

## 3. Verified numbers (2026-12-09, release build)

Built and checked on Luna's server with Rust 1.100.1, all measured
in this release-prep run (debug compiler for `cargo test` and the
gates, release binary for the release-binary rows):

| Check | Command | Result |
|---|---|---|
| Test suite | `cargo test` | **274 passed, 0 failed** (220 v1.3 + 54 new v2.0) |
| Release build | `cargo build --release` | `target/release/ferra`, 2,963,792 bytes, 50.70 s |
| Release binary SHA-256 | `sha256sum release/ferra-2.0.0-linux-x86_64` | `b6663f7fb9f4c9ada12f3e3ae9e161703ae7994e167775b788d059e47e74f71e` |
| Version | `./release/ferra-2.0.0-linux-x86_64 --version` | `ferra 2.0.0` |
| fib | `ferra run tests/fib.fer` | `55` |
| hello | `ferra run examples/hello.fer` | `hello, ferra` |
| wc | `ferra run examples/wc.fer -- examples/wc_input.txt` | `4 13 75` (matches system `wc`) |
| traits | `ferra run tests/traits.fer` | `21, (3, 4), 42, (6, 8), 42, (2, 4), HELLO, 2, 10` |
| floats | `ferra run tests/floats.fer` | `3.75`, `pi=3.14159`, `NaN`, `inf` (among others) |
| threads spawn | `ferra run tests/threads_spawn.fer` | `5050` |
| threads mutex | `ferra run tests/threads_mutex.fer` | `4000` (4 threads × 1000) |
| channels basic | `ferra run tests/channels_basic.fer` | `15` |
| channels mpsc | `ferra run tests/channels_mpsc.fer` | `1000` (4 senders × 250) |
| channels pipeline | `ferra run tests/channels_pipeline.fer` | `110` |
| RAM | Rust compiler `check` of `ferra-src-clean/test_driver.fer` (1198 items, working tree) | **64.5 MB max RSS, 1.61 s** (< 1 GB) |
| Package wc (project mode) | `ferra run` / `ferra build` in `packages/wc`, then `./target/wc ../../examples/wc_input.txt` | `4 13 75` (byte-identical to `examples/wc.fer`); `ferra check` ok |
| ELF output | `file` on binaries built by the release binary | `ELF 64-bit LSB executable, x86-64, statically linked, no section header` |
| Bootstrap | `cmp ferra-src-clean/clean-stage2 ferra-src-clean/clean-stage3` | exit 0 — **byte-identical**, 2,081,489 bytes each (binaries kept on disk from the v2.0 verification) |
| Windows cross-compile | release binary builds `tests/fib.fer --target windows-x86_64` | **PE32+ executable (console) x86-64, 3 sections** |

Notes:

- **Windows execution was not re-verified in this release-prep
  run** — `wine` is not installed in this session, so the `.exe`
  was verified structurally only (PE32+ headers, 3 sections).
  Execution under Wine 9.0 (fib = 55 and the full gate list) was
  verified during the Windows step on 2026-12-09; see
  `WINDOWS-MACOS.md`. Real-Windows execution is still unverified.
- **Bootstrap was not re-run from the working tree in this run** —
  the working tree carries a parallel coordinator's uncommitted
  `ferra-src-clean/` porting work (v1.2/v1.3 port, references an
  as-yet undefined `AST_STMT_LET_TUPLE`), so a bootstrap from the
  working tree would fail at that reference. The stage-2/stage-3
  byte-identity above is the pair built from committed source
  during the v2.0 verification and kept on disk; it was re-checked
  with `cmp` in this run.
- The Ferra-written compiler's driver still reports `ferra 1.2.0`
  while the Rust compiler reports `ferra 2.0.0` (version strings
  not yet synced; the `s1-version` harness check fails). The
  Ferra-written compiler does not yet support v1.2 threads, v1.3
  channels or v2.0 projects — a separate team is porting v1.2/v1.3
  now. This does not affect the release binary.
- The release binary itself is a `cargo build --release` product
  (dynamically linked Rust binary, 2,963,792 bytes); Ferra programs
  it builds are static ELF executables, as the ELF row above shows.

Known limits (all fail with a clear `error:` instead of
miscompiling): no raw pointers even in `unsafe`, no `dyn`, no
associated types/consts, no default trait bodies, no unbounded
channels / `try_send` / `try_recv` / `select`, no async, no
macOS, no registry/git dependencies, no LSP / formatter yet, no
GUI / web / networking. See `README.md` and `SPEC.md` for the full
lists.

## 4. How to publish this release (for Dat)

No publishing has been done. The GitHub connector Luna uses has **no
`create_release`, `create_tag`, or release-asset upload tool**
(verified 2026-12-09: the v1.0.0 and v1.2.0 release attempts were
blocked on this exact gap), so the tag and the release must be
created by Dat — either with the commands below or in the GitHub
web UI. Run these steps from the repo root
(`workspace/work/ferra-lang`), with the GitHub account `datnp1003`
already authenticated. The local commit hash for this release prep
is filled in by Luna in the report that accompanies this file; the
tag must point at that commit. The v2.0 code is already pushed to
GitHub `main`
(`1a78548c73d615100248565511de7712a698576c`); this release-prep
commit only adds `RELEASE-v2.0.md` (and two small doc fixes), so
push it first (step 2).

```sh
# 1. Make sure the working tree is clean and on the release commit
git status --short          # expect empty output
git log --oneline -1        # expect the v2.0.0 release-prep commit

# 2. Push the release-prep commit to GitHub
git push origin main

# 3. Tag the release (annotated tag, pointing at the release commit)
git tag -a v2.0.0 -m "Ferra v2.0.0 — package manager"
git push origin v2.0.0

# 4. Create the GitHub release (tag v2.0.0, title "Ferra v2.0.0")
#    Release body: copy sections 1–3 of this file (everything above
#    this section). Attach the release binary:
#    release/ferra-2.0.0-linux-x86_64
#    (or with gh:)
gh release create v2.0.0 release/ferra-2.0.0-linux-x86_64 \
  --title "Ferra v2.0.0" \
  --notes-file RELEASE-v2.0.md
```

Or web UI: Releases → Draft a new release → tag `v2.0.0`, title
`Ferra v2.0.0`, paste sections 1–3 of this file as the body, upload
`release/ferra-2.0.0-linux-x86_64` as the asset.
Expected URL: https://github.com/datnp1003/ferra/releases/tag/v2.0.0

Notes:

- The release binary is **not** committed to the repo
  (`release/` is git-ignored); it is a release asset only. It lives
  at `workspace/work/ferra-lang/release/ferra-2.0.0-linux-x86_64`
  (2,963,792 bytes, SHA-256 in §3 above). **As with v1.3.0, a clone
  of the repo will not contain this binary** — download it from
  Luna's link (ask Luna for a fresh upload link) and place it in
  `release/` before running `gh release create`, or upload it
  through the web UI.
- The v1.2.0 release was prepared but never published and is now
  superseded — skip it.
- Stage binaries (`ferra-src-clean/clean-stage1/2/3`,
  `ferra-src-clean/port-stage1/2/3`, `ferra-src/stage1-ferra`,
  `stage2-ferra`) are also git-ignored and are **not** part of the
  release — they are kept on Luna's server for re-verification.
- The logo PNG/ICO files are git-ignored (`*.png`, `*.ico`) and were
  **not** pushed to GitHub — upload `ferra-logo-final.png` manually
  if the release page should show it.
- After publishing, the next steps are LSP + formatter (in
  progress), then libraries (GUI/web/network/game), then the
  long-term goal: freestanding mode so an OS can be written in Ferra.

## 5. Intro post — draft

### Vietnamese

> **Ferra v2.0.0 — giờ đã có package manager.**
>
> Ngôn ngữ lập trình biên dịch thẳng ra mã máy, nhanh như C, an
> toàn như Rust: không VM, không GC, không LLVM. Từ v2.0, Ferra có
> `ferra.toml`, dependency theo đường dẫn, file `ferra.lock` và
> workspace — viết thư viện một lần, dùng lại ở mọi project, gọi
> qua `tên_package::hàm`.
>
> Đã có sẵn trait thật, float, đa luồng với `Mutex` và channel có
> giới hạn, target Windows `.exe`, biên dịch file lớn chỉ tốn
> ~65 MB RAM. Compiler Ferra viết bằng chính Ferra, tự biên dịch
> chính nó — stage-2 với stage-3 byte-identical. Mã nguồn mở tại
> https://github.com/datnp1003/ferra — tải binary v2.0.0 về chạy
> thử: `ferra run tests/fib.fer` → `55`.

### English

> **Ferra v2.0.0 — now with a package manager.**
>
> A programming language that compiles straight to machine code —
> fast like C, safe like Rust: no VM, no GC, no LLVM. Since v2.0,
> Ferra has `ferra.toml`, path dependencies, a `ferra.lock`
> lockfile and workspaces — write a library once, reuse it in
> every project, call it as `package_name::function`.
>
> Real traits, floats, multithreading with `Mutex` and bounded
> channels, a Windows `.exe` target, and compiling large files
> peaks at ~65 MB RAM. Best of all: the Ferra compiler is written
> in Ferra itself and compiles itself — stage-2 and stage-3 are
> byte-identical. Open source at
> https://github.com/datnp1003/ferra — grab the v2.0.0 binary and
> try it: `ferra run tests/fib.fer` → `55`.
