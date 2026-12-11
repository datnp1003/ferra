# Ferra v3.2.0 — Release Notes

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
  (see §3). The Ferra-written compiler now supports v3.2.0 projects
  and reports `ferra 3.2.0`, the same as the Rust compiler.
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

Repository: https://github.com/datnp1003/ferra

## 2. Changelog — v3.1.0 → v3.2.0

### v3.2.0 — concurrency, complete (2026-12-10, `docs/design/V3.2.md`, `docs/SPEC.md` v3.2)

- **Atomics** (`std::sync::atomic`): `AtomicBool` / `AtomicI32` /
  `AtomicUsize` (`AtomicUsize` holds an `i64`; there is no `usize`
  type), with `new` / `load` / `store` / `compare_exchange -> bool`.
  Sequential consistency only; no `fetch_add`, no weaker orderings,
  no generic `Atomic<T>`. Atomics are `Copy`, `Send` and `Sync`.
  Works on all x86-64 targets (Linux, Windows, macOS); not supported
  on macOS ARM64 yet (compile error).
- **`std::thread::sleep(ms: i32)` / `yield_now()`:** `sleep` is
  at-least-ms (`ms <= 0` returns at once), backed by `nanosleep` on
  Linux/macOS x86-64 and `Sleep` on Windows; `yield_now` is
  `sched_yield` / `Sleep(0)`. Not supported on macOS ARM64 yet.
- **Scoped threads** (`std::thread::scope(f, &x)` / `(&mut x)`):
  spawns the thread and joins it inside the call, so the thread
  function may borrow from the parent scope — the borrow checker
  proves the parent outlives the join. The thread function takes
  exactly one borrowed argument (`&A` / `&mut A`, single-slot `A`)
  and must not return a borrowed value. An owned argument, an
  owned-param function, a borrowed return, or a borrow that dies
  before the join are compile errors (exact messages in
  docs/design/V3.2.md §3.4; 8 negative tests under both compilers).
- **Channel upgrades:** `tx.try_send(v) -> bool` (false = full; the
  value is not consumed at runtime, but the checker conservatively
  treats it as moved), `rx.try_recv() -> Option<T>` (`None` = empty
  OR closed-and-drained — the ambiguity is documented, not hidden),
  `std::sync::mpsc::select(rx1, rx2) -> (i32, Option<T>)` (exactly 2
  receivers, same `T`, borrowed; first wins on a tie or on close),
  `std::sync::mpsc::unbounded_channel() -> (Sender<T>, Receiver<T>)`
  (linked-list queue, one allocation per message node). The bounded
  channel stays the default with its exact semantics.
- **`Mutex` upgrades:** `m.try_lock() -> Option<MutexGuard<T>>`
  (`None` if contended or poisoned) and `m.is_poisoned() -> bool`.
  Poisoning rule: `lock()` on a poisoned mutex panics (`mutex is
  poisoned`, exit 101). **Honest limitation: in v3.2 no path can
  poison a mutex**, because any panic exits the whole process (no
  unwinding) — the word, the checks, and the API exist, but the
  state is currently unreachable. Do not write a test that expects
  to observe poisoning.
- **Futex Mutex on Linux:** `Mutex::lock` no longer spins. The lock
  word is a 3-state futex lock (free / locked / locked-with-waiter);
  a thread blocked on a contended mutex consumes **~0 CPU
  (measured: 0 ms over ~1006 ms wall, both emitters, output 4000)**.
  Windows (SRWLOCK) and macOS (pthread_mutex) behaviour is
  unchanged.
- **Not in v3.2.0:** `async`/`await`, `Condvar`, thread pools,
  `fetch_add`, weaker atomic orderings, multi-thread scopes,
  `select` over 3+ receivers or with timeouts, any change to
  bounded-channel semantics / the `spawn` API / the panic policy.
- **Send-on-closed (Q7/B8) — still open, Dat decides:** `send` /
  `try_send` on a closed channel still panic (`send on closed
  channel`, exit 101). The two options are (a) keep the panic and
  document it as final, or (b) return `Result<(), T>` (a breaking
  change). Whichever Dat chooses lands as its own change after
  v3.2.0; it does not block this release.

### v3.2.0 — ported to the Ferra-written compiler (2026-12-10, `docs/self-hosting/PORT-V3.2.md`)

- The Ferra-written compiler (`ferra-src-clean/`) now implements all
  of v3.2.0 (Linux x86-64 direct-ELF path only — it has no
  `--emit-asm` and no macOS/Windows/ARM64 targets). Re-bootstrapped:
  port-stage2 vs port-stage3 byte-identical (4,231,583 bytes), both
  `ferra 3.2.0`. All 11 v3.2 fixtures produce byte-identical stdout
  under the Rust compiler and port-stage3; the 8 scoped-thread
  negatives produce the same error text under both.
- **B2 closed, subsumed by B4:** the `write_all` slice-box leak (Rust
  fix `b47d5f7`) had no Ferra site — the Ferra compiler had no
  `std::net` lowering at all — so the Ferra `write_all` lowering
  was written with the fix built in from day one (whole-`&Vec<u8>`
  borrows read `(data, len)` straight from the Vec; any fresh slice
  box is dropped after the call).
- **B4 closed (TCP minimum):** `std::net` is ported to the
  Ferra-written compiler — `TcpListener::bind` / `accept`,
  `TcpStream::connect` / `read_up_to` / `write_all` /
  `write_all_str`, `String::from_utf8`, socket drop-closes. The
  smoke test `tests/net_http_smoke.fer` runs under port-stage3
  (`ok` × 3); `http_parse` / `http_json` fixtures are
  byte-identical under port-stage3. **Remains:** UDP
  (`UdpSocket::bind`, `send_to`, `recv_from`) is not ported.
- **Bugs fixed in the port** (all with regression coverage):
  `loader_remap` never remapped `let (a, b)` names, so tuple
  destructuring broke in any package with a dependency (pre-existing
  since the v2.0 package manager); `tc_check_block_stmts` never
  returned `Never` for a block ending in `return;` (pre-existing
  gap, mirrors Rust DOGFOOD item 7); two method-dispatch guards
  that left `try_*`/net arms dead code; three net runtime issues
  (`movzbq` indexed loads into the wrong register, wrong
  hand-computed "localhost" immediates, a missing socket-drop arm
  that segfaulted on the first socket drop after a `read_up_to`).
  Details in `docs/self-hosting/PORT-V3.2.md` §§3–6.
- **Left Rust-only by design:** the macOS/Windows/ARM64 emitters
  (the Ferra compiler emits Linux x86-64 only), `--emit-asm`.

### Carried over from v3.1.0 (unchanged in this release)

- Freestanding mode, raw pointers, inline asm, `volatile`, OS-free
  runtime, `std::net` + HTTP library + example server, macOS ARM64
  (structurally), package manager, LSP + formatter, VS Code
  extension — see `docs/releases/RELEASE-v3.1.0.md`.

## 3. Verified numbers (2026-12-10, release build)

Built and checked on Luna's server with Rust 1.100.1, all measured
in this release-prep run (debug compiler for `cargo test`, release
binary for the release-binary rows, port-stage3 for the Ferra-compiler
rows):

| Check | Command | Result |
|---|---|---|
| Test suite | `cargo test` | **474 passed, 0 failed** (458 unit + 7 http_e2e + 9 lsp_sessions) |
| Release build | `cargo build --release` (Rust 1.100.1) | `target/release/ferra`, 4,769,112 bytes |
| Release binary SHA-256 | `sha256sum release/ferra-3.2.0-linux-x86_64` | `d10b99b92f45e2b4cec12842b5a8354eb8c2014303d71143975334b63735d4ee` |
| Version | `./release/ferra-3.2.0-linux-x86_64 --version` | `ferra 3.2.0` |
| fib | `ferra run tests/fib.fer` | `55` |
| hello | `ferra run examples/hello.fer` | `hello, ferra` |
| wc | `ferra run examples/wc.fer -- examples/wc_input.txt` | `4 13 75` (matches system `wc`) |
| traits | `ferra run tests/traits.fer` | `21, (3, 4), 42, (6, 8), 42, (2, 4), HELLO, 2, 10` |
| floats | `ferra run tests/floats.fer` | `3.75`, `pi=3.14159`, `NaN`, `inf` (among others) |
| threads_alloc | `ferra run tests/threads_alloc.fer` | `22000 22000` (both emitters 10/10 in the e2e suite) |
| threads spawn | `ferra run tests/threads_spawn.fer` | `5050` |
| threads mutex | `ferra run tests/threads_mutex.fer` | `4000` (4 threads × 1000) |
| channels basic | `ferra run tests/channels_basic.fer` | `15` |
| channels mpsc | `ferra run tests/channels_mpsc.fer` | `1000` (4 senders × 250) |
| channels pipeline | `ferra run tests/channels_pipeline.fer` | `110` |
| v3.2 fixtures | `ferra run tests/{atomics_basic,atomics_threads,thread_sleep,channels_try,channels_unbounded,channels_unbounded_threads,channels_select,mutex_try_lock,scope_basic,scope_string,mutex_contended}.fer` | `43 1 0 99` / `1000` / `slept yielded` / `1 0 1 -1` / `1000` / `1000` / `1 42 0 -1` / `1 0 1 0` / `5 1 hello` / `10 4 42 42` / `4000` |
| Contended-mutex benchmark | holder sleeps 2000 ms, 4 waiters × 1000 increments (`tests/mutex_contended.fer`) | `4000`, **0 ms CPU over ~1006 ms wall** (both emitters + port-stage3) |
| Package wc (project mode) | `ferra build -p wc --manifest-path packages/wc/ferra.toml`, then `./packages/wc/target/wc examples/wc_input.txt` | `4 13 75` (byte-identical to `examples/wc.fer`) |
| ELF output | `file` on binaries built by the release binary | `ELF 64-bit LSB executable, x86-64, statically linked, no section header` |
| Formatter | `ferra fmt --check` on all v3.2 fixtures + `net_http_smoke` | clean |
| Bootstrap | release binary builds `port-stage1` (4,231,640 bytes, 0.86 s) → `port-stage2` (20.7 s) → `port-stage3` (20.6 s); `cmp port-stage2 port-stage3` | exit 0 — **byte-identical**, 4,231,583 bytes; both report `ferra 3.2.0`; stage-3 kept |
| Ferra compiler gates (port-stage3) | fib / wc / threads_alloc / spawn / mutex / mpsc / pipeline / package wc | `55` / `4 13 75` / `22000 22000` / `5050` / `4000` / `1000` / `110` / `4 13 75` |
| Ferra compiler v3.2 fixtures (port-stage3) | all 11 fixtures + 8 scope negatives | byte-identical stdout / same error text as the Rust compiler |
| net_http_smoke (port-stage3) | probe package with `packages/http` | `ok` × 3 |
| Ferra compiler drivers (port-stage3) | parser / borrowck / typecheck / ir / codegen / codegen-smoke / driver / manifest / resolve / loader-project / fmt / json / analysis / lexer / loader-expand | 33/33, 53/53, 63/63, 22 + 1 documented diff, 16/16 compare, 4/4, 94/94 + compare harness 22/22, 43/43, 26/26, 26/26, 228/228, 79/79, 31/31, 13/13, 47/47 |
| Ferra compiler e2e / LSP (port-stage3) | `check_port_e2e.sh`, `check_lsp.sh` | **59/59**, **60/60** |

Notes:

- **Send-on-closed (Q7/B8) is still open** — see §2. The panic is
  kept in v3.2.0; if Dat chooses `Result<(), T>` it lands as its
  own change after v3.2.0.
- **Mutex poisoning is unreachable in v3.2.0** — see §2. The API
  exists; no program can observe a poisoned mutex yet.
- **UDP is not ported to the Ferra-written compiler** — see §2.
  The Rust compiler's UDP works as in v3.1.0 (UDP `send_to` never
  verified end-to-end in the sandbox — EPERM, a sandbox
  restriction, not a Ferra bug).
- **Windows execution was not re-verified in this release-prep
  run** — `wine` is not installed in this session, so the `.exe`
  was verified structurally only. Execution under Wine 9.0 was
  verified during the Windows step on 2026-12-09; see
  `docs/design/WINDOWS-MACOS.md`. Real-Windows execution is still unverified.
- **macOS execution is unverified** (Intel and ARM64) — no macOS
  runner on the Linux build host. Run the Mach-O binaries on a
  real Mac and `codesign --verify` them (docs/design/WINDOWS-MACOS.md §7.5,
  §7.7). The macOS ARM64 channel wait/wake bug found in v2.1 is
  still open.
- **Open bugs carried over, not fixed in this release:** the
  Intel macOS `ferra_argc` bug (`.agents/plan.md` — points into
  read-only `__const` instead of `__data`).
- The release binary itself is a `cargo build --release` product
  (dynamically linked Rust binary, 4,769,112 bytes); Ferra programs
  it builds are static ELF executables, as the ELF row above shows.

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
this file. The v3.1.0 code is already pushed to GitHub `main`
(`5f4abb23`); this release-prep commit only adds the v3.2.0 work
(version bump, `docs/releases/RELEASE-v3.2.0.md`,
`docs/self-hosting/PORT-V3.2.md`, plan update), so push it first
(step 2) — or create the tag from the already-pushed `5f4abb23` head
if the release-prep commit is not pushed yet (but then the tag
would not contain the v3.2.0 version bump — push first).

```sh
# 1. Make sure the working tree is clean and on the release commit
git status --short          # expect empty output
git log --oneline -1        # expect the v3.2.0 release-prep commit

# 2. Push the release-prep commit to GitHub
git push origin main

# 3. Tag the release (annotated tag, pointing at the release commit)
git tag -a v3.2.0 -m "Ferra v3.2.0 — concurrency, complete: atomics, sleep/yield, scoped threads, try/select/unbounded channels, try_lock, futex Mutex; std::net ported to the Ferra compiler"
git push origin v3.2.0

# 4. Create the GitHub release (tag v3.2.0, title "Ferra v3.2.0")
#    Release body: copy sections 1–3 of this file (everything above
#    this section). Attach the release binary and a SHA256SUMS file:
#    release/ferra-3.2.0-linux-x86_64
#    (or with gh:)
sha256sum release/ferra-3.2.0-linux-x86_64 > release/ferra-3.2.0-SHA256SUMS
gh release create v3.2.0 release/ferra-3.2.0-linux-x86_64 release/ferra-3.2.0-SHA256SUMS \
  --title "Ferra v3.2.0" \
  --notes-file docs/releases/RELEASE-v3.2.0.md
```

Or web UI: Releases → Draft a new release → tag `v3.2.0`, title
`Ferra v3.2.0`, paste sections 1–3 of this file as the body, upload
`release/ferra-3.2.0-linux-x86_64` and the SHA256SUMS file as assets.
Expected URL: https://github.com/datnp1003/ferra/releases/tag/v3.2.0

Notes:

- The release binary is **not** committed to the repo
  (`release/` is git-ignored); it is a release asset only. It lives
  at `workspace/work/ferra-lang/release/ferra-3.2.0-linux-x86_64`
  (4,769,112 bytes, SHA-256 in §3 above). **As with v3.1.0, a clone
  of the repo will not contain this binary** — download it from
  Luna's link (ask Luna for a fresh upload link) and place it in
  `release/` before running `gh release create`, or upload it
  through the web UI. **Use this new binary, not the v3.1.0 binary**
  (4,548,616 bytes, SHA-256 starting `8468905a…`).
- **Upload the SHA256SUMS file too** — the installer
  (`tooling/install.sh`) verifies the binary against
  `ferra-<version>-SHA256SUMS` when it exists, and cannot install
  from GitHub at all until the release has the binary asset.
- Stage binaries (`ferra-src-clean/port-stage1/2/3`,
  `ferra-src-clean/clean-stage1/2/3`, `ferra-src/stage1-ferra`,
  `stage2-ferra`) are also git-ignored and are **not** part of the
  release.

## 5. Intro post — draft

### Vietnamese

> **Ferra v3.2.0 — concurrency hoàn chỉnh: atomics, sleep/yield, scoped thread, channel try/select/unbounded, try_lock, Mutex futex.**
>
> Ngôn ngữ lập trình biên dịch thẳng ra mã máy, nhanh như C, an
> toàn như Rust: không VM, không GC, không LLVM. Giờ thread Ferra
> ngủ được thật (`std::thread::sleep`), mượn dữ liệu từ thread cha
> mà compiler vẫn chứng minh được an toàn (`std::thread::scope`),
> channel thì `try_send`/`try_recv` không block, `select` chờ 2
> receiver, unbounded channel cho logging/fan-out — và Mutex hết
> spin: thread chờ lock giờ tiêu tốn ~0% CPU (đo được, không phải
> đoán). Atomics `AtomicBool`/`AtomicI32`/`AtomicUsize` với
> `compare_exchange` cho lock-free code.
>
> Cùng lúc đó: `std::net` đã chạy được trên compiler viết bằng
> Ferra — smoke test HTTP `ok` × 3, compiler tự biên dịch chính
> nó stage-2 với stage-3 byte-identical. Mã nguồn mở tại
> https://github.com/datnp1003/ferra — tải binary v3.2.0 về chạy
> thử: `ferra run tests/fib.fer` → `55`. (Lưu ý: `send` trên
> channel đã đóng vẫn panic — Dat chưa quyết giữ panic hay đổi
> sang `Result`; UDP trên compiler Ferra vẫn chưa xong.)

### English

> **Ferra v3.2.0 — concurrency, complete: atomics, sleep/yield, scoped threads, channel try/select/unbounded, try_lock, futex Mutex.**
>
> A programming language that compiles straight to machine code —
> fast like C, safe like Rust: no VM, no GC, no LLVM. Ferra threads
> can now really sleep (`std::thread::sleep`), borrow from the
> parent scope with the compiler proving it safe
> (`std::thread::scope`), channels offer non-blocking
> `try_send`/`try_recv`, `select` over two receivers, and unbounded
> channels for logging and fan-out — and the Mutex stopped spinning:
> a thread blocked on a contended mutex consumes ~0% CPU (measured,
> not assumed). Atomics `AtomicBool`/`AtomicI32`/`AtomicUsize` with
> `compare_exchange` cover lock-free code.
>
> Alongside it: `std::net` now runs on the Ferra-written compiler —
> the HTTP smoke test passes `ok` × 3, and the compiler compiling
> itself stays stage-2 vs stage-3 byte-identical. Open source at
> https://github.com/datnp1003/ferra — grab the v3.2.0 binary and
> try it: `ferra run tests/fib.fer` → `55`. (Note: `send` on a
> closed channel still panics — Dat has not decided yet whether to
> keep the panic or return a `Result`; UDP on the Ferra compiler is
> still outstanding.)
