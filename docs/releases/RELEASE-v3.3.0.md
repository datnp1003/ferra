# Ferra v3.3.0 — Release Notes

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
  (see §3). The Ferra-written compiler supports v3.3.0 projects
  and reports `ferra 3.3.0`, the same as the Rust compiler.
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

Repository: https://github.com/datnp1003/ferra

## 2. Changelog — v3.2.0 → v3.3.0

### v3.3.0 — verification & distribution (2026-12-10, `docs/VERIFICATION.md`)

- **B1 fixed — Intel macOS `ferra_argc`:** commit `952b00c` had
  added a 7th writable quad (`ferra_alloc_lock`) to `build_rodata`,
  but the Intel Mach-O writer in `src/elf.rs` still used a 48-byte
  quad tail, so `ferra_argc` resolved into read-only `__const`
  instead of `__data` (and `__data` was 8 bytes short, shifting
  the lazy pointers and `__got`). New constant
  `MAC_DATA_QUADS_BYTES = 56`, mirroring `MAC64_DATA_QUADS_BYTES`
  in `src/arm64_emit.rs`: `__data` is now 64 bytes (8-byte
  image-loader-cache word + 7 quads), lazy pointers at
  `__data + 64`, `__got` at `__data + 64 + 24*8`. The Intel test,
  which had asserted the same inconsistent 56/224 layout, now
  asserts the consistent one, and a new regression test
  `mac_data_quads_layout` pins the entry shim's argc/argv stores
  on `__data + 8` / `__data + 16` — never in `__const`.
  `docs/design/WINDOWS-MACOS.md` §2.5.3 corrected to match.
  **Honest scope:** fixed in code + test only. No binary has been
  executed on a real Intel Mac yet — that is Dat's manual step
  (`docs/VERIFICATION.md` §3).
- **Verification report (`docs/VERIFICATION.md`):** per-target
  record of what was executed where, with measured outputs, and
  the exact manual steps left for Dat (real Intel Mac incl.
  `codesign --verify` + `std::env::args` check, real Apple
  Silicon Mac incl. the ARM64 lock execution B3, real Windows +
  `install.ps1`, real VS Code). No FAQ macOS/Windows row moved
  to "shipped" on structural evidence alone.
- **Benchmark pack re-run:** `./bench/run.sh` on the release
  binary, `docs/BENCHMARK.md` updated (numbers were stale since
  v2.0.0). Startup p50 1.37 ms, tiny build 4.35 ms, fib(30)
  11.91 ms, wc 11.04 ms; test-driver `check` now 1740 items,
  0.76 s / 120.5 MB RSS.
- **Two stale-version bugs found by running the gates, fixed:**
  `ferra-src-clean/check_lsp.py` asserted `serverInfo` version
  `"3.1.0"` (harness scored 59/60 while both servers correctly
  reported 3.2.0 — it now derives the expectation from
  `<binary> --version`); `bench/bench.py` hardcoded
  `"ferra 3.1.0"` in its `--version` gate and defaulted to the
  2.0.0 release binary (it now accepts any `ferra X.Y.Z` and
  prefers `target/release/ferra`).
- **`install.sh` verified end-to-end** against a local mirror of
  the published v3.1.0 binary (SHA-256 verified, tamper case
  refuses to install, missing-asset case fails clearly). The
  real-GitHub download is still unproven from this host — the
  repo is private without a token.
- **VS Code extension, partial checks:** `tsc` typecheck clean,
  esbuild compile clean, grammar/config/snippets JSON valid,
  12 snippets present, `activate()` registers
  `ferra.formatFile` / `ferra.runFile` / `ferra.checkFile`
  under a node stub of the `vscode` API, and `ferra lsp`
  answers `initialize` correctly when spawned directly. Not run
  in real VS Code; the checked-in `.vsix` is version 2.0.0 and
  stale vs the 3.3.0 source — repackage before installing.
- **UDP `send_to` (B5) re-attempted, still blocked:** the sandbox
  still refuses `sendto` with a destination (`EPERM`, confirmed
  with strace and a Python control experiment). Needs a
  non-sandbox host. Not a Ferra bug.
- **Not in v3.3.0:** no language changes of any kind; no new
  features. Send-on-closed (Q7/B8) still open pending Dat's
  decision.

### Carried over from v3.2.0 (unchanged in this release)

- Concurrency complete (atomics, `sleep`/`yield_now`, scoped
  threads, channel `try_send`/`try_recv`/`select`/unbounded,
  `Mutex::try_lock` + poisoning rule, futex Mutex), `std::net`
  ported to the Ferra-written compiler (TCP only), freestanding
  mode, raw pointers, inline asm, `volatile`, OS-free runtime,
  `std::net` + HTTP library + example server, macOS ARM64
  (structurally), package manager, LSP + formatter, VS Code
  extension — see `docs/releases/RELEASE-v3.2.0.md`.

## 3. Verified numbers (2026-12-10, release build)

Built and checked on Luna's server with Rust 1.100.1, all measured
in this release-prep run (debug compiler for `cargo test`, release
binary for the release-binary rows, port-stage3 for the Ferra-compiler
rows):

| Check | Command | Result |
|---|---|---|
| Test suite | `cargo test --release` | **475 passed, 0 failed** (459 unit + 7 http_e2e + 9 lsp_sessions) |
| Release build | `cargo build --release` (Rust 1.100.1) | `target/release/ferra`, 4,769,120 bytes |
| Release binary SHA-256 | `sha256sum release/ferra-3.3.0-linux-x86_64` | `1e2b767ffd76c8b0f521cd91293a5c4466109ee746247e970e21127476af5e07` |
| Version | `./release/ferra-3.3.0-linux-x86_64 --version` | `ferra 3.3.0` |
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
| Bootstrap | release binary builds `port-stage1` (4,231,640 bytes, 1.0 s) → `port-stage2` (24.6 s) → `port-stage3` (27.3 s); `cmp port-stage2 port-stage3` | exit 0 — **byte-identical**, 4,231,583 bytes; both report `ferra 3.3.0`; stage-3 kept at `/tmp/port33b/stage3` for this run |
| Ferra compiler gates (port-stage3) | fib / wc / threads_alloc / spawn / mutex / mpsc / pipeline / package wc | `55` / `4 13 75` / `22000 22000` / `5050` / `4000` / `1000` / `110` / `4 13 75` |
| Ferra compiler e2e / LSP (port-stage3) | `check_port_e2e.sh`, `check_lsp.sh` | **59/59**, **60/60** |
| Benchmark pack | `./bench/run.sh --ferra ./target/release/ferra` | startup p50 1.37 ms, tiny build 4.35 ms, fib(30) 11.91 ms, wc 11.04 ms; see `docs/BENCHMARK.md` |
| Installer | `tooling/install.sh` vs a local mirror of the published v3.1.0 binary | exit 0, SHA-256 verified, `ferra 3.1.0` installed; tamper case refused (exit 1); see `docs/VERIFICATION.md` §6 |

Notes:

- **Send-on-closed (Q7/B8) is still open** — see §2. The panic is
  kept in v3.3.0; if Dat chooses `Result<(), T>` it lands as its
  own change after v3.3.0.
- **Mutex poisoning is unreachable in v3.3.0** — see §2. The API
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
  (dynamically linked Rust binary, 4,769,120 bytes); Ferra programs
  it builds are static ELF executables, as the ELF row above shows.
- The Rust compiler scores 58/60 on the LSP harness
  (`completion.enum-variants`, `completion.dot-dotted`) — two
  cases where the Ferra LSP is ahead of the Rust LSP (documented
  in the harness). Pre-existing divergence, not a regression.

Known limits (all fail with a clear `error:` instead of
miscompiling): no `dyn`, no associated types/consts, no default
trait bodies, no `async`/`await`, no `Condvar`, no registry/git
dependencies, no GUI / web / networking in core (networking is
`std::net` + the HTTP package, Linux-only). LSP has no references /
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

**One decision first: v3.2.0 was never published.** The local
history since the published v3.1.0 (`5f4abb23`) contains the whole
v3.2.0 work (local head `780b66b`) plus the v3.3.0 work. Two
options:

- **(a) Publish v3.2.0 first, then v3.3.0.** Tag v3.2.0 at
  `780b66b`, create the v3.2.0 release with its binary
  (`release/ferra-3.2.0-linux-x86_64`, SHA-256
  `d10b99b92f45e2b4cec12842b5a8354eb8c2014303d71143975334b63735d4ee`),
  then tag v3.3.0 at the release-prep commit and release it
  with the v3.3.0 binary below.
- **(b) Skip v3.2.0 and publish v3.3.0 directly.** This is what
  happened with v2.0.0 (skipped in favour of v2.1.0): tag v3.3.0
  at the release-prep commit and release it with the v3.3.0
  binary below. The v3.2.0 features ship inside v3.3.0; only the
  v3.2.0 tag/release never exists.

Either way, push `main` first (step 2) — the push carries the
v3.2.0 and v3.3.0 commits together.

```sh
# 1. Make sure the working tree is clean and on the release commit
git status --short          # expect empty output
git log --oneline -1        # expect the v3.3.0 release-prep commit

# 2. Push the release-prep commit to GitHub
git push origin main

# 3a. Option (a) only — tag v3.2.0 at its own commit first
git tag -a v3.2.0 -m "Ferra v3.2.0 — concurrency, complete: atomics, sleep/yield, scoped threads, try/select/unbounded channels, try_lock, futex Mutex; std::net ported to the Ferra compiler" 780b66b
git push origin v3.2.0

# 3b. Tag the release (annotated tag, pointing at the release commit)
git tag -a v3.3.0 -m "Ferra v3.3.0 — verification & distribution: Intel macOS ferra_argc fix (B1), verification report, benchmark re-run; no language changes"
git push origin v3.3.0

# 4. Create the GitHub release (tag v3.3.0, title "Ferra v3.3.0")
#    Release body: copy sections 1–3 of this file (everything above
#    this section). Attach the release binary and a SHA256SUMS file:
#    release/ferra-3.3.0-linux-x86_64
#    (or with gh:)
sha256sum release/ferra-3.3.0-linux-x86_64 > release/ferra-3.3.0-SHA256SUMS
gh release create v3.3.0 release/ferra-3.3.0-linux-x86_64 release/ferra-3.3.0-SHA256SUMS \
  --title "Ferra v3.3.0" \
  --notes-file docs/releases/RELEASE-v3.3.0.md
```

Or web UI: Releases → Draft a new release → tag `v3.3.0`, title
`Ferra v3.3.0`, paste sections 1–3 of this file as the body, upload
`release/ferra-3.3.0-linux-x86_64` and the SHA256SUMS file as assets.
Expected URL: https://github.com/datnp1003/ferra/releases/tag/v3.3.0

Notes:

- The release binary is **not** committed to the repo
  (`release/` is git-ignored); it is a release asset only. It lives
  at `workspace/work/ferra-lang/release/ferra-3.3.0-linux-x86_64`
  (4,769,120 bytes, SHA-256 in §3 above). **As with v3.1.0, a clone
  of the repo will not contain this binary** — download it from
  Luna's link (ask Luna for a fresh upload link) and place it in
  `release/` before running `gh release create`, or upload it
  through the web UI. **Use this new binary, not the v3.2.0 binary**
  (4,769,112 bytes, SHA-256 starting `d10b99b9…`).
- **Upload the SHA256SUMS file too** — the installer
  (`tooling/install.sh`) verifies the binary against
  `ferra-<version>-SHA256SUMS` when it exists, and cannot install
  from GitHub at all until the release has the binary asset.
  (This matters more than usual for v3.3.0: the installer was
  verified in this milestone, but only against a local mirror —
  the first real-GitHub install will be the proof that the
  download path works.)
- Stage binaries (`ferra-src-clean/port-stage1/2/3`,
  `ferra-src-clean/clean-stage1/2/3`, `ferra-src/stage1-ferra`,
  `stage2-ferra`, `/tmp/port33b/stage*`) are also git-ignored and are
  **not** part of the release.

## 5. Intro post — draft

### Vietnamese

> **Ferra v3.3.0 — sửa lỗi macOS Intel + báo cáo xác minh: không thêm tính năng, chỉ làm cho những gì đã có trở nên đáng tin.**
>
> Bản này không có tính năng ngôn ngữ mới. Nó sửa một lỗi thật trên
> macOS Intel (`ferra_argc` trỏ nhầm vào vùng chỉ-đọc `__const`
> thay vì `__data` — `std::env::args` sai trên máy Mac Intel),
> và đi kèm một báo cáo xác minh viết rõ từng mục tiêu đã được
> chạy thật ở đâu, đo được gì, và còn thiếu bước nào
> (`docs/VERIFICATION.md`): Linux chạy đủ mọi gate
> (`cargo test` 475/475, LSP 60/60, e2e 59/59, tự biên dịch
> byte-identical), benchmark chạy lại (khởi động 1.37 ms),
> `install.sh` kiểm tra end-to-end với xác minh SHA-256.
> Còn lại cho Dat làm tay: chạy thật trên Mac Intel, Mac Apple
> Silicon, Windows thật, và VS Code thật — các bước cụ thể đã
> ghi trong báo cáo. Mã nguồn mở tại
> https://github.com/datnp1003/ferra — tải binary v3.3.0 về chạy
> thử: `ferra run tests/fib.fer` → `55`.

### English

> **Ferra v3.3.0 — Intel macOS fix + verification report: no new features, just making what exists trustworthy.**
>
> This release adds no language features. It fixes a real bug on
> Intel macOS (`ferra_argc` pointed into read-only `__const`
> instead of `__data` — `std::env::args` was wrong on Intel
> Macs), and ships a verification report that states plainly,
> per target, what was actually executed where, what was
> measured, and what is still missing (`docs/VERIFICATION.md`):
> Linux runs every gate (`cargo test` 475/475, LSP 60/60, e2e
> 59/59, self-compilation byte-identical), the benchmark pack
> re-run (startup 1.37 ms), `install.sh` verified end-to-end
> with SHA-256 checks. Still to do by hand: real Intel Mac, real
> Apple Silicon Mac, real Windows, and real VS Code — the exact
> steps are in the report. Open source at
> https://github.com/datnp1003/ferra — grab the v3.3.0 binary and
> try it: `ferra run tests/fib.fer` → `55`.
