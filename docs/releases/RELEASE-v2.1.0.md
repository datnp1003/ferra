# Ferra v2.1.0 — Release Notes

> **Status: ready to publish.** Everything in this file was verified on
> Luna's server on 2026-12-10 (Rust 1.100.1, `PATH` includes
> `$HOME/.cargo/bin`). Nothing in this file has been published yet —
> publishing is Dat's step (see §4). Do not edit `ferra-logo-final.png`;
> it is the official logo.
>
> **Why v2.1.0:** this release is cut from the latest code (local HEAD
> `d66b0b4`) and numbered **2.1.0**. The crate version is already
> `2.1.0` (version bump only — no language changes since v2.0.0, see
> §2). `docs/SPEC.md` is v2.1 and `README.md` shows `ferra 2.1.0`. The
> v1.3.0 release was published by Dat on 2026-12-09
> (https://github.com/datnp1003/ferra/releases/tag/v1.3.0). **The
> v2.0.0 release was never published** — Dat chose to skip a separate
> v2.0.0 release and release v2.1.0 directly. The v2.0.0 release prep
> (commit `37189d2`, binary SHA-256 starting `868692f8…`) is
> superseded by this release — do not use that binary or tag
> `37189d2` for v2.0.0. The earlier v2.0.0 prep (commit `658118f`,
> 274 tests, binary SHA-256 starting `b6663f7f…`) did not include
> LSP and is also superseded.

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
  (see §3). The Ferra-written compiler now supports v2.0 projects
  (package manager port, P0–P8) and reports `ferra 2.1.0`, the same
  as the Rust compiler.
- **Multithreaded:** `std::thread::spawn` / `join` and `Mutex<T>` (v1.2),
  bounded multi-producer channels (v1.3), with `Send`/`Sync` enforced
  by the compiler — no data races in safe code.
- **Packages (v2.0):** projects with `ferra.toml` manifests,
  path dependencies, a `ferra.lock` lockfile and workspaces — the
  foundation for grouping GUI / web / network / game libraries.
- **Editor support (v2.0):** `ferra fmt` formats code
  (idempotent, comment-preserving) and `ferra lsp` is a stdio
  language server with diagnostics, hover, go-to-definition and
  completion with 12 snippet templates. A VS Code extension
  (`editors/vscode/`) ships the language, grammar, snippets and an
  LSP client — install it from the `ferra-2.1.0.vsix` package
  (see §2).

Repository: https://github.com/datnp1003/ferra

## 2. Changelog — v1.3 → v2.1

### v2.1 — version bump only (2026-12-10, local commit `d66b0b4`)

- **No language changes.** `Cargo.toml` / `Cargo.lock`, `docs/SPEC.md`
  header (v2.1), both compilers' `--version` output, `README.md`,
  FAQ, VS Code extension package version and `.agents/plan.md`
  moved from 2.0.0 to 2.1.0. The Ferra-written compiler was
  re-bootstrapped so its driver also reports `ferra 2.1.0`
  (port-stage2 vs port-stage3 byte-identical, 2,931,165 bytes).
- The v2.0.0 release was skipped by Dat's decision — v2.1.0 is the
  first published release after v1.3.0.

### v2.0 — package manager (2026-12-09, `docs/design/V2.0.md`, `docs/SPEC.md` §8.1)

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
  incremental builds, cross-package inherent methods on builtin
  targets (use a free function instead).

### v2.0 — LSP + formatter (2026-12-09, `docs/design/LSP-FMT.md`, commit `cd7ac61`)

- **Formatter:** `ferra fmt [path...] [--check] [--diff]` —
  token-stream based (so comments and literal spellings survive),
  deterministic and idempotent (formatting twice gives the same
  result), with 10 golden pairs in `tests/fmt/`; 31 `.fer` files
  in `examples/` + `tests/` reformatted to canonical form.
- **Language server:** `ferra lsp` — stdio JSON-RPC server
  (hand-rolled JSON, no crates), reusing the Rust compiler's
  lexer / parser / type checker. Diagnostics, hover,
  go-to-definition, and completion: 12 snippet templates (`fn`,
  `struct`, `enum`, `impl`, `trait`, `match`, `println!`,
  `eprintln!`, `let`, `for`, `while`, `if`) plus symbol and method
  completion after `.` when the receiver type is known.
  Verified live over stdio; 9 scripted session tests in
  `tests/lsp_sessions.rs`. Any LSP client works — point it at
  `ferra lsp`.
- **Not in v2.0:** completion `resolve`, references, rename,
  formatting via LSP, document/workspace symbols, code actions,
  signature help, semantic tokens, incremental sync.
  Hover / definition / completion need a successful check; a file
  that never checked clean has no analysis (snippets still work).

### v2.0 — VS Code extension (2026-12-09, `editors/vscode/`, local commit `dad4773`)

- Language registration for `.fer`, TextMate grammar, the same 12
  snippets, LSP client for `ferra lsp`, and commands for
  `ferra fmt` / `run` / `check`. Packaged as `ferra-2.0.0.vsix`
  (160 KB; the packaged file on disk is still the 2.0.0 build —
  repackage it for 2.1.0 before publishing to the marketplace).
  Not published to the marketplace; never run inside real VS Code
  on the build host (no VS Code binary there) — install the
  `.vsix` and confirm on a machine with VS Code + the Ferra
  binary. No debugging support.

### v2.0 — macOS target, structurally (2026-12-09, `docs/design/WINDOWS-MACOS.md`, local commit `0f21c25`)

- `--target macos-x86_64` (Intel only): Mach-O writer, libSystem
  runtime (`_mmap` allocator, file IO, `_pthread_create` /
  `_pthread_join`, pthread mutex/cond), LC_MAIN entry, ad-hoc code
  signature. `file` recognises the fib Mach-O (`Mach-O 64-bit
  x86-64 executable, flags:<NOUNDEFS|DYLDLINK|TWOLEVEL|PIE>`,
  26,304 bytes). **No binary has been executed on a real Mac** —
  no macOS runner on the Linux build host; execution is Dat's
  manual step. No `macos-aarch64`, no `__unwind_info`.

### v2.0 — package manager ported to the Ferra-written compiler (2026-12-09, `docs/self-hosting/PORT-V2.0.md`, local commit `034e036`)

- The Ferra-written compiler (`ferra-src-clean/`) now loads
  projects: manifest model + TOML-subset parser, resolution +
  lockfile, per-package mangling, qualified paths, workspaces,
  and the project CLI (`new` / `init` / `add`, `--manifest-path`,
  `-p` / `--workspace`, `--locked`, `--bin`). Re-bootstrapped:
  port-stage2 vs port-stage3 byte-identical (2,931,165 bytes);
  `packages/wc` builds and runs under port-stage2 (`4 13 75`);
  e2e harness 59/59. Not ported: `ferra run` cannot execute in
  the Ferra driver (it prints a shell-command note), no
  `--target`, no `fmt` / `lsp` in the Ferra driver.

### Also new since v1.3.0

- **FAQ** (`docs/FAQ.md`, Thagore style, verified state only).
- **FerOS design** (`docs/design/FEROS.md`, official design — server-first OS
  in Ferra, monolithic kernel, QEMU virtio, ELF64; design only,
  nothing implemented).
- **Installer** (`tooling/install.sh` + `install.ps1`): downloads
  the release binary from GitHub releases, verifies SHA-256,
  installs to `~/.local/bin`. It needs a release asset to work —
  upload the binary + SHA256SUMS file when publishing (§4).
- **Benchmark pack** (`docs/BENCHMARK.md`, `bench/`): p50 numbers
  (CLI startup 1.56 ms, tiny build 4.08 ms, fib(30) 12.37 ms,
  wc 11.13 ms, test-driver check 0.37 s / 69.2 MB).

### Carried over from v1.3 (unchanged in this release)

- Bounded mpsc channels, tuple destructuring, RAM optimisation
  (213 MB), Windows PE32+ target, `srep` / `sortuniq` tools,
  `.agents/` docs — see `docs/releases/RELEASE-v1.3.md`.

## 3. Verified numbers (2026-12-10, release build)

Built and checked on Luna's server with Rust 1.100.1, all measured
in this release-prep run (debug compiler for `cargo test` and the
gates, release binary for the release-binary rows):

| Check | Command | Result |
|---|---|---|
| Test suite | `cargo test` | **338 passed, 0 failed** (326 baseline + 12 macOS) |
| Release build | `cargo build --release` (clean rebuild) | `target/release/ferra`, 3,633,328 bytes, 57.86 s |
| Release binary SHA-256 | `sha256sum release/ferra-2.1.0-linux-x86_64` | `cd1b3ce4ae29fe936322c73ae8e2b0c13aa08576561f13441d063e01633883c2` |
| Version | `./release/ferra-2.1.0-linux-x86_64 --version` | `ferra 2.1.0` |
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
| RAM | Release binary `check` of `ferra-src-clean/test_driver.fer` (1448 items) | **79.1 MB max RSS, 0.74 s** (< 1 GB) |
| Formatter | `ferra fmt` on a messy file, twice | output canonical, second run unchanged (idempotent); `ferra fmt --check examples/hello.fer` clean |
| LSP | `ferra lsp` over stdio (`initialize` + `completion` + `shutdown`) | `initialize` returns capabilities (hover, definition, completion); diagnostics published; completion returns 14 items including the `fn` snippet; clean exit 0 |
| Package wc (project mode) | `ferra build -p wc --manifest-path packages/wc/ferra.toml`, then `./packages/wc/target/wc examples/wc_input.txt` | `4 13 75` (byte-identical to `examples/wc.fer`) |
| ELF output | `file` on binaries built by the release binary | `ELF 64-bit LSB executable, x86-64, statically linked, no section header` |
| Bootstrap | `cmp ferra-src-clean/clean-stage2 ferra-src-clean/clean-stage3` and `cmp ferra-src-clean/port-stage2 ferra-src-clean/port-stage3` | exit 0 — **byte-identical** both pairs, 2,081,489 and 2,931,165 bytes (re-checked with `cmp` in this run); both port stages report `ferra 2.1.0` |
| Windows cross-compile | release binary builds `tests/fib.fer --target windows-x86_64` | **PE32+ executable (console) x86-64, 3 sections** |
| macOS cross-compile | release binary builds `tests/fib.fer --target macos-x86_64` | `Mach-O 64-bit x86-64 executable` (verified in the macOS step, 2026-12-09, 26,304 bytes) |

Notes:

- **Windows execution was not re-verified in this release-prep
  run** — `wine` is not installed in this session, so the `.exe`
  was verified structurally only (PE32+ headers, 3 sections).
  Execution under Wine 9.0 (fib = 55 and the full gate list) was
  verified during the Windows step on 2026-12-09; see
  `docs/design/WINDOWS-MACOS.md`. Real-Windows execution is still unverified.
- **macOS execution is unverified** — no macOS runner on the
  Linux build host. Run the Mach-O binary on an Intel Mac and
  `codesign --verify` it (docs/design/WINDOWS-MACOS.md §7.5).
- The release binary itself is a `cargo build --release` product
  (dynamically linked Rust binary, 3,633,328 bytes); Ferra programs
  it builds are static ELF executables, as the ELF row above shows.
- The clean-stage lineage (`ferra-src-clean/clean-stage3`) still
  reports `ferra 1.2.0` — it is the older v1.2 bootstrap lineage;
  the current self-hosting lineage is the port lineage
  (`port-stage3`, `ferra 2.1.0`).

Known limits (all fail with a clear `error:` instead of
miscompiling): no raw pointers even in `unsafe`, no `dyn`, no
associated types/consts, no default trait bodies, no unbounded
channels / `try_send` / `try_recv` / `select`, no async, no
macOS ARM64, no registry/git dependencies, no GUI / web /
networking. LSP has no references / rename / signature help
(see §2). See `README.md` and `docs/SPEC.md` for the full lists.

## 4. How to publish this release (for Dat)

No publishing has been done. The GitHub connector Luna uses has **no
`create_release`, `create_tag`, or release-asset upload tool**, so
the tag and the release must be created by Dat — either with the
commands below or in the GitHub web UI. Run these steps from the
repo root (`workspace/work/ferra-lang`), with the GitHub account
`datnp1003` already authenticated. The local commit hash for this
release prep is filled in by Luna in the report that accompanies
this file. The v2.1.0 code is already pushed to GitHub `main`
(`b70bbd4f3e77011b404b04653b4e8ad7078f88f2`); this release-prep
commit only adds `docs/releases/RELEASE-v2.1.0.md` (and updates
`.agents/plan.md`), so push it first (step 2) — or create the tag
from the already-pushed `b70bbd4f` head if the release-prep commit
is not pushed yet.

```sh
# 1. Make sure the working tree is clean and on the release commit
git status --short          # expect empty output
git log --oneline -1        # expect the v2.1.0 release-prep commit

# 2. Push the release-prep commit to GitHub
git push origin main

# 3. Tag the release (annotated tag, pointing at the release commit)
git tag -a v2.1.0 -m "Ferra v2.1.0 — package manager, LSP + formatter, VS Code extension, macOS target"
git push origin v2.1.0

# 4. Create the GitHub release (tag v2.1.0, title "Ferra v2.1.0")
#    Release body: copy sections 1–3 of this file (everything above
#    this section). Attach the release binary and a SHA256SUMS file:
#    release/ferra-2.1.0-linux-x86_64
#    (or with gh:)
sha256sum release/ferra-2.1.0-linux-x86_64 > release/ferra-2.1.0-SHA256SUMS
gh release create v2.1.0 release/ferra-2.1.0-linux-x86_64 release/ferra-2.1.0-SHA256SUMS \
  --title "Ferra v2.1.0" \
  --notes-file docs/releases/RELEASE-v2.1.0.md
```

Or web UI: Releases → Draft a new release → tag `v2.1.0`, title
`Ferra v2.1.0`, paste sections 1–3 of this file as the body, upload
`release/ferra-2.1.0-linux-x86_64` and the SHA256SUMS file as assets.
Expected URL: https://github.com/datnp1003/ferra/releases/tag/v2.1.0

Notes:

- The release binary is **not** committed to the repo
  (`release/` is git-ignored); it is a release asset only. It lives
  at `workspace/work/ferra-lang/release/ferra-2.1.0-linux-x86_64`
  (3,633,328 bytes, SHA-256 in §3 above). **As with v1.3.0, a clone
  of the repo will not contain this binary** — download it from
  Luna's link (ask Luna for a fresh upload link) and place it in
  `release/` before running `gh release create`, or upload it
  through the web UI. **Use this new binary, not the v2.0.0 prep
  binaries** (3,493,152 bytes, SHA-256 starting `868692f8…`, and
  2,963,792 bytes, SHA-256 starting `b6663f7f…`) — both are
  superseded.
- **Upload the SHA256SUMS file too** — the installer
  (`tooling/install.sh`) verifies the binary against
  `ferra-<version>-SHA256SUMS` when it exists, and cannot install
  from GitHub at all until the release has the binary asset.
- The v2.0.0 and v1.2.0 releases were prepared but never published
  and are now superseded — skip them.
- Stage binaries (`ferra-src-clean/clean-stage1/2/3`,
  `ferra-src-clean/port-stage1/2/3`, `ferra-src/stage1-ferra`,
  `stage2-ferra`) are also git-ignored and are **not** part of the
  release — they are kept on Luna's server for re-verification.
- The logo PNG/ICO files are git-ignored (`*.png`, `*.ico`) and were
  **not** pushed to GitHub — upload `ferra-logo-final.png` manually
  if the release page should show it.
- After publishing, the next steps are libraries
  (GUI/web/network/game), then the long-term goal: freestanding
  mode so an OS can be written in Ferra.

## 5. Intro post — draft

### Vietnamese

> **Ferra v2.1.0 — package manager, formatter, LSP, extension VS Code và target macOS.**
>
> Ngôn ngữ lập trình biên dịch thẳng ra mã máy, nhanh như C, an
> toàn như Rust: không VM, không GC, không LLVM. Ferra có
> `ferra.toml`, dependency theo đường dẫn, file `ferra.lock` và
> workspace — viết thư viện một lần, dùng lại ở mọi project, gọi
> qua `tên_package::hàm`. Code thì `ferra fmt` format tự động,
> còn `ferra lsp` gợi ý code với snippet ngay trong editor, và
> extension VS Code thì gom tất cả lại một chỗ.
>
> Đã có sẵn trait thật, float, đa luồng với `Mutex` và channel có
> giới hạn, target Windows `.exe` và macOS Mach-O, biên dịch file
> lớn chỉ tốn ~79 MB RAM. Compiler Ferra viết bằng chính Ferra,
> tự biên dịch chính nó — stage-2 với stage-3 byte-identical, và
> giờ nó hiểu cả project package manager. Mã nguồn mở tại
> https://github.com/datnp1003/ferra — tải binary v2.1.0 về chạy
> thử: `ferra run tests/fib.fer` → `55`.

### English

> **Ferra v2.1.0 — package manager, formatter, LSP, VS Code extension and a macOS target.**
>
> A programming language that compiles straight to machine code —
> fast like C, safe like Rust: no VM, no GC, no LLVM. Ferra has
> `ferra.toml`, path dependencies, a `ferra.lock` lockfile and
> workspaces — write a library once, reuse it in every project,
> call it as `package_name::function`. `ferra fmt` formats your
> code automatically, `ferra lsp` brings completion with snippets
> to your editor, and the VS Code extension bundles it all.
>
> Real traits, floats, multithreading with `Mutex` and bounded
> channels, Windows `.exe` and macOS Mach-O targets, and compiling
> large files peaks at ~79 MB RAM. Best of all: the Ferra compiler
> is written in Ferra itself and compiles itself — stage-2 and
> stage-3 are byte-identical, and it now understands package
> manager projects too. Open source at
> https://github.com/datnp1003/ferra — grab the v2.1.0 binary and
> try it: `ferra run tests/fib.fer` → `55`.
