# Ferra — Verification Report (v3.3 milestone)

> Written 2026-12-10, from measurements made in this milestone run on
> Luna's server. Nothing in this report claims an execution that did
> not happen on the machine named next to it. Where a target could
> not be executed here, the exact manual step for Dat is given
> instead of a claim.

## 0. Where and what

- **Host:** Luna's server — Linux 7.0.0-56-generic x86_64, AMD EPYC 9D25
  126-Core Processor, 4 CPUs visible, 7,997 MB RAM (shared VM).
- **Toolchain:** Rust 1.100.1 (`$HOME/.cargo/bin` on `PATH`).
- **Tree:** local `master` at the commit that adds this report
  (v3.3 work: B1 fix `daf33d6`, harness/bench fixes `e9110d7`,
  this report). GitHub `main` is still at
  `0d512a7cb` — v3.2.0 has **not** been pushed, and nothing in this
  milestone was pushed either.
- **Binaries measured:** Rust compiler `target/release/ferra`
  (4,769,200 bytes, SHA-256
  `3f317e22355355def1675015652634571a7e606cd4f3490394bfbb341852cc67`,
  `ferra 3.2.0` — version strings still 3.2.0 at measurement time;
  the 3.3.0 bump, if Dat wants it, is a separate step after this
  report); Ferra-written compiler re-bootstrapped in `/tmp/port33`
  (stage-1 4,231,640 bytes → stage-2/stage-3 4,231,583 bytes,
  byte-identical, both `ferra 3.2.0`).
- **Post-bump re-verification:** after this report the tree was
  bumped to 3.3.0 (commit `080eb14`) and every gate re-run with
  the new version strings: `cargo test --release` 475/475,
  re-bootstrap byte-identical 4,231,583 bytes (stage-1 4,231,640;
  `/tmp/port33b`), LSP 60/60 + e2e 59/59 under port-stage3,
  release binary 4,769,120 bytes, SHA-256
  `1e2b767ffd76c8b0f521cd91293a5c4466109ee746247e970e21127476af5e07`,
  benchmark pack re-run (see `docs/BENCHMARK.md`). Full numbers
  in `docs/releases/RELEASE-v3.3.0.md`.

## 1. Per-target verdicts

| Target | Verdict in this milestone | Evidence |
|---|---|---|
| Linux x86-64 (ELF64) | **Executed, all gates green** | §2 |
| macOS x86-64 (Intel Mach-O) | **Structural only** — B1 fixed in code + test, execution still unverified | §3 |
| macOS ARM64 (Mach-O) | **Structural only** — B3 (lock never executed) still open | §4 |
| Windows x86-64 (PE32+) | **Structural only** — Wine is not installed on this host, so not even the Wine run could be repeated | §5 |
| Installer `tooling/install.sh` (Linux) | **Executed end-to-end against a local mirror** of the published v3.1.0 binary; tamper + missing-asset cases verified; the real-GitHub path fails clearly without a token (repo is private from this host) | §6 |
| Installer `tooling/install.ps1` (Windows) | **Not executed** — no PowerShell on this host; statically reviewed only | §6 |
| VS Code extension | **Partial checks only** (typecheck, compile, activation under a stub, grammar/snippets/vsix validity); **not run in real VS Code** | §7 |
| UDP `send_to` end-to-end (B5) | **Still blocked** — sandbox `EPERM`, confirmed again with strace + a Python control | §8 |

No FAQ macOS/Windows row moved to "shipped" in this milestone:
structural evidence alone does not ship a target
(`docs/ROADMAP.md` §2 gate). The FAQ rows were reworded only to
say what is actually true now (implemented, structural only).

## 2. Linux x86-64 — executed, all §0.1 release gates green

`cargo test --release`: **475 passed, 0 failed** (459 unit + 7
`http_e2e` + 9 `lsp_sessions`). That is 474 at v3.2.0 + the new
`mac_data_quads_layout` regression test. A warm debug `cargo test`
run during the benchmark pack also passed 475 in 16.77 s.

| Check | Command / harness | Result |
|---|---|---|
| fib | `ferra run tests/fib.fer` | `55` |
| hello | `ferra run examples/hello.fer` | `hello, ferra` |
| wc | `ferra run examples/wc.fer -- examples/wc_input.txt` | `4 13 75` (matches system `wc`) |
| traits | `ferra run tests/traits.fer` | `21, (3, 4), 42, (6, 8), 42, (2, 4), HELLO, 2, 10` |
| floats | `ferra run tests/floats.fer` | `3.75`, `pi=3.14159`, `NaN`, `inf` (among others) |
| threads spawn / mutex | `ferra run tests/threads_spawn.fer` / `threads_mutex.fer` | `5050` / `4000` |
| channels mpsc / pipeline | `ferra run tests/channels_mpsc.fer` / `channels_pipeline.fer` | `1000` / `110` |
| threads_alloc, direct emitter | `ferra run tests/threads_alloc.fer` | `22000 22000` |
| threads_alloc, `--emit-asm` emitter | `ferra build tests/threads_alloc.fer --emit-asm --output /tmp/ta-asm && /tmp/ta-asm` | `22000 22000` |
| package wc (project mode) | `ferra build -p wc --manifest-path packages/wc/ferra.toml`, then `./packages/wc/target/wc examples/wc_input.txt` | `4 13 75` |
| formatter | `ferra fmt --check examples/ tests/*.fer` | clean (exit 0). `tests/fmt/` is excluded on purpose: those files are intentionally unformatted golden inputs |
| LSP harness | `sh ferra-src-clean/check_lsp.sh /tmp/port33/stage3 lsp` | **60/60** (was 59/60 before the harness fix in §9 — the harness asserted a stale `3.1.0` server version) |
| LSP harness, Rust compiler | `sh ferra-src-clean/check_lsp.sh ./target/release/ferra lsp` | 58/60 — the two failures are `completion.enum-variants` and `completion.dot-dotted`, cases where the Ferra LSP is ahead of the Rust LSP (documented in the harness itself). Pre-existing divergence, not a v3.3 regression |
| e2e harness | `FERRA_BIN=/tmp/port33/stage3 sh ferra-src-clean/check_port_e2e.sh` | **59/59** |
| re-bootstrap | release binary → `/tmp/port33/stage1` (0.88 s) → stage-2 (22.1 s) → stage-3 (25.3 s); `cmp` stage-2/stage-3 | exit 0 — **byte-identical**, 4,231,583 bytes; both `ferra 3.2.0` |
| Ferra-compiler gates (port-stage3) | fib / wc / spawn / mutex / mpsc / pipeline / threads_alloc / package wc | `55` / `4 13 75` / `5050` / `4000` / `1000` / `110` / `22000 22000` / `4 13 75` |
| Benchmark pack | `./bench/run.sh --ferra ./target/release/ferra` | all gates + measurements passed; see `docs/BENCHMARK.md` (startup p50 1.44 ms, tiny build 4.01 ms, fib(30) 11.87 ms, wc 10.80 ms) |

## 3. macOS x86-64 (Intel) — B1 fixed, execution still unverified

### What B1 was

Commit `952b00c` added a 7th writable quad (`ferra_alloc_lock`) to
`build_rodata` in `src/elf.rs`, but the Intel Mach-O writer still
used a 48-byte quad tail, so `ferra_argc` resolved into read-only
`__const` instead of `__data`, and `__data` was 8 bytes short (lazy
pointers and `__got` all shifted by 8). The Intel test in
`src/main.rs` still passed because it asserted the same
inconsistent 56/224 layout.

### The fix (commit `daf33d6`)

- New constant `MAC_DATA_QUADS_BYTES = 56` in `src/elf.rs`,
  mirroring `MAC64_DATA_QUADS_BYTES` in `src/arm64_emit.rs`, used
  for the fixup base, `const_len`, `__data` size (now 64 bytes:
  8-byte image-loader-cache word + 7 quads), the lazy-pointer and
  `__got` offsets, and the rebase / bind / lazy-bind streams.
- The fix was checked against `build_rodata` (seven quads at
  offsets `argc_off + 0…48`, 56 bytes total) and against the ARM64
  writer's constant (also 56) before it was committed — not taken
  on trust from the previous coordinator's uncommitted diff.
- The test now asserts the consistent layout, and a new regression
  test `mac_data_quads_layout` pins it: `__data` is 64 bytes, the
  lazy pointers start at `__data + 64`, `__got` at
  `__data + 64 + 24*8`, and the entry shim's RIP-relative stores
  land on `__data + 8` (`ferra_argc`) and `__data + 16`
  (`ferra_argv`) — never in `__const`. It passes in the 475-test
  suite above.
- `docs/design/WINDOWS-MACOS.md` §2.5.3 (`__data` row) corrected
  from 48 bytes / six quads to 56 bytes / seven quads.

### What was executed here

Only structural checks on this Linux host:

- `ferra build tests/fib.fer --target macos-x86_64` → Mach-O
  64-bit x86-64 executable,
  `flags:<NOUNDEFS|DYLDLINK|TWOLEVEL|PIE>`, 34,736 bytes
  (built by the B1-fixed compiler).
- The Rust structural tests (`mac_macho_headers_parse`,
  `mac_data_quads_layout`, `mac_code_signature_hashes`) pass.
  The ad-hoc signature is still validated only by recomputing
  the page hashes in the test — `codesign --verify` has not run.

### Remaining manual step (Dat, on a real Intel Mac)

1. Copy a Mach-O binary built with `--target macos-x86_64`
   (e.g. `fib`, `hello`, `wc`, `threads_spawn`, `threads_mutex`,
   `channels_mpsc`, `channels_pipeline`) to the Mac.
2. Run each and check the outputs: fib `55`, hello
   `hello, ferra`, wc `4 13 75`, spawn `5050`, mutex `4000`,
   mpsc `1000`, pipeline `110`.
3. Run a program that reads `std::env::args()` (this is the B1
   proof — `ferra_argc`/`ferra_argv` must now be right) and
   confirm the arguments print correctly.
4. Run `codesign --verify <binary>` and record the result.
5. This also settles the remaining §9 Q10 assumptions
   (`__LINKEDIT` prot 7/1, `__unwind_info` omission, un-joined
   thread behaviour).

Until then, B1 is **fixed in code, not proven by execution**,
and the register item stays open in that sense
(`docs/ROADMAP.md` §8).

## 4. macOS ARM64 (Apple Silicon) — structural only, B3 still open

- `ferra build tests/fib.fer --target macos-aarch64` → Mach-O
  64-bit arm64 executable,
  `flags:<NOUNDEFS|DYLDLINK|TWOLEVEL|PIE>`, 67,680 bytes.
- The ARM64 structural tests pass as part of the 475-test suite.
  The ARM64 writer already used the correct 56-byte quad tail
  (`MAC64_DATA_QUADS_BYTES`); B1 was Intel-only.
- **B3 stays open:** the ARM64 emitter lock (spinlock around
  `ferra_alloc`/`free`) has still never executed. It can only be
  proven on a real Apple Silicon Mac.

### Remaining manual step (Dat, on a real Apple Silicon Mac)

1. Same gate programs as §3 (fib `55`, hello, wc `4 13 75`,
   spawn `5050`, mutex `4000`, mpsc `1000`, pipeline `110`).
2. Run `tests/threads_alloc.fer` (the allocator-lock proof:
   `22000 22000`) and a multithreaded allocation workload —
   this is the B3 execution.
3. Run `codesign --verify <binary>` and record the result.

## 5. Windows x86-64 — structural only, Wine run not repeated

- `ferra build tests/fib.fer --target windows-x86_64` → PE32+
  executable (console) x86-64, 3 sections, 23,040 bytes.
- The PE structural tests pass as part of the 475-test suite.
- **Wine is not installed on this host** (`which wine` finds
  nothing), so the v1.3-era Wine 9.0 execution (fib 55, hello,
  wc 4 13 75, threads 5050/4000, channels 1000) could **not**
  be re-run here, let alone real-Windows execution.

### Remaining manual step (Dat, on a real Windows machine)

1. Run the same gate programs as §3 as `.exe` files and check
   the outputs (fib `55`, hello, wc `4 13 75`, spawn `5050`,
   mutex `4000`, mpsc `1000`, pipeline `110`).
2. Run `tooling/install.ps1` end-to-end (see §6) including the
   SHA-256 verification and the tamper case.

## 6. Installers

### `tooling/install.sh` — executed end-to-end (local mirror)

The published v3.1.0 release binary could **not** be downloaded
from GitHub on this host: the repo is private from here without a
token (`https://github.com/datnp1003/ferra` and the API both
return 404 unauthenticated), so the real-GitHub download path is
unproven. Instead the script was run end-to-end against a local
HTTP mirror of the published release, using the script's own
`FERRA_DOWNLOAD_BASE` test hook, serving the exact published
artifacts:

- Binary served: `release/ferra-3.1.0-linux-x86_64`
  (4,548,616 bytes, SHA-256
  `8468905a61ae7ee5372c30025f4bb8dc997cf599f778eacfb8805756d6ea7fd8`
  — matches `release/ferra-3.1.0-SHA256SUMS`).
- Happy path: `FERRA_DOWNLOAD_BASE=http://127.0.0.1:8765 sh
  tooling/install.sh --version v3.1.0 --to /tmp/ferra-install-test
  --force` → exit 0, `SHA-256 verified.`, installed
  `/tmp/ferra-install-test/ferra`, `ferra 3.1.0`, installed
  file's SHA-256 matches the published hash.
- Tamper case: same command with `--sha256 0000…0000` → exit 1,
  `error: SHA-256 mismatch … refusing to install a binary that
  fails verification.`, nothing installed (target dir stayed empty).
- Missing-asset case: `--version v9.9.9` against the mirror →
  exit 1, clear `could not download … the release v9.9.9 has no
  asset named ferra-9.9.9-linux-x86_64` error.
- Real-GitHub path (no token): `sh tooling/install.sh --version
  v3.1.0 --to /tmp/ferra-install-test --force` → exit 1, clear
  `could not download https://github.com/datnp1003/ferra/releases/download/v3.1.0/ferra-3.1.0-linux-x86_64`
  error. This proves the failure is clear, not that the asset is
  missing — the 404 here is the private-repo 404, and the
  v3.1.0 release's assets could not be listed from this host.

The script's download / magic-check / checksum / install logic
is verified. The GitHub download itself still needs one run on a
host that can see the repo (public, or with `GITHUB_TOKEN`).

### `tooling/install.ps1` — not executed

No PowerShell on this host (`which pwsh powershell` finds
nothing), so the script was **not** executed. It was read in
full: the flow mirrors `install.sh` (download → MZ-magic check →
SHA-256 against `ferra-<ver>-SHA256SUMS` → install to
`$env:LOCALAPPDATA\Ferra\bin`, `--force` guard, PATH hint). Two
things to know before the real run:

- It prints `note: no Ferra release binary is published for
  windows-x86_64 yet` unconditionally — true today (no Windows
  binary has ever been published), so the download will fail
  clearly until a Windows release asset exists.
- Like `install.sh`, it needs the repo to be reachable; on a
  private repo it needs `GITHUB_TOKEN` or it fails at the
  download step.

### Remaining manual step (Dat, on a real Windows machine)

Run `.\install.ps1 -Version v3.1.0` (or the current release
once a Windows binary is published), confirm `ferra --version`
works, then repeat with a wrong `-Sha256` and confirm it
refuses to install.

## 7. VS Code extension — partial checks only

No VS Code binary exists on this host, so the extension was
**not** run in real VS Code. What was checked:

| Check | Result |
|---|---|
| `npm run typecheck` (`tsc --noEmit`) | clean, exit 0 |
| `npm run compile` (esbuild bundle) | clean, exit 0; `out/extension.js` rebuilt (1,106,999 bytes — same size as the v3.3 bundle; `out/` is git-ignored) |
| `package.json` | `ferra` 4.1.0, engines `^1.85.0`, `main` `./out/extension.js` |
| Grammar / config / snippets JSON | `syntaxes/ferra.tmLanguage.json`, `language-configuration.json`, `snippets/ferra.json` all parse; 12 snippets (`fn`, `struct`, `enum`, `impl`, `trait`, `match`, `println!`, `eprintln!`, `let`, `for`, `while`, `if`) |
| `.vsix` validity | `ferra-4.1.0.vsix` is a valid zip with all 8 expected files, `package.json` version 4.1.0, 159.02 KB — repackaged from the 4.1.0 source with `vsce` (2026-12-11); the stale `ferra-2.0.0.vsix` was deleted |
| `activate()` under a node stub of the `vscode` API | `activate OK`; registers `ferra.formatFile`, `ferra.runFile`, `ferra.checkFile`; 4 subscriptions (3 commands + language client). The stub is not VS Code: the language client spawned `ferra` but its stdio handshake failed there ("Cannot call write after a stream was destroyed", "Server initialization failed"), so this proves registration, not editor behaviour |
| `ferra lsp` server, spawned directly | `initialize` → `serverInfo {name: 'ferra-lsp', version: '4.1.0'}`, sync 2, `referencesProvider` / `renameProvider` (prepare) / `documentSymbolProvider` / `workspaceSymbolProvider` / `signatureHelpProvider` / `semanticTokensProvider` (22 types, 10 modifiers, full) / `completionProvider` with `resolveProvider` — the server the extension talks to works (LSP harness 137/137 under port-stage3) |

### Remaining manual step (Dat, on a machine with VS Code)

Install the `.vsix` (`editors/vscode/ferra-4.1.0.vsix`), open a `.fer` file,
confirm activation, diagnostics, hover, completion, `ferra fmt` on save,
and the new v4.1 capabilities (references, rename, signature help,
semantic tokens).

## 8. UDP `send_to` end-to-end (B5) — still blocked, not a Ferra bug

Attempted again in this milestone with the release binary:

- `tests/net_udp_echo.fer` (receiver on 127.0.0.1:18082, sender
  on 127.0.0.1:18083) prints `udp send blocked` (exit 0).
- strace on the Ferra binary:
  `sendto(4, "hello", 5, 0, {sa_family=AF_INET, sin_port=htons(18082), sin_addr=inet_addr("127.0.0.1")}, 16) = -1 EPERM (Operation not permitted)`
  — the emitted syscall arguments are correct; the sandbox
  refuses the call.
- Control experiment, same host, same second: Python
  `socket.sendto(b'hello', ('127.0.0.1', 18098))` →
  `[Errno 1] Operation not permitted`, while a connected
  `send()` on the same socket succeeds. The restriction is the
  sandbox's, not Ferra's.

**B5 stays open.** It needs a non-sandbox host: run
`tests/net_udp_echo.fer` there; expected stdout is `hello` +
`127.0.0.1:18083`. The Ferra-written compiler's UDP port
(`UdpSocket::bind`, `send_to`, `recv_from`) is also still open
(ROADMAP §8 B4 remainder).

## 9. Fixes made during verification (not features)

Two stale-version bugs were found *by* running the verification
gates, and fixed in commit `e9110d7`:

1. `ferra-src-clean/check_lsp.py` asserted `serverInfo` version
   `"3.1.0"`, so the LSP harness scored 59/60 under port-stage3
   even though both servers correctly report 3.2.0. The harness
   now derives the expected version from `<binary> --version`
   (fallback `"3.2.0"` for a bare standalone lsp binary).
   Result: **60/60 under port-stage3**.
2. `bench/bench.py` hardcoded `"ferra 3.1.0"` in its
   `--version` gate (any current binary would have failed the
   pack) and defaulted to the 2.0.0 release binary. It now
   accepts any `ferra X.Y.Z` and prefers `target/release/ferra`.
   Result: the pack runs and `docs/BENCHMARK.md` is current
   again (stale since v2.0.0).

## 10. Open register after this milestone

| # | Item | Status after v3.3 |
|---|---|---|
| B1 | Intel macOS `ferra_argc` | **Fixed in code + regression test** (`daf33d6`); execution on a real Intel Mac still open — manual step in §3 |
| B3 | ARM64 emitter lock never executed | Open — manual step in §4 |
| B5 | UDP `send_to` end-to-end | Open — sandbox still blocks it (`EPERM`, §8); needs a non-sandbox host |
| B6 | Windows execution / `install.ps1` / real VS Code | Open — §5, §6, §7 manual steps |
| B8 | Send-on-closed (Dat decides) | Open decision, unchanged |
| — | `install.sh` vs real GitHub | Logic verified via local mirror; the GitHub download itself needs a host that can see the repo (§6) |
| — | `.vsix` stale (2.0.0 vs source 3.2.0) | **Closed in v4.1.0** — repackaged from the 4.1.0 source with `vsce` (`ferra-4.1.0.vsix`, §7); real-VS-Code run still open |
| — | Rust LSP 58/60 on the harness | Known divergence: `completion.enum-variants`, `completion.dot-dotted` — the Ferra LSP is ahead; porting those two completions back to the Rust LSP is v4.1 work, not v3.3 |

## 11. What v3.3 did NOT do

- No new language features (per ROADMAP §2 scope).
- Version: the tree was bumped to **3.3.0** after this report's
  measurements, as release prep (B1 changes shipped code, so a
  release is warranted — see `docs/releases/RELEASE-v3.3.0.md`).
  Post-bump re-verification: `cargo test --release` 475/475,
  re-bootstrap byte-identical 4,231,583 bytes, LSP 60/60, e2e
  59/59, release binary 4,769,120 bytes (SHA-256 `1e2b767f…`).
  v3.2.0 itself is still unpublished; Dat decides whether to
  publish v3.2.0 first or skip straight to v3.3.0.
- No push to GitHub. Local commits in this milestone: `daf33d6`
  (B1), `e9110d7` (harness/bench fixes), and the commit that adds
  this report + the benchmark re-run + doc corrections.
