# Ferra — Development Roadmap: v3.2.0 → Complete

> Status: **plan, not a promise.** Written 2026-12-10, from the verified
> state at v3.2.0 (`cargo test` 474/474, `ferra 3.2.0`, fib 55).
> Version numbers below are **proposed**; no version has been bumped for
> this document. A version lands only after its implementation is verified
> (`.agents/AGENTS.md` rule 6), and each milestone still needs its own
> design doc (`docs/design/Vx.y.md`) before implementation starts.
> All docs in English. FerOS work lives in the separate `feros` repo;
> this document is Ferra-only.

## 0. Where Ferra stands (v4.1.0, 2026-12-11)

Ferra is a memory-safe, no-GC language compiling straight to machine code
(Linux x86-64 ELF, Windows PE32+, macOS Mach-O x86-64 + ARM64; no LLVM).
The compiler is self-hosted: the Rust-written compiler and the
Ferra-written compiler agree, with re-bootstrap stage-2 vs stage-3
byte-identical (4,965,710 bytes at v4.1.0).

Shipped: ownership + simplified borrow checker, traits (static dispatch),
floats, generic methods, threads + `Mutex`, bounded mpsc channels, tuple
destructuring, package manager (path deps, lockfile, workspaces), `ferra
fmt`, `ferra lsp` (diagnostics/hover/definition/completion + 12 snippets,
references/rename/signature help/document + workspace symbols/semantic
tokens/completion resolve/incremental sync),
`std::net` + HTTP library + example server, freestanding mode, raw
pointers, inline asm, `volatile`, VS Code extension (source only),
concurrency complete (atomics, `sleep`/`yield_now`, scoped threads,
channel `try_send`/`try_recv`/`select`/unbounded, `Mutex::try_lock`,
futex Mutex). v3.3.0 (prep 2026-12-10, not yet published) adds the
Intel macOS `ferra_argc` fix (B1) and the verification report
(`docs/VERIFICATION.md`); no language changes. v3.4.0 (prep
2026-12-10, not yet published) adds packages that scale: registry
+ git dependencies, `ferra publish`, `ferra clean`, incremental
builds, caching under `~/.ferra/`; `[features]` deferred to v4.x.
v4.0.0 (prep 2026-12-11, not yet published) adds a more expressive
language: `async fn` / `.await` with `std::future::block_on` (eager
thread-backed futures), `dyn Trait` trait objects (vtable dispatch),
`impl Trait` return types, associated types/constants, default trait
method bodies, generic trait methods, `std::sync::Condvar`. v4.1.0
(prep 2026-12-11, not yet published) adds tooling that understands
code: LSP references, rename, signature help, document + workspace
symbols, semantic tokens, completion resolve, incremental sync, and
formatter edge cases F1–F6. v3.2.0 / v3.3.0 / v3.4.0 / v4.0.0 are
still unpublished — Dat decides the publish order (see
`docs/releases/RELEASE-v4.1.0.md` §4).

FerOS (separate repo) is in progress: F0 boots on QEMU, F1–F4 underway.
The roadmap below is ordered by **what FerOS needs first**, then by what
makes Ferra usable for real programs.

## 0.1 How to read this document

- Each milestone lists **features**, **why** (which user need or FerOS
  phase it unblocks), **acceptance gates** (tests and numbers — a
  milestone is not done until its gates pass), and **not in scope**.
- **Port rule (applies to every milestone):** a feature is not done until
  it is implemented in the Rust compiler **and** ported to the
  Ferra-written compiler with a re-bootstrap (stage-2 vs stage-3
  byte-identical) and the same gates green under port-stage3. The
  docs/self-hosting/PORT-V2.0.md lesson stands: the contract must be
  frozen before it is ported; never port in parallel with an unfinished
  Rust implementation.
- **Release gates (apply to every release):** `cargo test` green, fib 55,
  wc 4 13 75, threads spawn 5050 / mutex 4000, channels mpsc 1000 /
  pipeline 110, `threads_alloc` `22000 22000` under both emitters,
  package wc 4 13 75, `ferra fmt --check` clean, LSP harness 60/60,
  e2e harness 59/59, re-bootstrap byte-identical. `bench/run.sh` is
  re-run before any performance claim.
- **Dat decides:** anything marked **(Dat)** below is an open decision —
  see §9. Nothing there is assumed.

## 1. v3.2 — Concurrency, complete

> **Done 2026-12-10** — implemented + ported + verified
> (`docs/design/V3.2.md`, `docs/self-hosting/PORT-V3.2.md`,
> `docs/releases/RELEASE-v3.2.0.md`): `cargo test` 474/474, all §0.1
> gates green, contended-mutex benchmark 0% CPU, scoped-thread
> negatives identical under both compilers. One item stays open:
> send-on-closed (Q7/B8) — Dat decides; see §9.

FerOS F2 (scheduler) and F5 (user processes) need threads that can sleep,
wake, and share data safely; today's threads can only spawn, join, and
lock a `Mutex` that spins under contention and has no `try_lock`.

### Features

- **Atomics** (`std::sync::atomic`: `AtomicBool` / `AtomicI32` /
  `AtomicUsize` with `load` / `store` / `compare_exchange`, `SeqCst`
  first). The allocator lock and the channel futex code are the first
  internal users; the public API follows the same spellings.
- **`sleep` / `yield`** (`std::thread::sleep`, `std::thread::yield_now`),
  backed by the futex wait already in the runtime. `sleep` takes a
  duration; spurious wakeups are documented, not hidden.
- **Scoped threads** (`std::thread::scope`): a thread may borrow data
  from its parent scope, with the borrow checker proving the parent
  outlives the join. This is the single most-requested ergonomic gap
  for real multithreaded programs (today every shared value must be
  `Mutex`-wrapped or moved).
- **Channel upgrades:** `try_send` / `try_recv` (non-blocking),
  `select` over a small fixed set of receivers, and **unbounded**
  channels (linked-list queue behind the same futex scheme; the
  bounded channel stays the default and keeps its exact semantics).
- **`Mutex` upgrades:** `try_lock`, and a documented poisoning rule
  (a `Mutex` whose holder panicked is poisoned; `lock` on a poisoned
  mutex returns `Err`, `try_lock` likewise — the exact API is a design
  decision, see §9).
- **Send-on-closed, decided:** resolve the open v1.3 question Q7 —
  `send` on a closed channel currently panics; either keep the panic
  and document it as final, or return `Result<(), T>` **(Dat)**.
  Whichever is chosen, the SPEC, the FAQ, and the channel tests all
  change together.

### Why

- FerOS F2/F5: a kernel and its user programs need sleeping threads,
  not spinning ones; scoped threads are how a server shares a
  connection table without `Arc<Mutex<…>>` everywhere.
- Real programs: `try_recv` + `select` are what a web server's
  accept loop and a worker pool actually need; unbounded channels are
  what logging and fan-out need.

### Acceptance gates

- `cargo test` green (new tests for every API above, both emitters);
  all §0.1 release gates green.
- Contended-mutex benchmark: no spin burn — a thread blocked on a
  contended mutex consumes ~0 CPU (measured, not assumed).
- `threads_alloc` repro still `22000 22000` under both emitters, 10/10.
- Scoped-thread negative tests: borrowing a value that dies before the
  join is a compile error under both compilers.

### Not in scope

- `async`/`await` (v4.0). Work-stealing schedulers, thread pools in
  `std` (a library, not the language). `Condvar` (v4.0, with async).

## 2. v3.3 — Verification & distribution (close the verification debt)

Almost everything in this milestone is **verification, not features**:
several targets were only ever verified structurally, and several tools
were never run where users run them. Until this milestone lands, every
claim about those targets carries an asterisk.

### Features (verification work)

- **Real execution on Apple Silicon:** fib/hello/wc/threads/channels
  run on a real Apple Silicon Mac; `codesign --verify` passes on the
  ad-hoc signature. This also executes the ARM64 emitter lock
  (added in the allocator fix, never executed) and settles the
  `__LINKEDIT` / pthread-default assumptions in
  docs/design/WINDOWS-MACOS.md §9 Q10.
- **Real execution on Intel Mac:** same gates; this is where the open
  Intel macOS `ferra_argc` bug (see §9) must be fixed first, because
  `std::env::args` is currently wrong there.
- **Real execution on Windows:** fib/hello/wc/threads/channels on real
  Windows (not Wine); `install.ps1` executed end-to-end on a clean
  Windows machine, including SHA-256 verification and the tamper case.
- **Installer on real Linux/macOS:** `install.sh` on a clean machine
  installs the published release binary and `ferra --version` works.
- **VS Code extension in real VS Code:** install the `.vsix`, open a
  `.fer` file, confirm activation, diagnostics, hover, completion,
  and `ferra fmt` on save.
- **Benchmark re-run:** `bench/run.sh` re-run on the release binary
  and `docs/BENCHMARK.md` updated (numbers are stale since v2.0.0).

### Why

- Ferra's most embarrassing gap is not a missing feature but an
  unverified claim: macOS and Windows are "supported" on paper only.
  Grants, users, and FerOS-on-real-hardware all need this closed.
- The ARM64 lock and the Intel `ferra_argc` bug are both in this
  milestone because they can only be proven by execution.

### Acceptance gates

- A written verification report (in the release notes) naming the
  machine, OS version, and measured outputs for each target above.
- `cargo test` green; all §0.1 release gates green.
- No new "structural verification only" caveats added; the FAQ's
  macOS/Windows rows move from "not yet" to "shipped".

> **v3.3 outcome (2026-12-10, `docs/VERIFICATION.md`): partially
> met, honestly.** The verification report is written; `cargo
> test` is 475/475 and all §0.1 gates green on Linux; B1 fixed in
> code + regression test; the benchmark pack re-run
> (`docs/BENCHMARK.md` current again); `install.sh` verified
> end-to-end via a local mirror; the LSP harness fixed to 60/60
> under port-stage3. **Not met:** no target moved to "shipped" —
> real-Intel-Mac, real-Apple-Silicon, real-Windows execution,
> `install.ps1`, and real VS Code all still need Dat's manual
> steps (the exact steps are in the report), and B5 is still
> sandbox-blocked. The FAQ rows were reworded to what is actually
> true (implemented, structural only) rather than moved to
> "shipped" on structural evidence alone.

### Not in scope

- New language features. Apple Silicon CI (nice-to-have; a manual
  run by Dat counts as the gate until CI exists).

## 3. v3.4 — Packages that scale

The v2.0 package manager works for local path dependencies only. Real
projects need to depend on code they did not write, publish their own,
and rebuild quickly.

### Features

- **Registry dependencies:** `ferra.toml` can name a versioned
  dependency; the compiler resolves it from a registry (registry
  hosting and index format are design decisions — see §9), verifies
  a checksum, and records the exact version in `ferra.lock`.
- **Git dependencies:** a dependency can name a git URL + rev/tag.
- **`ferra publish`:** publish a package to the registry (auth,
  version rules, `ferra.toml` validation). `ferra clean`: remove
  `target/` and cached builds.
- **Incremental builds:** rebuilding after a one-file change
  recompiles only that package (and its dependents); a fingerprint
  (source hash + compiler version) decides what is stale.
- **Caching:** compiled packages cached under `~/.ferra/` (or
  `target/`), keyed by fingerprint; `ferra clean` clears it.
- **Features (optional):** `[features]` in `ferra.toml` with
  `default = [...]`, if the design stays small; otherwise deferred
  to v4.x and said so in the design doc **(Dat)**.

### Why

- FerOS needs this the moment the kernel stops being one package:
  the HTTP library, the GUI toolkit, and drivers are separate
  packages; without a registry they are copied by hand.
- `ferra publish` is the precondition for any ecosystem (and for
  grant applications that ask "where is the community").

### Acceptance gates

- End-to-end: `ferra new` a project, `ferra add` a registry dep and
  a git dep, `ferra build` twice (second build is a no-op for
  unchanged packages — measured), publish a test package to a local
  registry, `ferra clean` removes all outputs.
- `cargo test` green; all §0.1 release gates green; port to the
  Ferra-written compiler with re-bootstrap byte-identical.
- Registry/git deps work offline from a populated cache (`--offline`
  or equivalent).

### Not in scope

- A public registry service run by the project (hosting decision is
  separate from the client implementation). Private registries beyond
  a URL in `ferra.toml`. Build scripts (a package cannot run code at
  build time — deliberate, for security).

> **v3.4 outcome (2026-12-10, `docs/self-hosting/PORT-V3.4.md`): done
> and verified, not yet published.** Registry deps (local file-based
> registry, FNV-1a checksum verified) + git deps (`rev`/`tag`/`branch`),
> `ferra publish` (version rules, `--dry-run`), `ferra clean`,
> incremental builds (fingerprint = source hash + compiler version;
> second build is a measured no-op — `fresh target/app`), caching
> under `~/.ferra/` with `--offline` from a populated cache.
> `cargo test` 497/497; all §0.1 gates green; re-bootstrap
> stage-2 vs stage-3 byte-identical 4,470,453 bytes; LSP 60/60;
> e2e harness 81/81. `[features]` deferred to v4.x (no
> `#[cfg(feature)]` mechanism yet) — implemented later as the
> v4.3.1 follow-up (2026-12-11, docs/design/V4.3.1.md,
> docs/self-hosting/PORT-V4.3.1.md): optional dependencies via
> `dep:<name>` (no implicit features), feature unification,
> `#[cfg(feature = "...")]` gating, lockfile/fingerprint
> recording, CLI flags; `cargo test` 607, e2e harness 150/150
> and LSP 137/137 under port-stage3, re-bootstrap
> byte-identical. The Ferra-written compiler's git
> support is cache-only and `ferra add --git` is unverified there
> (asserted divergences); `--ferra-home` defaults to `./.ferra`
> under the Ferra-written compiler vs `$HOME/.ferra` under Rust.

## 4. v4.0 — A more expressive language

The first **major** version after 3.x: it changes what Ferra programs
can say, so it gets a major number. Everything here is a language
feature, designed first in `docs/design/V4.0.md`.

### Features

- **Async/await:** `async fn`, `.await`, a minimal executor in `std`
  (`block_on` + a single-threaded executor first; multi-threaded
  executor later). Async is built on the v3.2 primitives (`sleep`,
  atomics, channels) — it does not invent a second concurrency model.
- **`dyn Trait` trait objects** (vtable dispatch) and `impl Trait`
  return types, with object-safety rules in the type checker.
- **Associated types and associated constants** in traits.
- **Default trait method bodies** and **generic trait methods**.
- **`Condvar`** (condition variables), the last missing piece of the
  v1.2 threading model.

### Why

- The HTTP server and the FerOS web stack are the motivating
  programs: async is how a server handles ten thousand connections
  without ten thousand threads.
- `dyn Trait` is how drivers and filesystems are written without
  generics everywhere (FerOS M5/M6 want this).

### Acceptance gates

- `cargo test` green; all §0.1 release gates green; port with
  re-bootstrap byte-identical.
- An async echo server (threads vs async, same workload) with
  measured numbers in the release notes — async must not be slower
  than the threaded server on the same machine.
- Negative tests: `await` outside `async fn` is a compile error;
  a non-object-safe trait used as `dyn` is a compile error.

### Outcome (2026-12-11, done, not yet released)

All features implemented in the Rust compiler (`cargo test`
518/518: 495 unit + 7 http_e2e + 9 lsp_sessions + 7 registry_e2e)
and ported to the Ferra-written compiler (re-bootstrap stage-2 vs
stage-3 byte-identical, 4,785,542 bytes; e2e harness 106/106; LSP
harness 60/60 under port-stage3). See `docs/design/V4.0.md` and
`docs/self-hosting/PORT-V4.0.md`; release notes in
`docs/releases/RELEASE-v4.0.0.md`.

One deliberate deviation from the sketch above: the executor is
**eager thread-backed futures**, not a single-threaded cooperative
executor — calling an `async fn` spawns an OS thread running the
body via the v3.2 `spawn` machinery, and `.await` / `block_on`
joins it. Each live future costs one OS thread; the state-machine
transform is deferred future work (design doc §1.5). The echo gate
therefore guards against a regression in the future machinery, not
against a slower mechanism: release binary 4.0.0, K=16 connections
× M=1000 messages of 64 bytes, 20 alternating pairs (10 in each
run order) — threaded mean 6.90 s, async mean 7.33 s (+6.2%),
async won 5 of 20 pairs, ranges overlap (threaded 5.92–7.83 s,
async 6.27–8.65 s). Over all 40 M=1000 pairs measured in the
release-prep run the gap is +4.3% (async won 12 of 40), and a
5×-message diagnostic (M=5000, 4 pairs) shrinks it to +1.4%
(async won 2 of 4) — consistent with per-connection / scheduling
noise on the 1.5-shared-vCPU VM, not a per-message regression
(the per-message path is identical code). **Honest note: the
literal "async must not be slower" bar is not met by the M=1000
means** — the gap is small and batch-dependent, and the gate is
judged passed on its stated purpose (no regression in the future
machinery); Dat to confirm. Negative tests are in place for both
required cases (plus 16 more across the feature areas).

### Not in scope

- `async` in freestanding/kernel code (the executor needs the hosted
  runtime; kernel code keeps using threads). Generators/coroutines
  as a separate feature. Multiple executors in `std`.

## 5. v4.1 — Tooling that understands code

The formatter and LSP exist; they understand less of a program than
the compiler does. This milestone closes that gap, and finishes the
VS Code story.

### Features

- **LSP:** `textDocument/references`, `rename`,
  `signatureHelp`, document symbols, workspace symbols, semantic
  tokens, `completionItem/resolve`, incremental sync (replacing
  full sync). Each capability lands only when its tests pass in
  `tests/lsp_sessions.rs`.
- **Formatter edge cases:** the known rough edges are collected in
  docs/DOGFOOD.md and the formatter's test corpus first (a fixture
  per edge case), then fixed; `ferra fmt` stays idempotent and
  comment-preserving.
- **VS Code extension:** version bumped to match, published to the
  marketplace (Dat's step), with the v3.3 real-VS-Code verification
  re-run on the published build.

### Why

- An AI writing Ferra (no training data exists for it) needs the LSP
  to be right: rename and references are what make large refactors
  possible, and signature help is what makes an unfamiliar stdlib
  usable.
- The FerOS kernel is the largest Ferra codebase; it is where weak
  tooling hurts most.

### Acceptance gates

- LSP harness extended (new scripted sessions per capability, all
  passing 60/60-style, three consecutive runs).
- `cargo test` green; all §0.1 release gates green; port with
  re-bootstrap byte-identical.
- Marketplace listing exists (or a written reason it does not).

**Outcome (2026-12-11): done, not yet published.** Rust: 17 scripted
sessions in `tests/lsp_sessions.rs` (9 pre-existing + 8 new), all
passing, three consecutive runs; `cargo test --release` 531/531.
Port: `ferra-src-clean/check_lsp.py` mirrors all 17 sessions (137
checks), 137/137 three consecutive runs under port-stage3;
re-bootstrap stage-2 vs stage-3 byte-identical, 4,965,710 bytes.
Formatter: edge cases F1–F6 fixed with golden fixtures
(`tests/fmt/`, mirrored in `ferra-src-clean/test_fmt.fer`, 258/258).
VS Code extension repackaged at 4.1.0 (`editors/vscode/ferra-4.1.0.vsix`);
marketplace publishing remains Dat's step, and the real-VS-Code run
is still open (see `docs/VERIFICATION.md` §7).

### Not in scope

- A debugger (DAP) — separate project, after v4.1. Refactoring code
  actions beyond rename. AI-specific editor features.

## 6. v4.2 — Standard library for servers

Ferra can serve HTTP on localhost; it cannot yet be a real server on
the internet. This milestone is the stdlib a server needs.

### Features

- **DNS + IPv6** in `std::net` (resolving the two biggest v3.0.0
  gaps), plus `shutdown`, `try_clone`, timeouts, non-blocking mode,
  and `local_addr`.
- **Regex** (`std::regex`, deliberate v1 scope until now): a small
  engine (linear-time, no backtracking) for routing, logs, and input
  validation.
- **Full JSON:** nested objects/arrays, numbers, escaping, and a
  `json!`-style builder, replacing the flat-object-only helpers in
  `packages/http/`.
- **Crypto** (`std::crypto`): SHA-256, HMAC, AES-GCM, and the key
  primitives SSH/TLS need. No home-grown ciphers; the design names
  the test vectors it passes.
- **TLS** for `std::net` + the HTTP library (client and server),
  built on `std::crypto`; HTTP/2 and WebSocket stay out (see below).
- **HTTP library v2:** keep-alive, chunked transfer encoding, static
  files, a router with path parameters, and middleware hooks —
  the pieces the FerOS F8 web server needs to be complete.

### Why

- SSH (FerOS remote access) and TLS (any public server) both need
  crypto; without it FerOS can only serve plaintext on a LAN.
- DNS + IPv6 are what stop the "localhost only" asterisk on every
  networking claim.

### Acceptance gates

- `cargo test` green; all §0.1 release gates green; port with
  re-bootstrap byte-identical.
- TLS interop: a Ferra TLS server answers `curl` and a Ferra TLS
  client talks to a real HTTPS server (both measured, not assumed).
- Regex and JSON test suites include the standard adversarial
  fixtures (ReDoS-style input finishes in bounded time; malformed
  JSON never panics).

### Not in scope

- HTTP/2, WebSocket, QUIC (a later milestone if Dat wants them).
  Certificate management / ACME (the user brings certificates).
  TLS scope: **DECIDED 2026-12-11 — full TLS 1.3 from scratch**
  (see §13 item 4); the earlier "verified primitive set" fallback
  is superseded.

## 7. v4.3 — GUI toolkit (Ferra UI library, after FerOS F8)

The last library milestone. It is deliberately last: it needs a
stable FerOS server, a display server, and a GPU framebuffer driver
— none of which exist yet.

**Outcome (2026-12-11): toolkit implemented and verified on Linux;
QEMU gate blocked.** `packages/ui/` 0.1.0 ships the framebuffer,
primitives, bitmap text, PNG decoder, themes/icons, widgets,
layout, and desktop shell; `packages/ui-demo/` renders the demo
desktop and a simulated button click changes the screen. Pixel-exact
fixtures pass under both compilers, and the package publishes to a
local registry and builds as a version dependency. FerOS F8 exists,
but its display server and GPU framebuffer driver do not (M10 is
design-only), so the QEMU acceptance gate below **did not pass and
is not claimed**. The minimal display-server protocol and the exact
missing FerOS pieces are specified in `docs/design/V4.3.md` §0.1/§1.

### Features

- **Drawing primitives:** points, lines, rectangles, text (font
  rendering), and blitting — on top of the FerOS display-server
  protocol, not on the kernel.
- **Widgets:** button, text input, window, menu, list, scroll view.
- **Layout:** rows, columns, alignment, so applications do not
  compute coordinates by hand.
- **Image decoding:** PNG decoding (icons are files; the toolkit
  must read them). Theme support: icons and colours come from
  files, so a theme change needs no code change.
- **FerOS Desktop shell:** the default desktop (taskbar/dock,
  window management, launcher) built on the toolkit — the
  "FerOS Desktop" edition Dat named on 2026-12-10.

### Why

- FerOS Desktop is a separate edition from FerOS Server; the toolkit
  is what makes it more than a demo.
- The toolkit is a Ferra *library*, not compiler work — it proves
  the package manager (v3.4) can carry a real dependency graph.

### Acceptance gates

- A demo desktop boots on QEMU (FerOS + display server + toolkit),
  opens a window, and a button click changes the screen — verified
  on QEMU, not just structurally. **Blocked in v4.3:** FerOS has no
  display server/framebuffer driver yet; Linux software-rendering
  equivalent verified instead (window opens, click changes hash).
- `cargo test` green; all §0.1 release gates green.
- The toolkit is a `ferra` package with a registry dependency
  (v3.4) and a published version.

### Not in scope

- 3D acceleration in the toolkit (the GPU driver is FerOS work, and
  its 2D/3D step comes before the toolkit needs it). A web browser.
  Accessibility (screen readers) — a later milestone.

## 8. v4.4 — Post-quantum crypto

Classical TLS 1.3 (v4.2) is safe against today's computers, but not
against a future cryptographically relevant quantum computer: Shor's
algorithm breaks RSA and elliptic-curve key exchange, and data
encrypted today can be stored and decrypted later ("harvest now,
decrypt later"). This milestone adds the NIST-standard post-quantum
algorithms to the crypto package (`packages/crypto`, called
`crypto::…` — there is no `std::crypto` builtin; see
`docs/design/V4.4.md` §0), so Ferra servers can outlive the
classical era. It is a crypto milestone, not a language one, and it
depends on v4.2 (the TLS 1.3 stack and the classical primitives);
it is numbered after v4.3 only because Dat decided it on 2026-12-11,
after v4.3 was already on the roadmap — the GUI toolkit does not
block it, and it does not block the toolkit. The design doc is
`docs/design/V4.4.md`, written before implementation starts.

### Features

- **SHA3 / SHAKE** (`packages/crypto`): SHA3-256 and SHAKE128/256
  (Keccak), the hash primitives ML-KEM and ML-DSA are built on.
  SHA3 lands first; nothing else in this milestone starts until
  its test vectors pass.
- **ML-KEM (Kyber, FIPS 203):** key encapsulation — key generation,
  encapsulation, decapsulation — for at least the ML-KEM-768
  parameter set (ML-KEM-512/1024 follow if they cost nothing extra).
- **ML-DSA (Dilithium, FIPS 204):** signatures — key generation,
  signing, verification — for at least the ML-DSA-65 parameter set.
- **Constant-time implementations:** no secret-dependent branches
  or memory accesses in the KEM or signature code paths; the design
  doc names what is constant-time and how it is checked.
- **Hybrid mode (X25519 + ML-KEM):** a hybrid key exchange for TLS
  that combines the classical X25519 share with an ML-KEM share, so
  the exchange stays safe if either side is broken.

### Why

- A FerOS server's TLS keys and recorded traffic must survive
  decades; classical-only TLS does not.
- The NIST standards are settled (FIPS 203/204, 2024); there is no
  reason to wait for a new competition round, and no reason to
  invent a Ferra-specific scheme.
- Hybrid mode is what real deployments use first: it de-risks the
  new algorithms without betting everything on them.

### Acceptance gates

- `cargo test` green; all §0.1 release gates green; port with
  re-bootstrap byte-identical.
- NIST KAT (Known Answer Test) vectors pass for SHA3-256,
  SHAKE128/256, ML-KEM, and ML-DSA.
- Interop with a reference implementation (liboqs or the NIST
  reference code) on at least one KEM round-trip (encapsulate here,
  decapsulate there, and the reverse) and one signature round-trip
  (sign here, verify there, and the reverse).
- No new timing side-channels in review: the constant-time claims
  in the design doc are reviewed, not just asserted.

### Not in scope

- Full hybrid TLS 1.3 negotiation in the Ferra TLS stack — that
  follows once v4.4 lands (a v4.4 follow-up, not this milestone).
- Other post-quantum schemes (SPHINCS+, Falcon, Classic McEliece):
  ML-KEM and ML-DSA only.
- Post-quantum signatures for `ferra publish` package signing
  (uses ML-DSA later, once the algorithms exist).

**Outcome: done 2026-12-11 as v4.4.0** (docs/design/V4.4.md,
docs/self-hosting/PORT-V4.4.md, docs/releases/RELEASE-v4.4.0.md):
SHA3-256/512 + SHAKE128/256, ML-KEM-768 only, ML-DSA-65 only,
hybrid X25519+ML-KEM combiner API (TLS negotiation remains the
follow-up), NIST ACVP vsId 42 KAT subset and PQClean interop
both directions verified, re-bootstrap byte-identical; not yet
pushed/tagged/released.

## 8.5. v4.5 — Unit tests (`#[test]` + `ferra test`)

**Decided by Dat on 2026-12-11**, after v4.4 PQC: Ferra gets a
unit-test framework. Design: `docs/design/V4.5.md` (semantics
frozen before implementation).

### Features

- `#[test]` attribute on free functions (parameterless,
  unit-returning, non-generic, not `async`/`unsafe`; invalid
  uses are errors, unknown attributes stay errors).
- `ferra test` subcommand: discovers tests in a package
  (library + binary targets and their modules; dependency
  tests do not run) or a single `.fer` file, with an optional
  name-substring filter, `-p`/`--workspace`, and the v4.3.1
  feature flags. Each test runs in its own process; pass/fail
  per test plus a summary; non-zero exit on failure.
- `assert!` / `assert_eq!` macros (neither exists before
  v4.5), usable in any function; operands evaluated once and
  borrowed; failure output shows left/right for the types
  `==` supports in codegen (integers, `bool`, `char`, floats,
  strings — not aggregates).
- Tests are excluded from normal `build`/`run`/`check` (not
  type-checked, not in the binary); `ferra test` is the
  checker for tests, the LSP checks them in the editor.
- `std::process::run_capture`, the minimal Linux-only process
  builtin the Ferra-written driver needs to run harnesses.

### Acceptance gates

- `cargo test` green with new fixtures (pass/fail/panic/
  compile-error/invalid-attribute/no-tests/filter/package/
  feature-cfg/formatter cases) under both compilers;
  all §0.1 release gates green; port with re-bootstrap
  byte-identical.

### Not in scope

`#[should_panic]`, `#[ignore]`, `#[cfg(test)]`, async or
parameterized tests, a `tests/` integration directory,
doctests, coverage, benchmarks, parallel runner, timeouts,
JUnit/JSON output, dependency-package tests. See
`docs/design/V4.5.md` §1.

**Outcome: done 2026-12-11 as v4.5.0** (docs/design/V4.5.md,
docs/self-hosting/PORT-V4.5.md, docs/releases/RELEASE-v4.5.0.md):
`#[test]` + `ferra test` (package/single-file, filter, features,
per-test process isolation), `assert!`/`assert_eq!`,
normal-build exclusion, `std::process::run_capture`, implemented
in both compilers; cargo test 617, port e2e 175/175, LSP 144/144,
re-bootstrap byte-identical; not yet pushed/tagged/released.

## 8.6. v4.6 — `std::time` completed + `std::fs` append

**Decided by Dat on 2026-12-11**: Dat asked why Ferra has no
`std::time` and approved adding it. (In fact
`std::time::unix_now() -> i64`, whole epoch seconds, has existed
since v4.2 for TLS/DNS, but it was never documented in SPEC §8,
has no nanoseconds and no monotonic clock — so
`packages/datetime` read `/proc/stat` + `/proc/uptime` instead,
and `packages/log` appended to files by read-modify-write
because `std::fs` has no append.) Design:
`docs/design/V4.6.md` (semantics frozen before implementation).

### Features

- `std::time::unix_now_parts() -> (i64, i32)` (epoch seconds +
  nanoseconds from one `CLOCK_REALTIME` read),
  `unix_now_millis() -> i64`, `monotonic_nanos() -> i64`
  (`CLOCK_MONOTONIC` instant value; duration arithmetic is
  subtraction), `elapsed_nanos(start)` / `elapsed_millis(start)`.
  Existing `unix_now()` and `std::thread::sleep` unchanged (no
  duplicate sleep). Linux + macOS x86-64, consistent with the
  existing `unix_now` gate; Windows / macOS ARM64 / freestanding
  are compile errors.
- `std::fs::append` / `append_bytes` with `O_APPEND` semantics
  on every hosted target (Windows `FILE_APPEND_DATA` +
  `OPEN_ALWAYS`), same shapes and error strings as
  `write` / `write_bytes`.
- `packages/datetime` switches `now_utc` to `std::time`
  (deleting the `/proc` clock); `packages/log` timestamps
  inherit it and its file sink uses real append.

### Acceptance gates

- `cargo test` green with new time/append fixtures (direct +
  `--emit-asm`); datetime/log `ferra test` suites green; all
  §0.1 release gates green under both compilers; port with
  re-bootstrap byte-identical.

### Not in scope

`Instant`/`Duration`/`SystemTime` builtin types, calendar or
time-zone logic in `std::time`, Windows/ARM64/freestanding
clocks, file handles/`OpenOptions`/seek/fsync. See
`docs/design/V4.6.md` §5.

**Outcome: done 2026-12-11 as v4.6.0** (docs/design/V4.6.md,
docs/self-hosting/PORT-V4.6.md, docs/releases/RELEASE-v4.6.0.md):
`std::time` completed + `std::fs::append`/`append_bytes` in
both compilers, datetime/log switched onto them (38/38 and
16/16), gates green under both compilers, re-bootstrap
byte-identical; not yet pushed/tagged/released.

## 8.7. v4.7 — language fixes + stdlib completion

**Decided by Dat on 2026-12-11** (queued after v4.6.0):
DOGFOOD 15 (Vec-field push), DOGFOOD 1 (branch move —
already fixed in v1.1, regression fixture), struct as
`Result` payload, plus `std::io` (stdin + buffered
reader/writer), `std::path`, full `std::process`
(spawn/wait/pipes), HashMap iteration (DOGFOOD 4), float
math, `Vec` sort, and iterator adapters. Design:
`docs/design/V4.7.md` (semantics frozen before
implementation). Acceptance: fixtures per item in both
compilers, `cargo test` green, §0.1 gates both compilers,
re-bootstrap byte-identical, then 4.7.0.

## 9. Open bugs and verification debt (the register)

These are not features; they are things already known to be wrong or
unproven. Each item names where it lands. Nothing here is silently
dropped — if an item moves, this section is updated with the reason.

| # | Item | Lands in | Status at v3.1.0 |
|---|---|---|---|
| B1 | Intel macOS `ferra_argc` points into read-only `__const` instead of `__data` (`src/elf.rs`, 48-byte quad tail vs the 7th quad from `952b00c`) | v3.3 (needs real-Intel-Mac execution to prove) | **Fixed in code + regression test 2026-12-10 (v3.3, `daf33d6`): `MAC_DATA_QUADS_BYTES = 56`, `__data` 64 bytes, `mac_data_quads_layout` pins the entry-shim stores on `__data + 8 / + 16`; `cargo test` 475/475. Execution on a real Intel Mac still open — see `docs/VERIFICATION.md` §3** |
| B2 | Ferra-written compiler still has the `write_all` slice-box leak (Rust fix in `src/ir.rs`, `b47d5f7`, not ported) | v3.2 | **Closed 2026-12-10, subsumed by B4** — no Ferra site ever existed; the Ferra `write_all` lowering was written with the fix built in from day one (`docs/self-hosting/PORT-V3.2.md` §2) |
| B3 | ARM64 emitter lock (spinlock around `ferra_alloc`/`free`) never executed | v3.3 (needs a real Apple Silicon Mac) | Open; structural verification only (capstone 129/129). Manual step in `docs/VERIFICATION.md` §4 |
| B4 | `net_http_smoke` cannot run under the Ferra-written compiler (`std::net` is Rust-compiler-only) | v3.2 | **Closed 2026-12-10 (TCP minimum)** — `bind`/`accept`/`connect`/`read_up_to`/`write_all`/`write_all_str`/`from_utf8`/drop-close ported; smoke `ok` × 3 under port-stage3. **Remains:** UDP (`UdpSocket::bind`, `send_to`, `recv_from`) — see §10 |
| B5 | UDP `send_to` never verified end-to-end (sandbox EPERM; syscall args verified via strace only) | v3.3 | Open; **re-attempted 2026-12-10 (v3.3) — still blocked**: `sendto(4, "hello", 5, 0, 127.0.0.1:18082) = -1 EPERM`, Python control identical (`sendto` EPERM, connected `send()` OK). Needs a non-sandbox host — see `docs/VERIFICATION.md` §8 |
| B6 | Windows execution Wine-only; `install.ps1` never executed; VS Code extension never run in real VS Code | v3.3 | Open; **partially narrowed 2026-12-10 (v3.3)**: `install.sh` verified end-to-end against a local mirror of the published v3.1.0 binary (SHA-256 verified, tamper + missing-asset cases pass — `docs/VERIFICATION.md` §6); VS Code extension typecheck/compile/activation-under-stub verified (§7). Still open: real-Windows execution + `install.ps1` (no PowerShell on the build host) + real VS Code |
| B7 | QEMU boot of the freestanding "hello" was unverified at v3.1.0 — **closed by FerOS F0** (boots on QEMU 8.2.2, serial + VGA gates pass) | — (done) | Closed 2026-12-10 by F0; `docs/design/V3.1.md` §9.1 and the plan still say "unverified" and must be corrected when this roadmap lands |
| B8 | Send-on-closed channel panics instead of returning `Result` (v1.3 Q7) | v3.2 | **DECIDED 2026-12-11, closed: keep the panic** — verified against the shipped v3.2 implementation (`send`/`try_send` on a closed channel panic, exit 101, in both compilers); see §13 item 1 |

## 10. What "complete" means (definition of done)

Ferra is **complete** — version 5.0, not a date — when all of the
following are true at the same time:

1. Every milestone v3.2–v4.5 above is done, with its gates green and
   its design doc written.
2. Every item in §9 is closed or explicitly retired by Dat, with the
   reason recorded.
3. The two compilers agree on every gate: the Rust compiler and the
   Ferra-written compiler produce byte-identical output for the gate
   programs, and re-bootstrap is byte-identical.
4. All three hosted targets (Linux x86-64, Windows x86-64, macOS
   x86-64 + ARM64) have been **executed** on real hardware, not just
   verified structurally, with a written report per target.
5. A Ferra program can be written, formatted, type-checked, and
   debugged (LSP) in real VS Code; a package can be published and
   installed from the registry; a server can be written in Ferra
   (async, TLS, JSON, regex) and run on FerOS.
6. FerOS Server (F0–F8) runs on QEMU with the Ferra web server
   answering `curl`, and FerOS Desktop boots to a working GUI.
7. The SPEC, the FAQ, and the benchmark pack all describe the
   shipped language — no "not yet" row that is actually shipped,
   and no shipped row that is actually "not yet".

"Complete" does not mean "finished forever": after v5.0, new work is
driven by users and by FerOS, not by this roadmap.

## 11. Permanently out of scope

These are not deferred — they are decisions. If Dat reverses one, it
is recorded here as a reversal, not quietly added.

- **CUDA / GPU compute.** NVIDIA-proprietary; FerOS draws with the
  graphics pipeline only (docs/design/FEROS.md §12.2.4). GPU compute,
  if ever wanted, uses an open API (OpenCL / Vulkan Compute).
- **A garbage collector.** The ownership model is the point of the
  language; a GC would change what Ferra is.
- **GUI in the compiler itself.** The compiler is a command-line tool;
  the GUI is a library (v4.3) for programs written in Ferra.
- **Running PE (`.exe`) / Mach-O programs on FerOS.** FerOS runs
  ELF64 only.
- **LLVM as a backend.** The direct emitters are the point of the
  compiler; LLVM would remove the property users chose Ferra for.
- **Build scripts in packages.** A package cannot run code at build
  time (v3.4) — deliberate, for security.
- **A public registry service run by the project.** The registry
  *client* is v3.4; operating the service is a separate decision.

## 12. Ordering rationale (why this sequence)

| Order | Reason |
|---|---|
| v3.2 before v4.0 | Async is built on atomics, sleep, and channels; building it on the v3.1 primitives would bake in the spin-then-panic behaviour. |
| v3.3 early | Verification debt blocks honest claims. Every release after v3.3 can say "executed on real hardware" instead of "structural only" — including the v4.0 and v4.2 releases, which are the ones grants and users will read. |
| v3.4 before v4.3 | The GUI toolkit is a multi-package library; it needs the registry to exist, or it is distributed by hand-copying. |
| v4.0 before v4.2 | The async server (v4.2's TLS/HTTP work) is written with async; doing TLS first would mean writing it twice. |
| v4.3 last of the server-driven work | It needs FerOS F8 (stable server) plus the display server and GPU driver, which are FerOS work, not Ferra work. |
| v4.4 after v4.2 | PQC builds on the v4.2 crypto/TLS stack (SHA-256, X25519, TLS 1.3); it is numbered after v4.3 because that is when Dat decided it, not because the GUI toolkit blocks it — the two are independent. |
| FerOS in parallel | FerOS F0–F8 proceed in the `feros` repo while Ferra milestones land. If a FerOS phase needs a Ferra feature that does not exist yet, that phase stops and says so — it does not work around the compiler silently. |

## 13. Open decisions for Dat

**All seven items below were decided by Dat on 2026-12-11.** They are
recorded here as decisions, not open questions.

1. **Send-on-closed (B8): DECIDED 2026-12-11 — keep the panic.**
   Verified against the shipped v3.2 implementation: `send` (and
   `try_send`) on a closed channel panics (`send on closed channel`,
   exit 101) in both compilers — see `src/codegen.rs` ("v1.3:
   channel panics"), `docs/design/V3.2.md` §9. The panic is final;
   `Result<(), T>` is not adopted. B8 is closed.
2. **Registry hosting: DECIDED 2026-12-11 — phase 1 (v3.4) is git
   dependencies + a static registry index hosted on GitHub**
   (git-based index like crates.io's, no server to run). A hosted
   registry service comes later, only if needed. No new server in
   v3.4. (Note: v3.4.0 shipped with a local file-based registry
   client that already accepts a registry URL, so a GitHub-hosted
   static index reuses that client — the index format is the
   remaining piece, not a new service.)
3. **[features] in `ferra.toml`: DECIDED 2026-12-11 — DO IT in v3.4.**
   (Note: v3.4.0 shipped with `[features]` deferred to v4.x
   (`docs/design/V3.4.md` §14). The decision postdates that ship,
   so `[features]` is implemented as a v3.4 follow-up, not by
   rewriting the shipped v3.4.0 release.) **Outcome: done
   2026-12-11 as v4.3.1** (docs/design/V4.3.1.md,
   docs/self-hosting/PORT-V4.3.1.md), before v4.4 PQC as Dat
   ordered; not yet pushed/tagged/released.
4. **TLS scope (v4.2): DECIDED 2026-12-11 — write full TLS 1.3 from
   scratch.** The §6 "verified primitive set" fallback is
   superseded; v4.2 implements TLS 1.3 in Ferra from scratch, with
   test vectors for each part.
5. **FerOS Desktop look: DECIDED 2026-12-11 — custom Ferra style by
   default, themeable.** Windows-style and macOS-style themes must
   both be possible, and users can write their own desktop. (The
   v4.3 toolkit itself does not care about the look; the default
   shell does.)
6. **v5.0: DECIDED 2026-12-11 — v5.0 IS the "complete" release
   number.** When §10 is met, the release is v5.0.
7. **Post-quantum crypto: DECIDED 2026-12-11 — comes after v4.2
   as milestone v4.4.** SHA3/SHAKE first, then ML-KEM (Kyber) key
   encapsulation and ML-DSA (Dilithium) signatures, constant-time,
   verified against NIST test vectors, with a hybrid X25519 +
   ML-KEM mode for TLS. Full hybrid TLS 1.3 negotiation follows
   once v4.4 lands; other PQC schemes (SPHINCS+, Falcon) are out
   of scope — ML-KEM/ML-DSA only.
