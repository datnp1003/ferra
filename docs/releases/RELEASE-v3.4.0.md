# Ferra v3.4.0 — Release Notes

> **Prepared 2026-12-10, not yet published.** Tag + release creation are
> Dat's manual steps (§4). The numbers below were all measured in this
> release-prep run on Luna's server (Rust 1.100.1).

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
  (see §3). The Ferra-written compiler supports v3.4.0 projects
  and reports `ferra 3.4.0`, the same as the Rust compiler.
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
  LSP client.
- **Freestanding (v3.1.0):** Ferra programs can now run with no Linux
  underneath — raw pointers, inline asm and `volatile` for hardware
  access, an OS-free runtime with a bump allocator — so an operating
  system can be written in Ferra. That is the FerOS prerequisite
  (docs/design/FEROS.md §3.5, F0). QEMU boot of the freestanding
  "hello" was closed by FerOS F0 (boots on QEMU 8.2.2).
- **Concurrency, complete (v3.2.0):** atomics, `sleep`/`yield_now`,
  scoped threads, channel `try_send`/`try_recv`/`select`/unbounded,
  `Mutex::try_lock` + poisoning rule, futex-based blocking Mutex —
  see §2.
- **Verification & distribution (v3.3.0):** no language changes —
  the Intel macOS `ferra_argc` bug is fixed, the verification
  report (`docs/VERIFICATION.md`) records what was actually
  executed where, and the benchmark pack is current again.
- **Packages that scale (v3.4.0):** registry and git dependencies,
  `ferra publish`, `ferra clean`, incremental builds, caching under
  `~/.ferra/` — see §2.

Repository: https://github.com/datnp1003/ferra

## 2. Changelog — v3.3.0 → v3.4.0

### v3.4.0 — packages that scale (2026-12-10, `docs/design/V3.4.md`)

- **Registry dependencies:** `ferra.toml` can name a versioned
  dependency and the compiler resolves it from a registry —
  a local file-based registry for this first implementation
  (`<registry>/index/<name>` with lines `<version> <checksum>
  <dirname>`, package trees `<name>-<version>/`; the default
  registry is `<ferra-home>/registry`), verifies a checksum, and
  records the exact version in `ferra.lock` (`source =
  "registry+<name>@<version>"` plus a `checksum = "<hex>"` line).
  The checksum is FNV-1a 64-bit — integrity only, not
  cryptographic (SHA-256 is deferred: no Rust crates are allowed,
  and it would have to be written twice, Rust + Ferra, and kept in
  agreement). A registry spec may be a plain path or a `file://`
  URL; `http(s)://` is an error. Operating a public registry
  service is a separate decision (§12) — this release ships the
  client only.
- **Git dependencies:** a dependency can name a git URL +
  `rev` (pinned commit), `tag`, or `branch`. Cloned with the
  `git` CLI into `<ferra-home>/git/<fnv16(url@ref)>/`; `rev` is
  never re-fetched, `tag`/`branch` are re-fetched on non-offline
  builds. `ferra add --git` verifies with `git ls-remote`
  (unless `--offline`).
- **`ferra publish`:** publishes a package to a registry
  (`--manifest-path`, `--registry`, `--token`, `--dry-run`).
  Validates: no path dependencies, no branch git dependencies
  (pin `rev`/`tag`); the version must not already exist and must
  exceed the latest published version (monotonic — a deliberate
  Ferra rule, revisitable). `--dry-run` prints `would publish …
  (checksum <hex>)` and writes nothing. Warns (does not fail)
  when `description` is absent. No yank, no `--force` publish.
- **`ferra clean`:** removes `target/` (prints `removed
  <path>`); `--cache` also removes `<ferra-home>/cache`;
  prints `nothing to clean` when there is nothing. Never touches
  `ferra.lock`, `ferra.toml`, or sources.
- **Incremental builds:** a fingerprint file
  `<target>/.fingerprints/<normalized-name>.fp` (one line `<hex>
  <compiler-version> <target-triple>`, FNV-1a over the source
  set `ferra.toml` + `*.fer` mixed with the compiler version
  and target) decides staleness per package. A build whose every
  package is current and whose binaries all exist prints `fresh
  <path>` per binary and skips compilation entirely — the
  second build of an unchanged project is a measured no-op
  (see §3). Otherwise it prints `stale: <names>` and builds,
  then writes fingerprints. The staleness *decision* is
  per-package but the *rebuild* is whole-program (v2.0 has no
  object format); per-package codegen is future work.
- **Caching + offline:** compiled packages are cached under
  `~/.ferra/` (`$FERRA_HOME` else `$HOME/.ferra`; `--ferra-home
  <dir>` overrides), keyed by fingerprint. `ferra build` /
  `run` / `check` accept `--offline`: registry/git deps resolve
  from the populated cache only, and a missing entry is an error
  naming the package and cache path.
- **`std::fs::remove_file` / `remove_dir`:** the only language
  addition in this release, so the Ferra-written compiler can
  implement `ferra clean`. Both return `Result<(), String>`;
  ENOENT is `Err("file not found")`, other failures are
  `Err("cannot remove file")` / `Err("cannot remove directory")`.
  `remove_dir` removes one empty directory.
- **Port to the Ferra-written compiler** (`docs/self-hosting/
  PORT-V3.4.md`): all of the above, re-bootstrapped stage-2 vs
  stage-3 byte-identical, all gates green under port-stage3.
  One port bug was found by testing: taking `&` of a tuple
  field miscompiles in the Ferra compiler (same class as the
  documented `&struct.field` bug) — it made every package look
  stale and OOMed `test_driver` once; fixed by copying the value
  out first. The Ferra-written compiler's git support is
  cache-only (no process spawning) and `ferra add --git` adds
  the entry unverified with a note; `--ferra-home` defaults to
  `./.ferra` there (Ferra has no `std::env::var`).
- **Benchmark pack re-run:** `./bench/run.sh` on the release
  binary, `docs/BENCHMARK.md` updated. Startup p50 1.42 ms,
  tiny build 3.39 ms, fib(30) 11.84 ms, wc 10.62 ms; no
  measurable regression vs v3.3.0.
- **Not in v3.4.0:** `[features]` is deferred to v4.x (Ferra
  has no `#[cfg(feature)]` mechanism, so the table would be
  inert metadata). No public registry service, no private
  registries beyond a URL in `ferra.toml`, no build scripts (a
  package cannot run code at build time — deliberate, for
  security). Send-on-closed (Q7/B8) still open pending Dat's
  decision.

### Carried over from v3.3.0 (unchanged in this release)

- Verification & distribution (verification report,
  `install.sh` verified end-to-end against a local mirror),
  concurrency complete (atomics, `sleep`/`yield_now`, scoped
  threads, channel `try_send`/`try_recv`/`select`/unbounded,
  `Mutex::try_lock` + poisoning rule, futex Mutex), `std::net`
  ported to the Ferra-written compiler (TCP only), freestanding
  mode, raw pointers, inline asm, `volatile`, OS-free runtime,
  `std::net` + HTTP library + example server, macOS ARM64
  (structurally), package manager, LSP + formatter, VS Code
  extension — see `docs/releases/RELEASE-v3.3.0.md`.

## 3. Verified numbers (2026-12-10, release build)

Built and checked on Luna's server with Rust 1.100.1, all measured
in this release-prep run (debug compiler for `cargo test`, release
binary for the release-binary rows, port-stage3 for the Ferra-compiler
rows):

| Check | Command | Result |
|---|---|---|
| Test suite | `cargo test --release` | **497 passed, 0 failed** (474 unit + 7 http_e2e + 9 lsp_sessions + 7 registry_e2e) |
| Test suite (debug) | `cargo test` | **497 passed, 0 failed** |
| Release build | `cargo build --release` (Rust 1.100.1) | `target/release/ferra`, 4,951,792 bytes |
| Release binary SHA-256 | `sha256sum release/ferra-3.4.0-linux-x86_64` | `789e1ee7e0432061190da5bb14103be06ea67ce3fbc37c01f7d659db953959b8` |
| Version | `./release/ferra-3.4.0-linux-x86_64 --version` | `ferra 3.4.0` |
| fib | `ferra run tests/fib.fer` | `55` |
| hello | `ferra run examples/hello.fer` | `hello, ferra` |
| wc | `ferra run examples/wc.fer -- examples/wc_input.txt` | `4 13 75` (matches system `wc`) |
| traits | `ferra run tests/traits.fer` | `21, (3, 4), 42, (6, 8), 42, (2, 4), HELLO, 2, 10` |
| floats | `ferra run tests/floats.fer` | `3.75`, `pi=3.14159`, `NaN`, `inf` (among others) |
| threads_alloc | `ferra run tests/threads_alloc.fer` | `22000 22000` (both emitters) |
| threads spawn | `ferra run tests/threads_spawn.fer` | `5050` |
| threads mutex | `ferra run tests/threads_mutex.fer` | `4000` (4 threads × 1000) |
| channels basic | `ferra run tests/channels_basic.fer` | `15` |
| channels mpsc | `ferra run tests/channels_mpsc.fer` | `1000` (4 senders × 250) |
| channels pipeline | `ferra run tests/channels_pipeline.fer` | `110` |
| Package wc (project mode) | `ferra build -p wc --manifest-path packages/wc/ferra.toml`, then `./packages/wc/target/wc examples/wc_input.txt` | `4 13 75` |
| ELF output | `file` on binaries built by the release binary | `ELF 64-bit LSB executable, x86-64, statically linked, no section header` |
| macOS Intel fib (structural) | `ferra build tests/fib.fer --target macos-x86_64`, then `file` | `Mach-O 64-bit x86-64 executable, flags:<NOUNDEFS\|DYLDLINK\|TWOLEVEL\|PIE>`, 34,736 bytes — not executed |
| macOS ARM64 fib (structural) | `ferra build tests/fib.fer --target macos-aarch64`, then `file` | `Mach-O 64-bit arm64 executable, flags:<NOUNDEFS\|DYLDLINK\|TWOLEVEL\|PIE>`, 67,680 bytes — not executed |
| Windows fib (structural) | `ferra build tests/fib.fer --target windows-x86_64`, then `file` | `PE32+ executable (console) x86-64, for MS Windows, 3 sections`, 23,040 bytes — not executed (Wine is not installed on this host) |
| Formatter | `ferra fmt --check` on `examples/` + `tests/*.fer` | clean |
| Registry e2e (Rust) | `tests/registry_e2e.rs` (in `cargo test`) | 7/7: publish/add/build-twice (second build no-op, binary mtime unchanged), offline from populated cache, git dep (local repo, tag `v0.2.0`), clean, publish duplicate/lower-version rejection, dry-run writes nothing, fmt check |
| Incremental build (measured) | `ferra new` a project, `ferra add` a registry dep, `ferra build` twice | first build `stale: shout, app` + `built target/app`; second build `fresh target/app`, binary mtime unchanged |
| Bootstrap | release binary builds `port-stage1` (4,470,149 bytes) → `port-stage2` (178 s) → `port-stage3` (33 s); `cmp port-stage2 port-stage3` | exit 0 — **byte-identical**, 4,470,453 bytes; both report `ferra 3.4.0`; the release-built stage-1 is byte-identical to the debug-built one; stage-3 kept at `ferra-src-clean/port-stage3` |
| Ferra compiler gates (port-stage3) | fib / wc / threads_alloc / spawn / mutex / mpsc / pipeline / package wc | `55` / `4 13 75` / `22000 22000` / `5050` / `4000` / `1000` / `110` / `4 13 75` |
| Ferra compiler e2e / LSP (port-stage3) | `check_port_e2e.sh`, `check_lsp.sh` | **81/81**, **60/60** |
| Ferra compiler test drivers (port-stage3) | parser / manifest / registry / resolve / loader-project / typecheck / borrowck / ir / codegen compare / codegen smoke / driver + compare harness / fmt / json / analysis / lexer / loader-expand | 33/33, 45/45, 11/11, 32/32, 26/26, 63/63, 53/53, 22 + 1 documented diff, 16/16, 4/4, 94/94 + 22/22, 231/231, 79/79, 31/31, 13/13, 47/47 |
| Benchmark pack | `./bench/run.sh --ferra ./release/ferra-3.4.0-linux-x86_64` | startup p50 1.42 ms, tiny build 3.39 ms, fib(30) 11.84 ms, wc 10.62 ms; see `docs/BENCHMARK.md` |
| Installer | `tooling/install.sh` vs a local mirror of the published v3.1.0 binary | verified in v3.3.0 (see `docs/VERIFICATION.md` §6); not re-run in this release-prep run — the installer is unchanged since v3.3.0 |

Notes:

- **Send-on-closed (Q7/B8) is still open** — see §2. The panic is
  kept in v3.4.0; if Dat chooses `Result<(), T>` it lands as its
  own change after v3.4.0.
- **Mutex poisoning is unreachable in v3.4.0** — see §2. The API
  exists; no program can observe a poisoned mutex yet.
- **UDP is not ported to the Ferra-written compiler** — see §2.
  The Rust compiler's UDP works as in v3.1.0 (UDP `send_to` never
  verified end-to-end in the sandbox — EPERM, a sandbox
  restriction, not a Ferra bug).
- **Windows execution was not verified in this release-prep
  run** — `wine` is not installed in this session, so the `.exe`
  was verified structurally only. Execution under Wine 9.0 was
  verified during the Windows step on 2026-12-09; see
  `docs/design/WINDOWS-MACOS.md`. Real-Windows execution is still unverified.
- **macOS execution is unverified** (Intel and ARM64) — no macOS
  runner on the Linux build host. Run the Mach-O binaries on a
  real Mac and `codesign --verify` them (docs/design/WINDOWS-MACOS.md §7.5,
  §7.7; exact steps in `docs/VERIFICATION.md` §§3–4). The macOS ARM64 channel wait/wake bug found in v2.1 is
  still open.
- **Open bugs carried over, not fixed in this release:** B3 (ARM64
  lock never executed), B5 (UDP `send_to` end-to-end), B6
  (real-Windows execution, `install.ps1`, real VS Code).
- The release binary itself is a `cargo build --release` product
  (dynamically linked Rust binary, 4,951,792 bytes); Ferra programs
  it builds are static ELF executables, as the ELF row above shows.
- The Rust compiler scores 58/60 on the LSP harness
  (`completion.enum-variants`, `completion.dot-dotted`) — two
  cases where the Ferra LSP is ahead of the Rust LSP (documented
  in the harness). Pre-existing divergence, not a regression.
- The Ferra-written compiler's git support is cache-only and
  `ferra add --git` is unverified there (asserted divergences,
  see `docs/self-hosting/PORT-V3.4.md` §4); `--ferra-home`
  defaults to `./.ferra` under the Ferra-written compiler vs
  `$HOME/.ferra` under Rust.

Known limits (all fail with a clear `error:` instead of
miscompiling): no `dyn`, no associated types/consts, no default
trait bodies, no `async`/`await`, no `Condvar`, no `[features]`,
no public registry service, no GUI / web / networking in core
(networking is `std::net` + the HTTP package, Linux-only). LSP has no references /
rename / signature help (see §2). Freestanding limits: no guard
pages, no W^X, bump heap never reclaims (16 MiB then halt on OOM), no
floating-point/SIMD asm operands. See `README.md` and `docs/SPEC.md`
for the full lists.

## 4. How to publish this release (for Dat)

No publishing has been done. The GitHub connector Luna uses has **no
`create_release`, `create_tag`, or release-asset upload tool**, so
the tag and the release must be created by Dat — either with the
commands below or in the GitHub web UI. Run these steps from the
repo root (`workspace/work/ferra-lang`), with the GitHub account
`datnp1003` already authenticated. The local commit hash for this
release prep is filled in by Luna in the report that accompanies
this file.

**One decision first: v3.2.0 and v3.3.0 were never published.** The
local history since the published v3.1.0 (`5f4abb23`) contains the
whole v3.2.0 work (local head `780b66b`), the v3.3.0 work (local
head `c935a3d`), and the v3.4.0 work. Three options:

- **(a) Publish v3.2.0, then v3.3.0, then v3.4.0.** Tag v3.2.0 at
  `780b66b`, create the v3.2.0 release with its binary
  (`release/ferra-3.2.0-linux-x86_64`, SHA-256
  `d10b99b92f45e2b4cec12842b5a8354eb8c2014303d71143975334b63735d4ee`),
  then v3.3.0 at `c935a3d` with its binary
  (`release/ferra-3.3.0-linux-x86_64`, SHA-256
  `1e2b767ffd76c8b0f521cd91293a5c4466109ee746247e970e21127476af5e07`),
  then v3.4.0 at the release-prep commit with the v3.4.0 binary
  below.
- **(b) Skip v3.2.0 and v3.3.0, publish v3.4.0 directly.** This is
  what happened with v2.0.0 (skipped in favour of v2.1.0): tag
  v3.4.0 at the release-prep commit and release it with the
  v3.4.0 binary below. The v3.2.0 and v3.3.0 features ship inside
  v3.4.0; only those two tags/releases never exist.
- **(c) Publish v3.3.0, then v3.4.0 (skip v3.2.0 only).** Tag
  v3.3.0 at `c935a3d` with its binary, then v3.4.0 at the
  release-prep commit.

Either way, push `main` first (step 2) — the push carries the
v3.2.0, v3.3.0, and v3.4.0 commits together.

```sh
# 1. Make sure the working tree is clean and on the release commit
git status --short          # expect empty output
git log --oneline -1        # expect the v3.4.0 release-prep commit

# 2. Push the release-prep commit to GitHub
git push origin main

# 3a. Options (a)/(c) only — tag the earlier releases at their own commits first
git tag -a v3.2.0 -m "Ferra v3.2.0 — concurrency, complete: atomics, sleep/yield, scoped threads, try/select/unbounded channels, try_lock, futex Mutex; std::net ported to the Ferra compiler" 780b66b
git push origin v3.2.0
git tag -a v3.3.0 -m "Ferra v3.3.0 — verification & distribution: Intel macOS ferra_argc fix (B1), verification report, benchmark re-run; no language changes" c935a3d
git push origin v3.3.0

# 3b. Tag the release (annotated tag, pointing at the release commit)
git tag -a v3.4.0 -m "Ferra v3.4.0 — packages that scale: registry + git dependencies, ferra publish, ferra clean, incremental builds, caching under ~/.ferra; [features] deferred to v4.x"
git push origin v3.4.0

# 4. Create the GitHub release (tag v3.4.0, title "Ferra v3.4.0")
#    Release body: copy sections 1–3 of this file (everything above
#    this section). Attach the release binary and a SHA256SUMS file:
#    release/ferra-3.4.0-linux-x86_64
#    (or with gh:)
sha256sum release/ferra-3.4.0-linux-x86_64 > release/ferra-3.4.0-SHA256SUMS
gh release create v3.4.0 release/ferra-3.4.0-linux-x86_64 release/ferra-3.4.0-SHA256SUMS \
  --title "Ferra v3.4.0" \
  --notes-file docs/releases/RELEASE-v3.4.0.md
```

Or web UI: Releases → Draft a new release → tag `v3.4.0`, title
`Ferra v3.4.0`, paste sections 1–3 of this file as the body, upload
`release/ferra-3.4.0-linux-x86_64` and the SHA256SUMS file as assets.
Expected URL: https://github.com/datnp1003/ferra/releases/tag/v3.4.0

Notes:

- The release binary is **not** committed to the repo
  (`release/` is git-ignored); it is a release asset only. It lives
  at `workspace/work/ferra-lang/release/ferra-3.4.0-linux-x86_64`
  (4,951,792 bytes, SHA-256 in §3 above). **As with v3.1.0, a clone
  of the repo will not contain this binary** — download it from
  Luna's link (ask Luna for a fresh upload link) and place it in
  `release/` before running `gh release create`, or upload it
  through the web UI. **Use this new binary, not the v3.3.0 binary**
  (4,769,120 bytes, SHA-256 starting `1e2b767f…`).
- **Upload the SHA256SUMS file too** — the installer
  (`tooling/install.sh`) verifies the binary against
  `ferra-<version>-SHA256SUMS` when it exists, and cannot install
  from GitHub at all until the release has the binary asset.
- Stage binaries (`ferra-src-clean/port-stage1/2/3`,
  `ferra-src-clean/clean-stage1/2/3`, `ferra-src/stage1-ferra`,
  `stage2-ferra`, `/tmp/port34/stage*`) are also git-ignored and are
  **not** part of the release.

## 5. Intro post — draft

### Vietnamese

> **Ferra v3.4.0 — gói phần mềm đã có thể mở rộng: registry, git dep, publish, build tăng dần.**
>
> Trước đây Ferra chỉ dùng được dependency là đường dẫn local.
> Bản này thêm dependency từ registry (file-based, kiểm tra
> checksum, khóa đúng phiên bản trong `ferra.lock`) và từ git
> (URL + `rev`/`tag`/`branch`), lệnh `ferra publish` để đẩy
> gói lên registry và `ferra clean` để dọn `target/` + cache,
> build tăng dần (build lần hai của project không đổi là no-op
> — in `fresh target/app`, không biên dịch lại), cache dưới
> `~/.ferra/` và `--offline` dùng cache đã có. Thêm
> `std::fs::remove_file` / `remove_dir` để compiler viết bằng
> Ferra tự dọn được. `[features]` hoãn sang v4.x (chưa có cơ
> chế `#[cfg(feature)]`). Đã kiểm chứng đầy đủ: `cargo test`
> 497/497, LSP 60/60, e2e 81/81, tự biên dịch byte-identical,
> benchmark chạy lại (khởi động 1.42 ms). Mã nguồn mở tại
> https://github.com/datnp1003/ferra — tải binary v3.4.0 về
> chạy thử: `ferra run tests/fib.fer` → `55`.

### English

> **Ferra v3.4.0 — packages that scale: registry, git deps, publish, incremental builds.**
>
> Until now Ferra only supported local path dependencies. This
> release adds dependencies from a registry (file-based,
> checksum-verified, exact version locked in `ferra.lock`) and
> from git (URL + `rev`/`tag`/`branch`), `ferra publish` to
> push a package to a registry and `ferra clean` to remove
> `target/` + cache, incremental builds (a second build of an
> unchanged project is a no-op — it prints `fresh target/app`
> and recompiles nothing), caching under `~/.ferra/` and
> `--offline` use from a populated cache. It also adds
> `std::fs::remove_file` / `remove_dir` so the Ferra-written
> compiler can clean up after itself. `[features]` is deferred
> to v4.x (no `#[cfg(feature)]` mechanism yet). Fully verified:
> `cargo test` 497/497, LSP 60/60, e2e 81/81, self-compilation
> byte-identical, benchmark re-run (startup 1.42 ms). Open
> source at https://github.com/datnp1003/ferra — grab the v3.4.0
> binary and try it: `ferra run tests/fib.fer` → `55`.
