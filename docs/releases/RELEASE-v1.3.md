# Ferra v1.3.0 — Release Notes

> **Status: ready to publish.** Everything in this file was verified on
> Luna's server on 2026-12-09 (Rust 1.100.1, `PATH` includes
> `$HOME/.cargo/bin`). Nothing in this file has been published yet —
> publishing is Dat's step (see §4). Do not edit `ferra-logo-final.png`;
> it is the official logo.
>
> **Why v1.3.0 and not v1.2.0:** the v1.2.0 release was prepared
> (`docs/releases/RELEASE-v1.2.md`) but never published, and `main` has since moved
> past it — v1.3 channels, the RAM optimisation, the Windows target,
> and two more real tools. This release is cut from the latest code
> and numbered **1.3.0**. The crate version is already `1.3.0`
> (bumped during the v1.3 implementation, verified here); `docs/SPEC.md`
> is v1.3 and `README.md` shows `ferra 1.3.0`. Dat may publish
> v1.2.0 first and then v1.3.0, or skip straight to v1.3.0.

## 1. What Ferra is

Ferra is a memory-safe programming language that compiles **straight to
x86-64 machine code** — a Linux ELF executable (and now a Windows PE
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
  and now bounded multi-producer channels (v1.3), with `Send`/`Sync`
  enforced by the compiler — no data races in safe code.

Repository: https://github.com/datnp1003/ferra

## 2. Changelog — v1.2 → v1.3

### v1.3 — channels (2026-12-09, `docs/design/V1.3.md`, `docs/SPEC.md` §8)

- **Bounded mpsc channels:** `std::sync::mpsc::channel(cap: i32) ->
  (Sender<T>, Receiver<T>)`. Capacity is fixed at creation and must
  be positive (`cap <= 0` panics, exit 101); a producer that outruns
  its consumer **blocks** in `send` instead of growing the queue —
  backpressure by construction, never an unbounded OOM.
- **API:** blocking `tx.send(v)` (moves `v` in), `rx.recv() ->
  Option<T>` (blocks while empty), `tx.clone()` for extra senders.
  `Sender` is Move + explicit `.clone()`; `Receiver` is Move, never
  cloned. Nested channels (the reply-channel idiom) work.
- **Close semantics:** `recv` drains queued values, then returns
  `None` once all senders are dropped; `send` after the receiver
  is dropped **panics** (`send on closed channel`, exit 101).
- **Safety:** only owned single-slot `Send` values cross a channel,
  checked reference → `Send` → single-slot, like v1.2 threads.
- **Runtime, no libc/pthread:** one heap box (`72 + 8*cap` bytes),
  two futex generation counters, in both emitters (direct ELF and
  `--emit-asm`).
- **Tuple destructuring, new in v1.3:** `let (a, b) = expr;`
  (supports `let mut`, whole-tuple annotation, trailing comma) —
  added because v1.2 could not move `Move` fields out of a tuple,
  which the channel API needs (`let (tx, rx) = channel(8);`).
- **Not in v1.3:** unbounded channels, `try_send` / `try_recv`,
  `select`, async/await, channels of borrowed or multi-slot values.

### RAM optimisation (2026-12-09, `docs/design/RAM-OPT.md`)

- **Slab/arena allocator** in both emitters: several small strings
  packed per 4 KiB page instead of one `mmap` per string, `ferra_free`
  a no-op for arena blocks, larger requests keep the freelist/`mmap`
  path. No parser interning was needed — the arena alone cleared
  the goal.
- Compiling the 1162-item test driver now peaks at **213 MB RSS**
  (was 2055 MB), **3.6 s** — the 1 GB aim is met with ~5× margin.
- Bootstrap still holds: clean-stage2 vs clean-stage3 byte-identical.

### Windows x86-64 target (2026-12-09, `docs/design/WINDOWS-MACOS.md`)

- **`--target windows-x86_64`:** Ferra now cross-compiles to a
  Windows **PE32+** console `.exe` (default output `<stem>.exe`)
  from the Linux build host — no Windows SDK, no MinGW, no Wine
  needed to *build*.
- **Runtime:** VirtualAlloc/VirtualFree arena, `CreateThread` +
  trampoline, `CreateFileA`/`ReadFile`/`WriteFile`/`CloseHandle`
  file IO, UTF-16 argv via `GetCommandLineW` +
  `CommandLineToArgvW` + `WideCharToMultiByte`, `ExitProcess`.
  Mutex and channels via SRWLOCK + CONDITION_VARIABLE. The
  internal Ferra-to-Ferra ABI stays System V; only OS calls use
  the Win64 convention. No language changes.
- **Verified under Wine 9.0** during the Windows step: fib = 55,
  hello, wc = 4 13 75, threads spawn = 5050, mutex = 4000,
  channels mpsc = 1000, pipeline = 110. Real-Windows execution
  was **not** verified (Wine only). macOS is **not** implemented
  (design sketched in `docs/design/WINDOWS-MACOS.md` §2.5 only).
- **Not in this target:** `--emit-asm` is not supported for
  Windows, `ferra run` cannot execute a Windows binary on a
  Linux host, console subsystem only, unsigned `.exe`.

### More real tools (dogfood, `docs/DOGFOOD.md` items 11–13)

- **`examples/srep.fer`** — fixed-string search & replace, stdout
  mode or `-i` in place with a replacement count, exit 0/2.
- **`examples/sortuniq.fer`** — stable byte-wise line sort with
  `-r`/`-u`/`-i`; default output byte-identical to system `sort`
  (C locale).
- Both build and run identically under all three compilers (Rust,
  clean-stage2, port-stage2). The dogfood notes record the three
  compilers being at different versions (clean-stage2 is still
  v1.0, so shared tools can only use the v1.0 subset).

### Project docs (`.agents/`, `docs/`)

- **`.agents/plan.md`** — living project plan: verified state, done /
  in progress / roadmap, known limits.
- **`.agents/AGENTS.md`** — rules for every agent working on Ferra
  (verify, don't fake; docs in English; logo untouched; push is
  separate from commit).
- **`.agents/SKILLS.md`** — reusable playbooks: release, version-work,
  bootstrap, dogfood, github-push.
- **`docs/INDEX.md`** — full doc map.

## 3. Verified numbers (2026-12-09, release build)

Built and checked on Luna's server with Rust 1.100.1, all measured
in this release-prep run:

| Check | Command | Result |
|---|---|---|
| Test suite | `cargo test` | **220 passed, 0 failed** |
| Release build | `cargo build --release` | `target/release/ferra`, 2,534,216 bytes, 38.16 s |
| Release binary SHA-256 | `sha256sum release/ferra-1.3.0-linux-x86_64` | `9c205beaba59a245d7eab735802bcee84f2e5664adc8881c76d3e4695f4d17c1` |
| Version | `./release/ferra-1.3.0-linux-x86_64 --version` | `ferra 1.3.0` |
| fib | `ferra run tests/fib.fer` | `55` |
| hello | `ferra run examples/hello.fer` | `hello, ferra` |
| wc | `ferra run examples/wc.fer -- examples/wc_input.txt` | `4 13 75` (matches system `wc`) |
| traits | `ferra run tests/traits.fer` | `21, (3, 4), 42, (6, 8), 42, (2, 4), HELLO, 2, 10` |
| floats | `ferra run tests/floats.fer` | `3.75`, `pi=3.14159`, `NaN`, `inf` |
| threads spawn | `ferra run tests/threads_spawn.fer` | `5050` |
| threads mutex | `ferra run tests/threads_mutex.fer` | `4000` (4 threads × 1000) |
| channels basic | `ferra run tests/channels_basic.fer` | `15` |
| channels mpsc | `ferra run tests/channels_mpsc.fer` | `1000` (4 senders × 250) |
| channels pipeline | `ferra run tests/channels_pipeline.fer` | `110` |
| RAM | clean-stage2 `check` of `ferra-src-clean/test_driver.fer` (1162 items) | **213.2 MB max RSS, 3.62 s** (was 2055 MB) |
| ELF output | `file` on binaries built by the release binary | `ELF 64-bit LSB executable, x86-64, statically linked, no section header` |
| Bootstrap | `cmp ferra-src-clean/clean-stage2 ferra-src-clean/clean-stage3` | exit 0 — **byte-identical**, 2,081,489 bytes each |
| Windows cross-compile | release binary builds `tests/fib.fer --target windows-x86_64` | **PE32+ executable (console) x86-64, 3 sections** |
| Dogfood tools | release binary runs `examples/srep.fer`, `examples/sortuniq.fer` | run correctly on their fixtures |

Notes:

- **Windows execution was not re-verified in this release-prep
  run** — `wine` is not installed in this session, so the `.exe`
  was verified structurally only (PE32+ headers, 3 sections).
  Execution under Wine 9.0 (fib = 55 and the full gate list) was
  verified during the Windows step on 2026-12-09; see
  `docs/design/WINDOWS-MACOS.md`. Real-Windows execution is still unverified.
- The Ferra-written compiler's driver still reports `ferra 1.2.0`
  while the Rust compiler reports `ferra 1.3.0` (version strings
  not yet synced; the `s1-version` harness check fails). This does
  not affect the release binary.
- The Ferra-written compiler does not yet support v1.2 threads or
  v1.3 channels (port deferred, same exclusion as v1.2 §5).

Known limits (all fail with a clear `error:` instead of
miscompiling): no raw pointers even in `unsafe`, no `dyn`, no
associated types/consts, no default trait bodies, no unbounded
channels / `try_send` / `try_recv` / `select`, no async, no
macOS, no package manager / LSP / formatter, no GUI / web /
networking. See `README.md` and `docs/SPEC.md` for the full lists.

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
tag must point at that commit. The release commit is already pushed
to GitHub `main` in the v1.3 + RAM + Windows push
(`f8cbc430c043ff2340fd1faf00e8d310ade16c9b`); this release-prep
commit only adds `docs/releases/RELEASE-v1.3.md`, so push it first (step 2).

```sh
# 1. Make sure the working tree is clean and on the release commit
git status --short          # expect empty output
git log --oneline -1        # expect the v1.3.0 release-prep commit

# 2. Push the release-prep commit to GitHub
git push origin main

# 3. Tag the release (annotated tag, pointing at the release commit)
git tag -a v1.3.0 -m "Ferra v1.3.0 — channels, RAM under 1 GB, Windows target"
git push origin v1.3.0

# 4. Create the GitHub release (tag v1.3.0, title "Ferra v1.3.0")
#    Release body: copy sections 1–3 of this file (everything above
#    this section). Attach the release binary:
#    release/ferra-1.3.0-linux-x86_64
#    (or with gh:)
gh release create v1.3.0 release/ferra-1.3.0-linux-x86_64 \
  --title "Ferra v1.3.0" \
  --notes-file docs/releases/RELEASE-v1.3.md
```

Or web UI: Releases → Draft a new release → tag `v1.3.0`, title
`Ferra v1.3.0`, paste sections 1–3 of this file as the body, upload
`release/ferra-1.3.0-linux-x86_64` as the asset.
Expected URL: https://github.com/datnp1003/ferra/releases/tag/v1.3.0

Notes:

- The release binary is **not** committed to the repo
  (`release/` is git-ignored); it is a release asset only. It lives
  at `workspace/work/ferra-lang/release/ferra-1.3.0-linux-x86_64`
  (2,534,216 bytes, SHA-256 in §3 above).
- The v1.2.0 release was prepared but never published. Dat can
  publish v1.2.0 first (see `docs/releases/RELEASE-v1.2.md`) and then v1.3.0, or
  skip straight to v1.3.0.
- Stage binaries (`ferra-src-clean/clean-stage1/2/3`,
  `ferra-src-clean/port-stage1/2/3`, `ferra-src/stage1-ferra`,
  `stage2-ferra`) are also git-ignored and are **not** part of the
  release — they are kept on Luna's server for re-verification.
- The logo PNG/ICO files are git-ignored (`*.png`, `*.ico`) and were
  **not** pushed to GitHub — upload `ferra-logo-final.png` manually
  if the release page should show it.
- After publishing, the next step is v2.0 (package manager +
  LSP/formatter), then libraries (GUI/web/network/game), then the
  long-term goal: freestanding mode so an OS can be written in Ferra.

## 5. Intro post — draft

### Vietnamese

> **Ferra v1.3.0 — ngôn ngữ lập trình biên dịch thẳng ra mã máy.**
>
> Nhanh như C, an toàn như Rust: không VM, không GC, không LLVM —
> code Ferra biên dịch thẳng thành file ELF chạy được ngay, và từ
> v1.3 còn biên dịch ra cả file `.exe` Windows. Có ownership với
> borrow checker, trait thật, float, đa luồng với `Mutex` mà không
> sợ data race, và giờ thêm channel có giới hạn để các luồng giao
> tiếp với nhau.
>
> Biên dịch file lớn giờ chỉ tốn 213 MB RAM thay vì 2 GB. Đặc biệt:
> compiler Ferra viết bằng chính Ferra, tự biên dịch chính nó —
> stage-2 với stage-3 byte-identical. Mã nguồn mở tại
> https://github.com/datnp1003/ferra — tải binary v1.3.0 về chạy thử:
> `ferra run tests/fib.fer` → `55`.

### English

> **Ferra v1.3.0 — a programming language that compiles straight to
> machine code.**
>
> Fast like C, safe like Rust: no VM, no GC, no LLVM — Ferra code
> compiles straight to a runnable ELF binary, and since v1.3 to a
> Windows `.exe` as well. Ownership with a borrow checker, real
> traits, floats, multithreading with `Mutex` and no data races,
> and now bounded channels so threads can talk to each other.
>
> Compiling large files now peaks at 213 MB RAM instead of 2 GB.
> Best of all: the Ferra compiler is written in Ferra itself and
> compiles itself — stage-2 and stage-3 are byte-identical. Open
> source at https://github.com/datnp1003/ferra — grab the v1.3.0
> binary and try it: `ferra run tests/fib.fer` → `55`.
