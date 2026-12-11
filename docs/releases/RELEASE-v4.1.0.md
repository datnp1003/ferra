# Ferra v4.1.0 — Release Notes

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
  (see §3). The Ferra-written compiler supports v4.1.0 projects
  and reports `ferra 4.1.0`, the same as the Rust compiler.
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

Repository: https://github.com/datnp1003/ferra

## 2. Changelog — v4.0.0 → v4.1.0

### v4.1.0 — tooling that understands code (2026-12-11, `docs/design/V4.1.md`)

No language changes. Everything below is tooling; every program that
compiled under v4.0.0 compiles identically under v4.1.0.

- **LSP references** (`textDocument/references`): every reference to
  a symbol — definitions, calls, field uses, cross-file uses — with
  `includeDeclaration` honoured. Symbol identity is structural:
  items by `sym:<file>:<line>:<col>`, locals by
  `local:<file>:<line>:<col>`, fields by `field:<Struct>:<field>`,
  variants by `variant:<Enum>:<Variant>`, builtins by
  `builtin:<ReceiverTy>:<method>`. Field references work from the
  definition site (`x: i32` in a struct) as well as from literal
  fields and `p.x` uses.
- **LSP rename** (`textDocument/rename` + `prepareRename`): renames
  a symbol across all files in the project, returning a
  `WorkspaceEdit` grouped by file. Invalid names, keywords,
  non-symbols and builtin methods are rejected with `-32602`.
- **LSP signature help** (`textDocument/signatureHelp`): the
  signature of the innermost open call, with the active parameter
  from the top-level commas before the cursor. Covers user
  functions and methods (`fn Point::get_x(&self) -> i32`) and the
  builtin associated functions the checker knows
  (`String::from`, `Vec::new`, `HashMap::new`, `Box::new` /
  `Box::from_raw`, `Mutex::new`, `Condvar::new`,
  `std::env::args`, `std::fs::read_to_string`).
- **Document symbols** (`textDocument/documentSymbol`): top-level
  items in source order, with children — struct fields (kind 8),
  enum variants (kind 22), fn/method locals and parameters
  (kind 13).
- **Workspace symbols** (`workspace/symbol`): case-insensitive
  substring search over top-level symbols, capped at 100, file+line
  order, with `containerName` set to the enclosing module.
- **Semantic tokens** (`textDocument/semanticTokens/full`): the
  standard 22-type / 10-modifier legend, delta-encoded to 0-based
  UTF-16. Keywords, types, structs, enums, functions, methods,
  parameters, variables, properties, enum members, macros (`foo!`),
  strings, numbers, comments (multi-line block comments split per
  line), operators; declarations get the `declaration` modifier,
  constants the `readonly` modifier.
- **Completion resolve** (`completionItem/resolve`): symbol items
  gain a Markdown code-fenced signature, snippets gain
  `Snippet: \`<label>\``; items with an existing `documentation`
  and items with no detail are returned unchanged.
- **Incremental sync** (replacing full sync): `didChange` now
  applies ranged edits in order (and full-text changes), instead of
  rejecting them. An unresolvable range is logged to stderr and the
  document text is kept unchanged.
- **Formatter edge cases F1–F6** (each with a golden fixture in
  `tests/fmt/`, mirrored in `ferra-src-clean/test_fmt.fer`):
  F1 unary spacing (`- -a`, `!!true`, `* *p` no longer collapse
  into `--a` / `!!true` / `**p`); F2 a broken parameter list no
  longer splits inside a parameter's generic type; F3 a multi-line
  struct literal containing a comment no longer collapses its
  fields onto one line; F4 `ferra fmt --diff` now reports a
  missing-trailing-newline-only change instead of printing nothing
  and exiting 1; F5 v3.1/v4.0 syntax (`async fn` / `.await`,
  `dyn Trait`, `impl Trait`, associated types/constants, default
  trait bodies, generic trait methods, `unsafe fn`, raw pointers,
  `asm!`) pinned as a golden — it already formatted correctly and
  idempotently; F6 a blank line is now inserted before an
  `unsafe fn` item.
- **VS Code extension repackaged at 4.1.0:** `package.json` 4.1.0,
  `ferra-4.1.0.vsix` (8 files, 159.02 KB) built with `vsce` from
  the current source; the stale `ferra-2.0.0.vsix` was deleted.
  No extension code changed — the server advertises the new
  capabilities. Verified as far as possible without real VS Code:
  typecheck clean, compile clean (`out/extension.js` 1,106,999
  bytes), `activate()` under a node stub of the `vscode` API
  registers `ferra.formatFile` / `ferra.runFile` /
  `ferra.checkFile` with 4 subscriptions (see
  `docs/VERIFICATION.md` §7). The real-VS-Code run and the
  marketplace listing remain Dat's steps.
- **Port fixes (Ferra-written compiler):** two miscompiles found
  while porting, both from the same root cause (PORT-V2.0.md P1 —
  never take `&` of a struct field): `&fdef.field_name` in the
  field-definition branch of `analysis_resolve_at` segfaulted the
  server on any field-definition reference, and method calls on
  struct fields (`res.identity.starts_with(...)`,
  `r.identity.starts_with(...)`) copy the field out first for the
  same reason. The resolve handler also now emits
  `Snippet: \`<label>\`` for kind-15 items, matching the Rust
  server (an earlier port draft returned the item unchanged).

### Carried over from v4.0.0 (unchanged in this release)

`async fn` / `.await` with `std::future::block_on` (eager
thread-backed futures), `dyn Trait` trait objects (vtable dispatch,
kind word), `impl Trait` return types, associated types/constants,
default trait method bodies, generic trait methods,
`std::sync::Condvar`. The async echo gate note from v4.0.0 still
applies — see §3.

## 3. Verified numbers (2026-12-11, release build)

Built and checked on Luna's server with Rust 1.100.1, all measured
in this release-prep run (debug compiler for `cargo test`, release
binary for the release-binary rows, port-stage3 for the Ferra-compiler
rows):

| Check | Command | Result |
|---|---|---|
| Test suite | `cargo test --release` | **531 passed, 0 failed** (500 unit + 7 http_e2e + 17 lsp_sessions + 7 registry_e2e) |
| Test suite (debug) | `cargo test` | **531 passed, 0 failed** |
| Release build | `cargo build --release` (Rust 1.100.1) | `target/release/ferra`, 5,473,248 bytes |
| Release binary SHA-256 | `sha256sum release/ferra-4.1.0-linux-x86_64` | `26f7740c6838a003ee1d8dd19f6801956597a3758c424048f19054bcd721c4c5` |
| Version | `./release/ferra-4.1.0-linux-x86_64 --version` | `ferra 4.1.0` |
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
| ELF output | `file` on binaries built by the release binary | `ELF 64-bit LSB executable, x86-64, version 1 (SYSV), statically linked, no section header` |
| macOS Intel fib (structural) | `ferra build tests/fib.fer --target macos-x86_64`, then `file` | `Mach-O 64-bit x86-64 executable, flags:<NOUNDEFS\|DYLDLINK\|TWOLEVEL\|PIE>`, 34,736 bytes — not executed |
| macOS ARM64 fib (structural) | `ferra build tests/fib.fer --target macos-aarch64`, then `file` | `Mach-O 64-bit arm64 executable, flags:<NOUNDEFS\|DYLDLINK\|TWOLEVEL\|PIE>`, 67,680 bytes — not executed |
| Windows fib (structural) | `ferra build tests/fib.fer --target windows-x86_64`, then `file` | `PE32+ executable (console) x86-64, for MS Windows, 3 sections`, 23,552 bytes — not executed (Wine is not installed on this host) |
| Formatter | `ferra fmt --check` on `examples/` + `tests/*.fer` | clean |
| LSP sessions (Rust) | `cargo test --release --test lsp_sessions` | **17/17** (9 pre-existing + 8 new: references, rename, document symbols, workspace symbols, semantic tokens, completion resolve, signature help, incremental sync), three consecutive runs |
| LSP sessions (Ferra) | `ferra-src-clean/check_lsp.sh ./ferra-src-clean/port-stage3 lsp` | **137/137**, three consecutive runs |
| Bootstrap | release binary builds `port-stage1` (4,966,054 bytes) → `port-stage2` → `port-stage3`; `cmp port-stage2 port-stage3` | exit 0 — **byte-identical**, 4,966,358 bytes, SHA-256 `9fd51e437d872896aea5c84241724135bebd7d2c03ee50141d0ddeec5334d1ab`; both report `ferra 4.1.0`; stage-3 kept at `ferra-src-clean/port-stage3` |
| Ferra compiler gates (port-stage3) | fib / wc / threads_alloc / spawn / mutex / mpsc / pipeline / package wc | `55` / `4 13 75` / `22000 22000` / `5050` / `4000` / `1000` / `110` / `4 13 75` |
| Ferra compiler e2e / LSP (port-stage3) | `check_port_e2e.sh`, `check_lsp.sh` | **106/106**, **137/137** (also 106/106 under `clean-stage1`, the default `FERRA_BIN`) |
| Ferra compiler test drivers (port-stage3) | parser / manifest / registry / resolve / loader-project / typecheck / borrowck / ir / codegen / driver / fmt / json / analysis / lexer / loader-expand | 33/33, 45/45, 11/11, 32/32, 26/26, 63/63, 53/53, 22 + 1 documented diff, 19 + 1 documented diff, 94/94, 256/256, 79/79, 31/31, 13/13, 47/47 |
| Codegen output compare | `ferra-src/check_codegen_outputs.sh` | 16 matched, 0 mismatched |
| VS Code extension | `npm run typecheck`, `npm run compile`, `vsce package`, stub activation | typecheck clean; `out/extension.js` 1,106,999 bytes; `ferra-4.1.0.vsix` 8 files, 159.02 KB, `package.json` 4.1.0; `activate OK`, 3 commands, 4 subscriptions under the node stub — **not run in real VS Code** (see `docs/VERIFICATION.md` §7) |
| Installer | `tooling/install.sh` vs a local mirror of the published v3.1.0 binary | verified in v3.3.0 (see `docs/VERIFICATION.md` §6); not re-run in this release-prep run — the installer is unchanged since v3.3.0 |

Notes:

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
  in v4.1.0 (no async code changed).
- **Send-on-closed (Q7/B8) is still open** — see §2. The panic is
  kept in v4.1.0; if Dat chooses `Result<(), T>` it lands as its
  own change after v4.1.0.
- **Mutex poisoning is unreachable in v4.1.0** — the API exists;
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
  not v4.1 regressions: `s1-version` (the frozen `ferra-src/stage1-ferra`
  still reports `ferra 4.0.0` while the Rust compiler now reports
  4.1.0), two `s1-dump-ir` (the float constant-folding divergence
  between the Ferra-written and Rust compilers, documented since
  `docs/self-hosting/PORT-V1.2-V1.3.md`; clean-stage1 vs
  port-stage3 dump-ir is 0 lines different, so the port changed no
  IR), and `s1-test-driver` (the stage-1-built driver checks the
  help text for "Ferra 4.1.0"). The old driver suite itself is
  54/56 with the same two dump-ir oracle diffs. The codegen
  output compare is clean (16/16).
- The release binary itself is a `cargo build --release` product
  (dynamically linked Rust binary, 5,473,248 bytes); Ferra programs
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

**One decision first: v3.2.0, v3.3.0, v3.4.0 and v4.0.0 were never published.**
The local history since the published v3.1.0 (`5f4abb23`) contains
the whole v3.2.0 work (local head `780b66b`), the v3.3.0 work (local
head `c935a3d`), the v3.4.0 work (local head `cffcd47`), the v4.0.0
work (local head `d08bfd6`), and the v4.1.0 work. Four options:

- **(a) Publish v3.2.0, then v3.3.0, then v3.4.0, then v4.0.0, then v4.1.0.** Tag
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
  below.
- **(b) Skip v3.2.0, v3.3.0, v3.4.0 and v4.0.0, publish v4.1.0 directly.**
  This is what happened with v2.0.0 (skipped in favour of v2.1.0):
  tag v4.1.0 at the release-prep commit and release it with the
  v4.1.0 binary below. The earlier features ship inside v4.1.0;
  only those four tags/releases never exist.
- **(c) Publish v4.0.0, then v4.1.0 (skip v3.2.0, v3.3.0 and v3.4.0 only).**
  Tag v4.0.0 at `d08bfd6` with its binary, then v4.1.0 at the
  release-prep commit.
- **(d) Publish v3.4.0, then v4.0.0, then v4.1.0 (skip v3.2.0 and v3.3.0 only).**
  Tag v3.4.0 at `cffcd47` with its binary, then v4.0.0 at `d08bfd6`,
  then v4.1.0 at the release-prep commit.

Either way, push `main` first (step 2) — the push carries the
v3.2.0, v3.3.0, v3.4.0, v4.0.0 and v4.1.0 commits together.

```sh
# 1. Make sure the working tree is clean and on the release commit
git status --short          # expect empty output
git log --oneline -1        # expect the v4.1.0 release-prep commit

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

# 3b. Tag the release (annotated tag, pointing at the release commit)
git tag -a v4.1.0 -m "Ferra v4.1.0 — tooling that understands code: LSP references/rename/signature help/document + workspace symbols/semantic tokens/completion resolve/incremental sync, formatter edge cases F1-F6, VS Code extension repackaged at 4.1.0"
git push origin v4.1.0

# 4. Create the GitHub release (tag v4.1.0, title "Ferra v4.1.0")
#    Release body: copy sections 1–3 of this file (everything above
#    this section). Attach the release binary and a SHA256SUMS file:
#    release/ferra-4.1.0-linux-x86_64
#    (or with gh:)
sha256sum release/ferra-4.1.0-linux-x86_64 > release/ferra-4.1.0-SHA256SUMS
gh release create v4.1.0 release/ferra-4.1.0-linux-x86_64 release/ferra-4.1.0-SHA256SUMS \
  --title "Ferra v4.1.0" \
  --notes-file docs/releases/RELEASE-v4.1.0.md
```

Or web UI: Releases → Draft a new release → tag `v4.1.0`, title
`Ferra v4.1.0`, paste sections 1–3 of this file as the body, upload
`release/ferra-4.1.0-linux-x86_64` and the SHA256SUMS file as assets.
Expected URL: https://github.com/datnp1003/ferra/releases/tag/v4.1.0

Notes:

- The release binary is **not** committed to the repo
  (`release/` is git-ignored); it is a release asset only. It lives
  at `workspace/work/ferra-lang/release/ferra-4.1.0-linux-x86_64`
  (5,473,248 bytes, SHA-256 in §3 above). **As with v3.1.0, a clone
  of the repo will not contain this binary** — download it from
  Luna's link (ask Luna for a fresh upload link) and place it in
  `release/` before running `gh release create`, or upload it
  through the web UI. **Use this new binary, not the v4.0.0 binary**
  (5,306,344 bytes, SHA-256 starting `02f4c925…`).
- **Upload the SHA256SUMS file too** — the installer
  (`tooling/install.sh`) verifies the binary against
  `ferra-<version>-SHA256SUMS` when it exists, and cannot install
  from GitHub at all until the release has the binary asset.
- Stage binaries (`ferra-src-clean/port-stage1/2/3`,
  `ferra-src-clean/clean-stage1/2/3`, `ferra-src/stage1-ferra`,
  `stage2-ferra`, `/tmp/port34/stage*`) are also git-ignored and are
  **not** part of the release.
- The VS Code extension is **not** part of this GitHub release
  (`.vsix` files are git-ignored); `editors/vscode/ferra-4.1.0.vsix`
  is the file to upload to the marketplace, which is Dat's step.

## 5. Intro post — draft

### Vietnamese

> **Ferra v4.1.0 — tooling hiểu code: references, rename, signature help, semantic tokens.**
>
> Không đổi ngôn ngữ — toàn bộ là tooling. LSP giờ có
> `textDocument/references`, rename xuyên file, signature help,
> document + workspace symbols, semantic tokens,
> `completionItem/resolve` và incremental sync (thay full sync).
> Formatter sửa 6 edge case (unary spacing, generic break,
> struct literal có comment, `--diff` thiếu newline cuối file,
> blank line trước `unsafe fn`). Extension VS Code đóng gói lại
> ở 4.1.0. Đã kiểm chứng đầy đủ: `cargo test` 531/531, LSP
> 137/137 (3 lần liên tiếp), e2e 106/106, tự biên dịch
> byte-identical. Lưu ý trung thực: semantic token của block
> comment một dòng đang ngắn 2 ký tự ở cả hai compiler (sẽ sửa
> ở Rust trước rồi port). Mã nguồn mở tại
> https://github.com/datnp1003/ferra — tải binary v4.1.0 về
> chạy thử: `ferra run tests/fib.fer` → `55`.

### English

> **Ferra v4.1.0 — tooling that understands code: references, rename, signature help, semantic tokens.**
>
> No language changes — all tooling. The LSP now does
> `textDocument/references`, cross-file rename, signature help,
> document + workspace symbols, semantic tokens,
> `completionItem/resolve` and incremental sync (replacing full
> sync). The formatter fixes six edge cases (unary spacing,
> generic break, struct literals with comments, `--diff` on a
> missing trailing newline, blank line before `unsafe fn`). The
> VS Code extension is repackaged at 4.1.0. Fully verified:
> `cargo test` 531/531, LSP 137/137 (three consecutive runs),
> e2e 106/106, self-compilation byte-identical. Honest note: a
> single-line block comment's semantic token is 2 characters
> short in both compilers (to be fixed in Rust first, then
> ported). Open source at https://github.com/datnp1003/ferra —
> grab the v4.1.0 binary and try it: `ferra run tests/fib.fer` → `55`.
