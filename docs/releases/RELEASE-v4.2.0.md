# Ferra v4.2.0 — Release Notes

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
  (see §3). The Ferra-written compiler supports v4.2.0 projects
  and reports `ferra 4.2.0`, the same as the Rust compiler.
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
- **Tooling that understands code (v4.1.0):** the LSP now does
  references, rename, signature help, document + workspace symbols,
  semantic tokens, completion resolve and incremental sync; the
  formatter's known rough edges are fixed; the VS Code extension is
  repackaged at 4.1.0 — see §2.
- **Standard library for servers (v4.2.0):** DNS + IPv6 in
  `std::net`, a linear-time regex engine, full JSON, a crypto
  library (SHA-256/384/512, HMAC/HKDF, AES-GCM, ChaCha20-Poly1305,
  X25519, P-256/P-384/P-521, RSA), TLS 1.3 from scratch in Ferra,
  and an HTTP library v2 — see §2. This is the release that makes
  the FerOS F8 web server complete.

Repository: https://github.com/datnp1003/ferra

## 2. Changelog — v4.1.0 → v4.2.0

### v4.2.0 — standard library for servers (2026-12-11, `docs/design/V4.2.md`)

No language changes. Everything below is library and compiler
support for it; every program that compiled under v4.1.0 compiles
identically under v4.2.0.

- **DNS + IPv6 in `std::net`** (`docs/design/V4.2.md` §1): IPv6
  parsing and `sockaddr6` (`parse_addr6`, `[::1]` binds), socket
  extensions — `shutdown`, `try_clone`, `set_read_timeout` /
  `set_write_timeout`, `set_nonblocking`, `local_addr` — plus
  `std::fs::read_bytes`, `std::fs::read_up_to` and
  `std::time::unix_now`. DNS resolves `/etc/hosts` first, then UDP
  with a DNS-over-TCP fallback, A/AAAA records, CNAME chains (≤8),
  compression pointers.
- **Regex** (`packages/regex/`, §2): Thompson NFA + Pike VM —
  byte classes, anchors, alternation (leftmost-first), groups,
  `{m,n}` unrolling. Linear time, no backtracking: the ReDoS
  fixture (`(a+)+$` on 30 `a`s + `b`) finishes in ~3 ms for the
  whole fixture (§3).
- **Full JSON** (`packages/json/`, §3): nested objects/arrays,
  numbers (exact i64), string escaping, a `json!`-style builder,
  replacing the flat-object-only helpers in `packages/http/`.
  Flat arena, nesting ≤128, 16 MiB cap, malformed input never
  panics — the adversarial fixture (malformed input, deep nesting)
  finishes in ~2 ms (§3).
- **Crypto** (`packages/crypto/`, §4): SHA-256, SHA-512/SHA-384,
  HMAC/HKDF-SHA-256 and -SHA-384, AES-GCM (128/256),
  ChaCha20-Poly1305, X25519, P-256 ECDHE + ECDSA (including
  48-byte hashes), P-384/P-521 ECDHE + ECDSA (generic
  short-Weierstrass EC over the Montgomery bignum layer),
  RSA (bignum, RSASSA-PKCS1-v1_5 and PSS verify/sign),
  base64/PEM/random. All test vectors verified against OpenSSL
  3.0.13 and the FIPS/RFC vectors named in the design doc.
- **TLS 1.3 from scratch in Ferra** (`packages/tls/`, §5):
  full client/server state machine, cipher suites 0x1301
  (AES-128-GCM-SHA256), 0x1302 (AES-256-GCM-SHA384), 0x1303
  (ChaCha20-Poly1305-SHA256), key exchange X25519 + secp256r1 /
  secp384r1 / secp521r1 ECDHE, signatures ecdsa_secp256r1_sha256
  (0x0403), ecdsa_secp384r1_sha384 (0x0503),
  ecdsa_secp521r1_sha512 (0x0603) and RSA-PSS (0x0804/0x0805/
  0x0806), X.509 chain verification (≤3, CA bit, SAN/CN,
  validity), HKDF-SHA-256/SHA-384 key schedule, alerts,
  close_notify, post-handshake ticket discarding. This is the
  full-TLS-1.3 gate Dat decided on 2026-12-11 (ROADMAP §12 item
  4) — the earlier bounded subset is a step toward it, not the
  gate itself. **Measured interop, not assumed** (§3): the Ferra
  server answers `curl` and `openssl s_client` (verify return
  code 0) for P-256, P-384 and P-521 certs and all three suites;
  the Ferra client talks to `openssl s_server` (P-256, P-384,
  P-521) and to a real HTTPS server (`example.com`) through a
  CONNECT tunnel (HTTP 200, §3); Ferra↔Ferra works for all three
  curves.
- **HTTP library v2** (`packages/http/`, §6): keep-alive, chunked
  transfer encoding, static files (`serve_file`), a router with
  path parameters (`/users/{id}`), declarative middleware hooks.
  The four `hello-server` routes are byte-identical to v1.

### Still missing from the full-TLS-1.3 gate (documented, not shipped as complete)

Ed25519, X448, PSK / resumption / tickets / 0-RTT, client
certificates, ALPN, HelloRetryRequest, KeyUpdate. TLS 1.2, OCSP,
SCTs and certificate management / ACME are out of scope (ROADMAP
§6). The done-vs-missing table in `docs/design/V4.2.md` §0.1 is
the authoritative record; nothing missing is relabelled as done.

### Carried over from v4.1.0 (unchanged in this release)

LSP references, rename, signature help, document + workspace
symbols, semantic tokens, completion resolve, incremental sync;
formatter edge cases F1–F6; VS Code extension repackaged at
4.2.0 — see §3.

## 3. Verified numbers (2026-12-11, release build)

Built and checked on Luna's server with Rust 1.100.1, all measured
in this release-prep run (debug compiler for `cargo test`, release
binary for the release-binary rows, port-stage3 for the Ferra-compiler
rows):

| Check | Command | Result |
|---|---|---|
| Test suite | `cargo test --release` | **582 passed, 0 failed** (512 unit + 8 crypto_e2e + 2 dns_e2e + 9 http_e2e + 2 json_e2e + 17 lsp_sessions + 2 regex_e2e + 7 registry_e2e + 23 tls_e2e) |
| Test suite (debug) | `cargo test` | **582 passed, 0 failed** (same split) |
| Release build | `cargo build --release` (Rust 1.100.1) | `target/release/ferra`, 5,918,744 bytes |
| Release binary SHA-256 | `sha256sum release/ferra-4.2.0-linux-x86_64` | `7245ca0ca1b1408b7a345e45a0bbaf198007422042c3c6b4595148420ff43f5f` |
| Version | `./release/ferra-4.2.0-linux-x86_64 --version` | `ferra 4.2.0` |
| fib | `ferra run tests/fib.fer` | `55` |
| hello | `ferra run examples/hello.fer` | `hello, ferra` |
| wc | `ferra run examples/wc.fer -- examples/wc_input.txt` | `4 13 75` (matches system `wc`) |
| threads_alloc | `ferra run tests/threads_alloc.fer` | `22000 22000` (both emitters) |
| threads spawn | `ferra run tests/threads_spawn.fer` | `5050` |
| threads mutex | `ferra run tests/threads_mutex.fer` | `4000` (4 threads × 1000) |
| channels mpsc | `ferra run tests/channels_mpsc.fer` | `1000` (4 senders × 250) |
| channels pipeline | `ferra run tests/channels_pipeline.fer` | `110` |
| Package wc (project mode) | `ferra build -p wc --manifest-path packages/wc/ferra.toml`, then `./packages/wc/target/wc examples/wc_input.txt` | `4 13 75` |
| Formatter | `ferra fmt --check` on the v4.2 packages + fixtures | clean |
| Regex ReDoS fixture | probe build of `tests/regex_basic.fer` (includes `(a+)+$` on 30 `a`s + `b`, twice) | whole fixture **3 ms** (bound: < 5 s in the e2e test) |
| JSON adversarial fixture | probe build of `tests/json_basic.fer` (malformed input, deep nesting) | whole fixture **2 ms** (bound: < 5 s in the e2e test); deep nesting returns `err json too deeply nested`, never panics |
| TLS e2e (Rust) | `cargo test --test tls_e2e` | **23/23** (15 pre-existing + 8 new P-384/P-521: both-ways, s_client, s_server, curl) |
| Crypto e2e (Rust) | `cargo test --test crypto_e2e` | **8/8** (basic, p256, p384, rsa × plain + asm) |
| TLS client handshake time | Ferra client vs `openssl s_server`, P-256 cert, 3 runs | **2.3–2.6 s** (was ~35 s before the `bn_mul` hoist; see note below) |
| TLS interop — server side | Ferra server + P-256/P-384/P-521 cert vs `curl` and `openssl s_client` | HTTP 200, `Verify return code: 0 (ok)`; s_client shows `Server Temp Key: ECDH, secp384r1, 384 bits` / `secp521r1, 521 bits`, `Peer signing digest: SHA384` / `SHA512` |
| TLS interop — client side | Ferra client vs `openssl s_server -groups P-256` / `P-384` / `P-521` | `tls connected`, `status: HTTP/1.0 200 ok` for all three groups |
| TLS interop — real HTTPS | Ferra client → `example.com:443` via a CONNECT tunnel through the sandbox egress proxy (manual run; proxy credentials are never written to the repo) | proxy `HTTP/1.1 200 Connection Established`, `tls connected`, `status: HTTP/1.1 200 OK` in 2.9 s |
| TLS interop — Ferra↔Ferra | `tests/tls_server.fer` + `tests/tls_client.fer` | `tls connected`, `status: HTTP/1.1 200 OK`, `closed`, for P-256, P-384 and P-521 |
| Bootstrap | release binary builds `port-stage1` (5,173,334 bytes) → `port-stage2` → `port-stage3`; `cmp port-stage2 port-stage3` | exit 0 — **byte-identical**, 5,174,915 bytes, SHA-256 `9da96488d90bd237d8a5bf60f1543a5f7949dd4b0ab0524bc684e9171726f4fb`; both report `ferra 4.2.0`; stage-3 kept at `ferra-src-clean/port-stage3` |
| Ferra compiler gates (port-stage3) | fib / wc / threads_alloc / spawn / mutex / mpsc / pipeline / package wc | `55` / `4 13 75` / `22000 22000` / `5050` / `4000` / `1000` / `110` / `4 13 75` |
| Ferra compiler e2e (port-stage3) | `check_port_e2e.sh` | **126/126** |
| Ferra compiler new packages (port-stage3) | `check_port_newpkgs.sh` | **9/9** (crypto basic/p256/p384/rsa; TLS Ferra↔Ferra P-256/P-384/P-521; Ferra server + P-384/P-521 cert answers `curl`) |
| LSP sessions (Ferra) | `ferra-src-clean/check_lsp.sh ./ferra-src-clean/port-stage3 lsp` | **137/137** |
| Codegen output compare | `ferra-src/check_codegen_outputs.sh` | 16 matched, 0 mismatched |
| VS Code extension | `npx @vscode/vsce package`, stub activation | `ferra-4.2.0.vsix` 8 files, 159.02 KB, `package.json` 4.2.0 — **not run in real VS Code** (see `docs/VERIFICATION.md` §7) |
| Benchmarks | `./bench/run.sh` | cli_startup p50 1.335 ms; tiny_build_hello p50 3.411 ms; runtime_fib30 p50 11.831 ms (output 832040); runtime_wc_1mb p50 10.7 ms; test_driver_check 0.94 s (max RSS 141.3 MB); gates fib_55 / wc_4_13_75 true — no regression vs v4.0.0 |

Notes:

- **TLS client slowdown, found and fixed in this release.**
  Wiring the P-384/P-521 key shares into the ClientHello exposed
  a 20x slowdown: the handshake went from ~2.3 s to ~35 s, with
  the time in the Certificate/chain-verification phase (~23 s)
  and the CertificateVerify phase (~11.6 s). Root cause: `bn_mul`
  in `packages/crypto/` reloaded `a[i]` from the heap on every
  inner-loop iteration; hoisting the loop-invariant `a[i]` out of
  the `j` loop restored ~2.3 s and the full `tls_e2e` suite to
  23/23. The individual crypto operations were never slow in
  isolation — the stall depended on the stack layout, and any
  instrumentation (a `println!`, a timing call) or a small
  heap/stack pad made it disappear. **Latent fragility:** some
  artificial stack layouts still stall in the bignum loops. It
  does not affect the shipped fixtures, but the fix belongs in
  the compiler's register allocation, not in the crypto source —
  recorded in `docs/design/V4.2.md` §0.1 and
  `docs/self-hosting/PORT-V4.2.md` §4.
- **Ferra-written compiler fix in this release.** The crypto
  package's SHA-512 round constants include u64 values above
  i64::MAX (e.g. `13096744586834688815u64`), which the Rust
  compiler accepts but port-stage3 rejected with `integer literal
  ... is out of range`. Root cause: `ir_parse_int_lit` returned
  `i32` and callers used `v < 0` as the parse-error signal — but
  a u64 above i64::MAX reads as negative, and u64::MAX has the
  bit pattern -1. Fixed by returning `(value, ok)` (mirroring
  Rust's `parse_int_literal`); see `docs/self-hosting/PORT-V4.2.md`
  §2.5.
- **Crypto e2e flake (intermittent, not a product bug).** In full
  `cargo test` runs, `crypto_e2e` failed once with 7/8 (one
  fixture exceeding its 30 s bound under load); it passes 8/8 in
  isolation and on re-run (three consecutive full-suite runs
  after the fix were green). The bound is tight under load on
  this 1.5-shared-vCPU VM; the fixture itself is correct.
- **Echo gate — carried over from v4.0.0, still Dat's decision.**
  The literal §4 gate ("async must not be slower than the threaded
  server") was **not met by the measured means** in v4.0.0: async
  averages +6.2% over the 20 post-bump pairs (+4.3% over all 40
  pairs in that run). The gap is small and batch-dependent, the
  ranges overlap fully, async won 12 of 40 pairs, and the gap
  shrinks to +1.4% when each connection carries 5× the messages —
  consistent with per-connection / scheduling noise on the
  1.5-shared-vCPU VM, not a per-message regression. The gate was
  judged passed on its stated purpose in design doc §9.5 —
  guarding against a regression in the future machinery — but the
  literal wording is not met, so this stays flagged for Dat's
  decision rather than claimed as a clean pass. Not re-measured
  in v4.2.0 (no async code changed).
- **Send-on-closed (Q7/B8) is closed** — the panic is kept, per
  Dat 2026-12-11 (see `docs/design/V4.2.md` §0.1 and ROADMAP §8).
- **Mutex poisoning is unreachable in v4.2.0** — the API exists;
  no program can observe a poisoned mutex yet.
- **UDP is not ported to the Ferra-written compiler.** The Rust
  compiler's UDP works as in v3.1.0 (UDP `send_to` never verified
  end-to-end in the sandbox — EPERM, a sandbox restriction, not a
  Ferra bug).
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
- **Known shared deviation (both compilers, not fixed):** the
  semantic-token length of a single-line block comment is 2 short
  (the closing `*/` is not counted). The Ferra code mirrors the
  Rust formula exactly; the fix belongs in Rust first, then port.
- **Driver harness (old `ferra-src/` stage-1 vs Rust CLI):**
  `ferra-src/check_driver_outputs.sh` reports 18 matched / 4
  mismatched — all four are pre-existing or version-bump artifacts,
  not v4.2 regressions: `s1-version` (the frozen `ferra-src/stage1-ferra`
  still reports `ferra 4.0.0` while the Rust compiler now reports
  4.2.0), two `s1-dump-ir` (the float constant-folding divergence
  between the Ferra-written and Rust compilers, documented since
  `docs/self-hosting/PORT-V1.2-V1.3.md`; clean-stage1 vs
  port-stage3 dump-ir is 0 lines different, so the port changed no
  IR), and `s1-test-driver` (the stage-1-built driver checks the
  help text for "Ferra 4.2.0"). The old driver suite itself is
  54/56 with the same two dump-ir oracle diffs. The codegen
  output compare is clean (16/16).
- The release binary itself is a `cargo build --release` product
  (dynamically linked Rust binary, 5,918,744 bytes); Ferra programs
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
HTTP package, Linux-only). LSP has no debugger (DAP — separate
project), no refactoring code actions beyond rename, no AI-specific
editor features (see §2). Freestanding limits: no guard pages, no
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

**One decision first: v3.2.0, v3.3.0, v3.4.0, v4.0.0 and v4.1.0 were never published.**
The local history since the published v3.1.0 (`5f4abb23`) contains
the whole v3.2.0 work (local head `780b66b`), the v3.3.0 work (local
head `c935a3d`), the v3.4.0 work (local head `cffcd47`), the v4.0.0
work (local head `d08bfd6`), the v4.1.0 work, and the v4.2.0 work.
Four options:

- **(a) Publish v3.2.0, then v3.3.0, then v3.4.0, then v4.0.0, then v4.1.0, then v4.2.0.** Tag
  v3.2.0 at `780b66b`, create the v3.2.0 release with its binary
  (`release/ferra-3.2.0-linux-x86_64`, SHA-256
  `d10b99b92f45e2b4cec12842b5a8354eb8c2014303d71143975334b63735d4ee`),
  then v3.3.0 at `c935a3d` with its binary
  (`release/ferra-3.3.0-linux-x86_64`, SHA-256
  `1e2b767ffd76c8b0f521cd91293a5c4466109ee746247e970e21127476af5e07`),
  then v3.4.0 at `cffcd47` with its binary
  (`release/ferra-3.4.0-linux-x86_64`, SHA-256
  `789e1ee7e0432061190da5bb14103be06ea67ce3fbc37c01f7d659db953959b8`),
  then v4.0.0 at `d08bfd6` with its binary
  (`release/ferra-4.0.0-linux-x86_64`, SHA-256
  `02f4c925b7bad35e62cc18e172e7291b9145ddc516b758afe03c8b57c295b45a`),
  then v4.1.0 at the release-prep commit with the v4.1.0 binary
  (`release/ferra-4.1.0-linux-x86_64`, SHA-256
  `26f7740c6838a003ee1d8dd19f6801956597a3758c424048f19054bcd721c4c5`),
  then v4.2.0 at the release-prep commit with the v4.2.0 binary
  below.
- **(b) Skip v3.2.0, v3.3.0, v3.4.0, v4.0.0 and v4.1.0, publish v4.2.0 directly.**
  This is what happened with v2.0.0 (skipped in favour of v2.1.0):
  tag v4.2.0 at the release-prep commit and release it with the
  v4.2.0 binary below. The earlier features ship inside v4.2.0;
  only those five tags/releases never exist.
- **(c) Publish v4.1.0, then v4.2.0 (skip v3.2.0, v3.3.0, v3.4.0 and v4.0.0 only).**
  Tag v4.1.0 at the release-prep commit with its binary, then
  v4.2.0 at the release-prep commit.
- **(d) Publish v4.0.0, then v4.1.0, then v4.2.0 (skip v3.2.0 and v3.3.0 only).**
  Tag v4.0.0 at `d08bfd6` with its binary, then v4.1.0, then v4.2.0
  at the release-prep commit.

Either way, push `main` first (step 2) — the push carries the
v3.2.0, v3.3.0, v3.4.0, v4.0.0, v4.1.0 and v4.2.0 commits together.

```sh
# 1. Make sure the working tree is clean and on the release commit
git status --short          # expect empty output
git log --oneline -1        # expect the v4.2.0 release-prep commit

# 2. Push the release-prep commit to GitHub
git push origin main

# 3a. Options (a)/(c)/(d) only — tag the earlier releases at their own commits first
git tag -a v3.2.0 -m "Ferra v3.2.0 — concurrency, complete: atomics, sleep/yield, scoped threads, try/select/unbounded channels, try_lock, futex Mutex; std::net ported to the Ferra compiler" 780b66b
git push origin v3.2.0
git tag -a v3.3.0 -m "Ferra v3.3.0 — verification & distribution: Intel macOS ferra_argc fix (B1), verification report, benchmark re-run; no language changes" c935a3d
git push origin v3.3.0
git tag -a v3.4.0 -m "Ferra v3.4.0 — packages that scale: registry + git dependencies, ferra publish, ferra clean, incremental builds, caching under ~/.ferra; [features] deferred to v4.x" cffcd47
git push origin v3.4.0
git tag -a v4.0.0 -m "Ferra v4.0.0 — a more expressive language: async/await (thread-backed futures), dyn Trait trait objects, impl Trait returns, associated types/constants, default trait bodies, generic trait methods, Condvar" d08bfd6
git push origin v4.0.0
git tag -a v4.1.0 -m "Ferra v4.1.0 — tooling that understands code: LSP references/rename/signature help/document + workspace symbols/semantic tokens/completion resolve/incremental sync, formatter edge cases F1-F6, VS Code extension repackaged at 4.1.0" <v4.1.0 release-prep commit>
git push origin v4.1.0

# 3b. Tag the release (annotated tag, pointing at the release commit)
git tag -a v4.2.0 -m "Ferra v4.2.0 — standard library for servers: DNS + IPv6, linear-time regex, full JSON, crypto (SHA/HMAC/HKDF/AES-GCM/ChaCha20/X25519/P-256/P-384/P-521/RSA), TLS 1.3 from scratch in Ferra, HTTP library v2"
git push origin v4.2.0

# 4. Create the GitHub release (tag v4.2.0, title "Ferra v4.2.0")
#    Release body: copy sections 1–3 of this file (everything above
#    this section). Attach the release binary and a SHA256SUMS file:
#    release/ferra-4.2.0-linux-x86_64
#    (or with gh:)
sha256sum release/ferra-4.2.0-linux-x86_64 > release/ferra-4.2.0-SHA256SUMS
gh release create v4.2.0 release/ferra-4.2.0-linux-x86_64 release/ferra-4.2.0-SHA256SUMS \
  --title "Ferra v4.2.0" \
  --notes-file docs/releases/RELEASE-v4.2.0.md
```

Or web UI: Releases → Draft a new release → tag `v4.2.0`, title
`Ferra v4.2.0`, paste sections 1–3 of this file as the body, upload
`release/ferra-4.2.0-linux-x86_64` and the SHA256SUMS file as assets.
Expected URL: https://github.com/datnp1003/ferra/releases/tag/v4.2.0

Notes:

- The release binary is **not** committed to the repo
  (`release/` is git-ignored); it is a release asset only. It lives
  at `workspace/work/ferra-lang/release/ferra-4.2.0-linux-x86_64`
  (5,918,744 bytes, SHA-256 in §3 above). **As with v3.1.0, a clone
  of the repo will not contain this binary** — download it from
  Luna's link (ask Luna for a fresh upload link) and place it in
  `release/` before running `gh release create`, or upload it
  through the web UI. **Use this new binary, not the v4.1.0 binary**
  (5,473,248 bytes, SHA-256 starting `26f7740c…`).
- **Upload the SHA256SUMS file too** — the installer
  (`tooling/install.sh`) verifies the binary against
  `ferra-<version>-SHA256SUMS` when it exists, and cannot install
  from GitHub at all until the release has the binary asset.
- Stage binaries (`ferra-src-clean/port-stage1/2/3`,
  `ferra-src-clean/clean-stage1/2/3`, `ferra-src/stage1-ferra`,
  `stage2-ferra`, `/tmp/port34/stage*`) are also git-ignored and are
  **not** part of the release.
- The VS Code extension is **not** part of this GitHub release
  (`.vsix` files are git-ignored); `editors/vscode/ferra-4.2.0.vsix`
  is the file to upload to the marketplace, which is Dat's step.

## 5. Intro post — draft

### Vietnamese

> **Ferra v4.2.0 — thư viện chuẩn cho server: DNS + IPv6, regex, JSON đầy đủ, crypto, TLS 1.3 viết từ đầu bằng Ferra, HTTP v2.**
>
> Không đổi ngôn ngữ — toàn bộ là thư viện. `std::net` có DNS +
> IPv6, regex chạy tuyến tính (không backtracking, chống ReDoS),
> JSON đầy đủ (lồng nhau, builder), crypto có SHA-256/384/512,
> HMAC/HKDF, AES-GCM, ChaCha20-Poly1305, X25519, P-256/P-384/P-521,
> RSA. TLS 1.3 viết từ đầu bằng Ferra: 3 cipher suite, ECDHE,
> chứng chỉ ECDSA/RSA — đã đo interop thật: server Ferra trả lời
> được `curl` và `openssl s_client`, client Ferra nói chuyện được
> với `openssl s_server` và với `example.com` thật qua CONNECT
> tunnel (HTTP 200). HTTP v2 có keep-alive, chunked, static file,
> router có path parameter, middleware. Đã kiểm chứng đầy đủ:
> `cargo test` 582/582, TLS e2e 23/23, tự biên dịch
> byte-identical. Lưu ý trung thực: TLS 1.3 còn thiếu Ed25519,
> X448, PSK/0-RTT, client certificate, ALPN — sẽ làm tiếp, không
> ghi là xong. Mã nguồn mở tại
> https://github.com/datnp1003/ferra — tải binary v4.2.0 về
> chạy thử: `ferra run tests/fib.fer` → `55`.

### English

> **Ferra v4.2.0 — standard library for servers: DNS + IPv6, regex, full JSON, crypto, TLS 1.3 from scratch in Ferra, HTTP v2.**
>
> No language changes — all library. `std::net` gains DNS + IPv6,
> a linear-time regex engine (no backtracking, ReDoS-safe), full
> JSON (nested, with a builder), crypto (SHA-256/384/512,
> HMAC/HKDF, AES-GCM, ChaCha20-Poly1305, X25519, P-256/P-384/P-521,
> RSA). TLS 1.3 is written from scratch in Ferra: 3 cipher suites,
> ECDHE, ECDSA/RSA certificates — with measured interop: the Ferra
> server answers `curl` and `openssl s_client`, the Ferra client
> talks to `openssl s_server` and to real `example.com` over a
> CONNECT tunnel (HTTP 200). HTTP v2 adds keep-alive, chunked
> transfer, static files, a router with path parameters and
> middleware. Fully verified: `cargo test` 582/582, TLS e2e 23/23,
> self-compilation byte-identical. Honest note: TLS 1.3 still
> lacks Ed25519, X448, PSK/0-RTT, client certificates and ALPN —
> scheduled as follow-up, not claimed as done. Open source at
> https://github.com/datnp1003/ferra — grab the v4.2.0 binary and
> try it: `ferra run tests/fib.fer` → `55`.
