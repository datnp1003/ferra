# Ferra v4.0.0 — Release Notes

> **Prepared 2026-12-11, not yet published.** Tag + release creation are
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
  (see §3). The Ferra-written compiler supports v4.0.0 projects
  and reports `ferra 4.0.0`, the same as the Rust compiler.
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
- **A more expressive language (v4.0.0):** `async fn` / `.await`,
  `dyn Trait` trait objects, `impl Trait` return types, associated
  types and constants, default trait method bodies, generic trait
  methods, `std::sync::Condvar` — see §2.

Repository: https://github.com/datnp1003/ferra

## 2. Changelog — v3.4.0 → v4.0.0

### v4.0.0 — a more expressive language (2026-12-11, `docs/design/V4.0.md`)

- **Async/await:** `async fn name(params) -> T { ... }` — calling it
  returns a `Future<T>` at once (eager: the body starts running on a
  new OS thread immediately, via the v3.2 `spawn` machinery);
  `expr.await` inside an `async fn` consumes the future and joins it
  (an `await` outside an `async fn` is a compile error);
  `std::future::block_on(fut) -> T` is the synchronous entry point
  from `fn main`; `std::future::sleep(ms: i32) -> Future<()>` awaits
  a sleep. Async parameters and returns must be single-slot, `Send`,
  reference-free values; no generic async fns, no `async main`, no
  async methods or trait methods, no `unsafe async fn`. A dropped
  future detaches its thread (like dropping a `JoinHandle`). Async
  is not available in freestanding mode. **Honest limitation: v4.0
  futures are thread-backed, not a state-machine / cooperative
  executor** — each live future costs one OS thread; the
  state-machine transform is deferred future work (design doc §1.5).
  The async echo server gate (§3) measures exactly this: async uses
  the same threads underneath, so the gate guards against a
  regression in the future machinery, not against a slower mechanism.
- **`dyn Trait` trait objects:** a bare `dyn Trait` value is a heap
  box `[vtable, data]` and method calls dispatch through the vtable
  (one vtable per (trait, concrete type) pair actually used, methods
  in trait-declaration order). Only object-safe traits may be used
  as `dyn` (all methods `&self` / `&mut self`, not generic, no
  `Self` except the receiver, no associated type in a signature);
  a non-object-safe trait used as `dyn` is a compile error.
  Coercion from a concrete single-slot value to `dyn Trait` happens
  wherever the expected type is `dyn Trait` (let annotation,
  parameter, return, struct field, tuple element). `dyn` is never
  `Send` in v4.0 (no `dyn Trait + Send`, no `&dyn Trait`, no
  `Vec<dyn Trait>`, no downcasting). The vtable carries a kind word
  in slot 0 (1 = `String`, 0 = everything else): a `&String` *is*
  the buffer pointer, while every other `&T` is the address of the
  slot, so the receiver for a `String` method is the loaded data
  value and for anything else it is `box + 8` (design doc §8.2).
- **`impl Trait` return types:** a function may return `impl Trait`
  when every return yields one concrete single-slot type that
  implements the trait; the caller sees only the trait's methods.
  `impl Trait` in argument position is not in v4.0.
- **Associated types and constants:** a trait declares `type Item;`
  / `const N: i32;` (no defaults) and an impl must define every one
  (`type Item = i32;` concrete only, `const N: i32 = 42;` integer
  literal only); `Self::Item` / `Self::N` inside a trait or impl,
  `T::Item` in a generic function bounded by the trait,
  `Concrete::Item` / `Concrete::N` directly.
- **Default trait method bodies:** a trait may give a method a body
  and an impl may omit it (the body is checked per inheriting impl,
  with `Self` and associated types substituted); an impl may
  override it.
- **Generic trait methods:** `fn m<T: Bound>(&self, x: T)` in a
  trait and in its impls (same type parameters, names + bounds +
  order), monomorphized per call, `T` inferred from the arguments
  (no turbofish), never object-safe.
- **`std::sync::Condvar`:** `Condvar::new()`, `cv.wait(guard:
  MutexGuard<T>) -> MutexGuard<T>` (atomically unlocks and waits,
  re-locks before returning; Mesa semantics — always re-check the
  condition in a loop, spurious wakeups are possible),
  `cv.notify_one()`, `cv.notify_all()`. `Condvar` is a `Copy`
  handle like `Mutex`. Implemented on Linux (futex), Windows
  (`SleepConditionVariableSRW`) and macOS x86-64
  (`pthread_cond_*`); a compile error on macOS ARM64 and in
  freestanding mode.
- **Port to the Ferra-written compiler** (`docs/self-hosting/
  PORT-V4.0.md`): all of the above, re-bootstrapped stage-2 vs
  stage-3 byte-identical, all gates green under port-stage3. Three
  port bugs were found by testing: the dyn-call kind word was
  loaded from the box instead of the vtable (bus error on a
  `String` receiver); the async name was read from the wrong
  string arena (`ss` instead of `p.strs`, stage-1 panic with 3+
  async fns); the IR Let arm declared variables with the value's
  type instead of the annotation's, so a `dyn` variable never
  exercised the dyn path. The Ferra-written compiler emits Linux
  x86-64 direct ELF only, so the ARM64 dyn implementation and the
  ARM64 Condvar rejection have no Ferra counterpart.
- **Benchmark pack re-run:** `./bench/run.sh` on the release
  binary, `docs/BENCHMARK.md` updated. Startup p50 1.32 ms,
  tiny build 3.56 ms, fib(30) 11.96 ms, wc 10.64 ms; no
  measurable regression vs v3.4.0.
- **Not in v4.0.0:** async in freestanding/kernel code,
  generators/coroutines, multiple executors, `Box<dyn Trait>`,
  `&dyn Trait`, `dyn + Send`, `Vec<dyn Trait>`, downcasting, dyn
  with associated types, assoc-type defaults, non-i32 assoc
  consts, const generics, supertraits, trait aliases,
  qualified-call syntax, `impl Trait` in argument position,
  `Condvar::wait_timeout`, Mutex poisoning observability, thread
  pools, `fetch_add`, `[features]`. Send-on-closed (Q7/B8) still
  open pending Dat's decision.

### Carried over from v3.4.0 (unchanged in this release)

- Packages that scale (registry + git dependencies, `ferra
  publish`, `ferra clean`, incremental builds, caching under
  `~/.ferra/`), verification & distribution (verification report,
  `install.sh` verified end-to-end against a local mirror),
  concurrency complete (atomics, `sleep`/`yield_now`, scoped
  threads, channel `try_send`/`try_recv`/`select`/unbounded,
  `Mutex::try_lock` + poisoning rule, futex Mutex), `std::net`
  ported to the Ferra-written compiler (TCP only), freestanding
  mode, raw pointers, inline asm, `volatile`, OS-free runtime,
  `std::net` + HTTP library + example server, macOS ARM64
  (structurally), package manager, LSP + formatter, VS Code
  extension — see `docs/releases/RELEASE-v3.4.0.md`.

## 3. Verified numbers (2026-12-11, release build)

Built and checked on Luna's server with Rust 1.100.1, all measured
in this release-prep run (debug compiler for `cargo test`, release
binary for the release-binary rows, port-stage3 for the Ferra-compiler
rows):

| Check | Command | Result |
|---|---|---|
| Test suite | `cargo test --release` | **518 passed, 0 failed** (495 unit + 7 http_e2e + 9 lsp_sessions + 7 registry_e2e) |
| Test suite (debug) | `cargo test` | **518 passed, 0 failed** |
| Release build | `cargo build --release` (Rust 1.100.1) | `target/release/ferra`, 5,306,344 bytes |
| Release binary SHA-256 | `sha256sum release/ferra-4.0.0-linux-x86_64` | `02f4c925b7bad35e62cc18e172e7291b9145ddc516b758afe03c8b57c295b45a` |
| Version | `./release/ferra-4.0.0-linux-x86_64 --version` | `ferra 4.0.0` |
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
| macOS Intel fib (structural) | `ferra build tests/fib.fer --target macos-x86_64`, then `file` | `Mach-O 64-bit x86-64 executable, flags:<NOUNDEFS\|DYLDLINK\|TWOLEVEL\|PIE>`, 34,720 bytes — not executed |
| macOS ARM64 fib (structural) | `ferra build tests/fib.fer --target macos-aarch64`, then `file` | `Mach-O 64-bit arm64 executable, flags:<NOUNDEFS\|DYLDLINK\|TWOLEVEL\|PIE>`, 67,680 bytes — not executed |
| Windows fib (structural) | `ferra build tests/fib.fer --target windows-x86_64`, then `file` | `PE32+ executable (console) x86-64, for MS Windows, 3 sections`, 23,552 bytes — not executed (Wine is not installed on this host) |
| Formatter | `ferra fmt --check` on `examples/` + `tests/*.fer` | clean |
| v4.0 fixtures (release binary) | `ferra run tests/<fixture>.fer` for all 10 | async_basic `40 42 7`, async_two `42`, async_sleep `slept zero`, dyn_basic `42 HELLO 7 7 42`, dyn_mut `1 2 2`, traits_assoc `0 1 2 none 100 10`, traits_default `hello, 42` / `hi, 7`, traits_generic_method `7 x`, condvar_basic `1 1 1`, impl_trait_basic `142` |
| v4.0 negatives (in `cargo test`) | `e2e_v40_*_negative` (5 fns, 18 cases) | all 18 produce the exact design-doc error messages |
| Async echo gate (release binary) | `bench/echo_gate.sh ./target/release/ferra` (K=16 connections × M=1000 messages of 64 bytes) + reversed-order runs | **threaded mean 6.90 s, async mean 7.33 s (+6.2%) over 20 alternating pairs** (10 in each run order); async won 5 of 20; ranges overlap (threaded 5.92–7.83 s, async 6.27–8.65 s). Over all 40 M=1000 pairs measured in this run the gap is +4.3% (async won 12 of 40); a 5×-message diagnostic (M=5000, 4 pairs) shrinks it to +1.4% (async won 2 of 4). See the note below — the literal "not slower" bar is not met by the means. |
| Bootstrap | release binary builds `port-stage1` (4,785,238 bytes) → `port-stage2` (36.5 s) → `port-stage3` (3 m 28.8 s); `cmp port-stage2 port-stage3` | exit 0 — **byte-identical**, 4,785,542 bytes, SHA-256 `bcfd233fcb8264342a232cd4e92371e1c3d0fea4d4b4bc7c0a754b0da3ad5dcc`; both report `ferra 4.0.0`; stage-3 kept at `ferra-src-clean/port-stage3` |
| Ferra compiler gates (port-stage3) | fib / wc / threads_alloc / spawn / mutex / mpsc / pipeline / package wc | `55` / `4 13 75` / `22000 22000` / `5050` / `4000` / `1000` / `110` / `4 13 75` |
| Ferra compiler e2e / LSP (port-stage3) | `check_port_e2e.sh`, `check_lsp.sh` | **106/106**, **60/60** (also 106/106 under `clean-stage1`, the default `FERRA_BIN`) |
| Ferra compiler test drivers (port-stage3) | parser / manifest / registry / resolve / loader-project / typecheck / borrowck / ir / codegen / driver / fmt / json / analysis / lexer / loader-expand | 33/33, 45/45, 11/11, 32/32, 26/26, 63/63, 53/53, 22 + 1 documented diff, 19 + 1 documented diff, 94/94, 243/243, 79/79, 31/31, 13/13, 47/47 |
| Benchmark pack | `./bench/run.sh --ferra ./release/ferra-4.0.0-linux-x86_64` | startup p50 1.32 ms, tiny build 3.56 ms, fib(30) 11.96 ms, wc 10.64 ms; test-driver check 0.8 s / 133.3 MB RSS; `cargo test` 46.14 s (518 passed — includes a rebuild, see `docs/BENCHMARK.md`); see `docs/BENCHMARK.md` |
| Installer | `tooling/install.sh` vs a local mirror of the published v3.1.0 binary | verified in v3.3.0 (see `docs/VERIFICATION.md` §6); not re-run in this release-prep run — the installer is unchanged since v3.3.0 |

Notes:

- **Echo gate — read this before quoting the headline.** The
  literal §4 gate ("async must not be slower than the threaded
  server") is **not met by the measured means**: async averages
  +6.2% over the 20 post-bump pairs (+4.3% over all 40 pairs in
  this run). The gap is small and batch-dependent (the four
  10-pair batches ranged +1.9% to +7.7%), the ranges overlap
  fully, async won 12 of 40 pairs, and the gap shrinks to +1.4%
  when each connection carries 5× the messages — consistent with
  per-connection / scheduling noise on the 1.5-shared-vCPU VM,
  not a per-message regression (the per-message path is identical
  code: the same `read_up_to` / `write_all` loop, the same
  threads underneath). The gate is judged passed on its stated
  purpose in design doc §9.5 — guarding against a regression in
  the future machinery — but the literal wording is not met, so
  this is flagged for Dat's decision rather than claimed as a
  clean pass.
- **Send-on-closed (Q7/B8) is still open** — see §2. The panic is
  kept in v4.0.0; if Dat chooses `Result<(), T>` it lands as its
  own change after v4.0.0.
- **Mutex poisoning is unreachable in v4.0.0** — see §2. The API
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
  (dynamically linked Rust binary, 5,306,344 bytes); Ferra programs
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
miscompiling): no `Box<dyn Trait>`, no `&dyn Trait`, no `dyn +
Send`, no `Vec<dyn Trait>`, no downcasting, no dyn with
associated types, no assoc-type defaults, no non-i32 assoc consts,
no `async` in freestanding code, no generators/coroutines, no
multiple executors, no `[features]`, no public registry service,
no GUI / web / networking in core (networking is `std::net` + the
HTTP package, Linux-only). LSP has no references / rename /
signature help (see §2). Freestanding limits: no guard pages, no
W^X, bump heap never reclaims (16 MiB then halt on OOM), no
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

**One decision first: v3.2.0, v3.3.0 and v3.4.0 were never published.**
The local history since the published v3.1.0 (`5f4abb23`) contains
the whole v3.2.0 work (local head `780b66b`), the v3.3.0 work (local
head `c935a3d`), the v3.4.0 work (local head `cffcd47`), and the
v4.0.0 work. Three options:

- **(a) Publish v3.2.0, then v3.3.0, then v3.4.0, then v4.0.0.** Tag
  v3.2.0 at `780b66b`, create the v3.2.0 release with its binary
  (`release/ferra-3.2.0-linux-x86_64`, SHA-256
  `d10b99b92f45e2b4cec12842b5a8354eb8c2014303d71143975334b63735d4ee`),
  then v3.3.0 at `c935a3d` with its binary
  (`release/ferra-3.3.0-linux-x86_64`, SHA-256
  `1e2b767ffd76c8b0f521cd91293a5c4466109ee746247e970e21127476af5e07`),
  then v3.4.0 at `cffcd47` with its binary
  (`release/ferra-3.4.0-linux-x86_64`, SHA-256
  `789e1ee7e0432061190da5bb14103be06ea67ce3fbc37c01f7d659db953959b8`),
  then v4.0.0 at the release-prep commit with the v4.0.0 binary
  below.
- **(b) Skip v3.2.0, v3.3.0 and v3.4.0, publish v4.0.0 directly.**
  This is what happened with v2.0.0 (skipped in favour of v2.1.0):
  tag v4.0.0 at the release-prep commit and release it with the
  v4.0.0 binary below. The v3.2.0, v3.3.0 and v3.4.0 features ship
  inside v4.0.0; only those three tags/releases never exist.
- **(c) Publish v3.4.0, then v4.0.0 (skip v3.2.0 and v3.3.0 only).**
  Tag v3.4.0 at `cffcd47` with its binary, then v4.0.0 at the
  release-prep commit.

Either way, push `main` first (step 2) — the push carries the
v3.2.0, v3.3.0, v3.4.0 and v4.0.0 commits together.

```sh
# 1. Make sure the working tree is clean and on the release commit
git status --short          # expect empty output
git log --oneline -1        # expect the v4.0.0 release-prep commit

# 2. Push the release-prep commit to GitHub
git push origin main

# 3a. Options (a)/(c) only — tag the earlier releases at their own commits first
git tag -a v3.2.0 -m "Ferra v3.2.0 — concurrency, complete: atomics, sleep/yield, scoped threads, try/select/unbounded channels, try_lock, futex Mutex; std::net ported to the Ferra compiler" 780b66b
git push origin v3.2.0
git tag -a v3.3.0 -m "Ferra v3.3.0 — verification & distribution: Intel macOS ferra_argc fix (B1), verification report, benchmark re-run; no language changes" c935a3d
git push origin v3.3.0
git tag -a v3.4.0 -m "Ferra v3.4.0 — packages that scale: registry + git dependencies, ferra publish, ferra clean, incremental builds, caching under ~/.ferra; [features] deferred to v4.x" cffcd47
git push origin v3.4.0

# 3b. Tag the release (annotated tag, pointing at the release commit)
git tag -a v4.0.0 -m "Ferra v4.0.0 — a more expressive language: async/await (thread-backed futures), dyn Trait trait objects, impl Trait returns, associated types/constants, default trait bodies, generic trait methods, Condvar"
git push origin v4.0.0

# 4. Create the GitHub release (tag v4.0.0, title "Ferra v4.0.0")
#    Release body: copy sections 1–3 of this file (everything above
#    this section). Attach the release binary and a SHA256SUMS file:
#    release/ferra-4.0.0-linux-x86_64
#    (or with gh:)
sha256sum release/ferra-4.0.0-linux-x86_64 > release/ferra-4.0.0-SHA256SUMS
gh release create v4.0.0 release/ferra-4.0.0-linux-x86_64 release/ferra-4.0.0-SHA256SUMS \
  --title "Ferra v4.0.0" \
  --notes-file docs/releases/RELEASE-v4.0.0.md
```

Or web UI: Releases → Draft a new release → tag `v4.0.0`, title
`Ferra v4.0.0`, paste sections 1–3 of this file as the body, upload
`release/ferra-4.0.0-linux-x86_64` and the SHA256SUMS file as assets.
Expected URL: https://github.com/datnp1003/ferra/releases/tag/v4.0.0

Notes:

- The release binary is **not** committed to the repo
  (`release/` is git-ignored); it is a release asset only. It lives
  at `workspace/work/ferra-lang/release/ferra-4.0.0-linux-x86_64`
  (5,306,344 bytes, SHA-256 in §3 above). **As with v3.1.0, a clone
  of the repo will not contain this binary** — download it from
  Luna's link (ask Luna for a fresh upload link) and place it in
  `release/` before running `gh release create`, or upload it
  through the web UI. **Use this new binary, not the v3.4.0 binary**
  (4,951,792 bytes, SHA-256 starting `789e1ee7…`).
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

> **Ferra v4.0.0 — ngôn ngữ biểu cảm hơn: async/await, dyn Trait, associated types, Condvar.**
>
> Bản major đầu tiên sau 3.x. Thêm `async fn` / `.await` với
> `std::future::block_on` (future chạy trên thread thật, dùng
> chung cơ chế thread v3.2 — chưa phải executor cooperative),
> trait object `dyn Trait` (vtable dispatch, có quy tắc
> object-safety), kiểu trả về `impl Trait`, associated type /
> hằng trong trait, default method body, generic trait method,
> và `std::sync::Condvar` (`wait` / `notify_one` /
> `notify_all`). Đã kiểm chứng đầy đủ: `cargo test` 518/518,
> LSP 60/60, e2e 106/106, tự biên dịch byte-identical,
> benchmark chạy lại (khởi động 1.32 ms). Lưu ý trung thực:
> ở gate echo server, async chậm hơn threaded khoảng 6% trung
> bình trên VM chia sẻ (xem §3) — chưa phải hồi quy của cơ chế
> future, nhưng con số này được ghi rõ để Dat quyết. Mã nguồn
> mở tại https://github.com/datnp1003/ferra — tải binary v4.0.0
> về chạy thử: `ferra run tests/fib.fer` → `55`.

### English

> **Ferra v4.0.0 — a more expressive language: async/await, dyn Trait, associated types, Condvar.**
>
> The first major version after 3.x. It adds `async fn` /
> `.await` with `std::future::block_on` (futures run on real
> threads, sharing the v3.2 thread machinery — not a cooperative
> executor yet), `dyn Trait` trait objects (vtable dispatch, with
> object-safety rules), `impl Trait` return types, associated
> types / constants in traits, default method bodies, generic
> trait methods, and `std::sync::Condvar` (`wait` / `notify_one`
> / `notify_all`). Fully verified: `cargo test` 518/518, LSP
> 60/60, e2e 106/106, self-compilation byte-identical, benchmark
> re-run (startup 1.32 ms). Honest note: on the echo-server gate
> async averages about 6% slower than threaded on the shared VM
> (see §3) — not a regression in the future machinery, but the
> number is recorded as measured for Dat to judge. Open source at
> https://github.com/datnp1003/ferra — grab the v4.0.0 binary and
> try it: `ferra run tests/fib.fer` → `55`.
