# Port v3.4.0 ("Packages that scale") into the Ferra-written compiler

> Status: **done and verified** (2026-12-10).
> Base lineage: `ferra-src-clean/` (v3.3.0 port, local HEAD `c935a3d` at
> start; see §6).
> Rust compiler: v3.4.0 feature-complete (design doc
> `docs/design/V3.4.md`; `cargo test` 497/497).
> All docs in English. Nothing pushed to GitHub.
>
> The Ferra-written compiler emits Linux x86-64 direct ELF only — no
> `--emit-asm`, no `--target` macOS/Windows/ARM64 (`driver.fer` header).
> So this port covers only the Linux x86-64 direct-ELF path; the
> macOS/Windows/ARM64 work in the Rust compiler has no Ferra
> counterpart. The port gate is the same as v3.1 (§10.3 of the v3.1
> port doc): re-bootstrap stage-2 vs stage-3 byte-identical, fixtures
> byte-identical under the Rust compiler and port-stage3, negative
> tests producing the same errors under both compilers.

## 0. Baseline and outcome (measured in this run)

| Check | Result |
|---|---|
| `cargo test` | **497/497 pass** (474 unit + 7 http_e2e + 9 lsp_sessions + 7 registry_e2e) |
| Local HEAD at start | `c935a3d` (v3.3.0; `cargo test` 475/475) |
| Local HEAD at end | port chunks A–E (see §6) + this doc |
| Re-bootstrap | port-stage1 (4,470,149 bytes, built by Rust compiler) → port-stage2 (4,470,453 bytes, 174 s) → port-stage3 (4,470,453 bytes, 34 s); **stage-2 vs stage-3 byte-identical** (`cmp` exit 0), both `ferra 3.3.0`; stage-3 kept at `ferra-src-clean/port-stage3`. `clean-stage1` rebuilt too (4,470,149 bytes, `ferra 3.3.0`) |
| fib / wc | 55 / 4 13 75 under port-stage3; fib built by stage-2 vs stage-3 byte-identical |
| threads spawn / mutex | 5050 / 4000 under port-stage3 |
| channels mpsc / pipeline | 1000 / 110 under port-stage3 |
| threads_alloc | `22000 22000` under port-stage3 (ELF emitter); `22000 22000` under the Rust compiler with `--emit-asm` (the Ferra compiler has no `--emit-asm` by design) |
| package wc | 4 13 75 under port-stage3 (project mode) |
| Incremental build (measured) | Second `ferra build` of the same unchanged project prints `fresh target/app` and rebuilds nothing, under both compilers (e2e `v34-second-build`, `v34-git-second-build`); first build prints `stale: shout, app` |
| Registry flow (e2e) | `ferra publish` → `ferra add shout --version ^0.2.0 --registry …` → `ferra build` → binary prints `42`; offline build from the populated cache ok, from an empty home errors naming the package and cache path; `publish --dry-run` prints `would publish shout 0.3.0 … (checksum a7e912a3714b11d9)` and writes nothing; `ferra clean` removes `target/` then prints `nothing to clean`; `clean --cache` removes the cache and a rebuild re-fetches |
| Git flow (e2e) | `ferra add whisper --git ../whisper --tag v0.2.0` (asserted divergence, §4) → build from the copied cache → binary prints `7`; lockfile records `git+../whisper@v0.2.0` with a checksum identical on both sides; second build `fresh`; offline build ok |
| Checksum agreement | Rust `publish` and Ferra `registry_package_checksum` on the same tree both give `8235c5303a0e71a5` |
| Test drivers under port-stage3 | parser 33/33, manifest 45/45, registry 11/11, resolve 32/32, loader-project 26/26, typecheck 63/63, borrowck 53/53, ir 22 + 1 documented diff, codegen 16/16 compare, codegen smoke 4/4, driver 94/94 + compare harness 22/22, fmt 231/231, json 79/79, analysis 31/31, lexer 13/13, loader-expand 47/47 |
| E2E harness (`check_port_e2e.sh`) | **81/81** under port-stage3 (59 pre-existing + 22 new v3.4 cases); **81/81** under `clean-stage1` (default `FERRA_BIN`) |
| LSP harness (`check_lsp.sh`) | **60/60** under port-stage3 |
| `ferra fmt --check` | Clean on `examples/` + `tests/*.fer` under the Rust compiler |
| `std::fs::remove_file` / `remove_dir` | In both emitters; the wrong-syscall bug (unlinkat is 263, 257 is openat) was found by strace on the Rust side and never reached the port |

## 1. What the port covered

| Area (docs/design/V3.4.md) | Rust side | Ferra side |
|---|---|---|
| Registry module: FNV-1a 64-bit, ferra home, index read/pick, tree checksum/fingerprint, copy, fetch, git clone via CLI, publish | `src/registry.rs`, `src/fingerprint.rs` (commit `b10b842`) | `ferra-src-clean/registry_registry.fer` (~700 lines + fingerprint helpers, commit `e2ca7e1` + `75d7dde`) |
| Manifest: `registry`/`git`/`rev`/`tag`/`branch` keys, source-kind validation, accessors | `src/manifest.rs` (commit `b10b842`) | `manifest_manifest.fer` (commit `e2ca7e1`) |
| Resolver: registry/git dep resolution, `next_source` (source, checksum), `ResolveOpts` | `src/resolve.rs` (commit `b10b842`) | `resolve_resolve.fer` (commit `f3b3c95`) |
| Lockfile: optional `checksum = "…"` line per entry, `--locked` compares when both sides have one | `src/lockfile.rs` (commit `b10b842`) | `lockfile_lockfile.fer` (commit `f3b3c95`) |
| CLI: `ferra add` (path/git/registry), `ferra publish`, `ferra clean`, `--offline`/`--registry`/`--ferra-home`, incremental builds | `src/main.rs` (commit `7b20ac3`) | `driver.fer` (commit `75d7dde`) |
| `std::fs::remove_file` / `remove_dir` | `src/elf.rs`, `src/codegen.rs` (`--emit-asm`), `src/arm64_emit.rs` (commit `7b20ac3`) | `types_typecheck.fer`, `borrowck_borrowck.fer`, `ir_lower.fer`, `codegen_runtime.fer`, `codegen_codegen.fer` rodata (commit `527cbd5`) |
| E2E tests (Rust side) | `tests/registry_e2e.rs`, 7 tests (commit `d1b4f76`) | `ferra-src-clean/check_port_e2e.sh`, 22 new v3.4 cases (this chunk) |
| ARM64/macOS/Windows emitters | `src/arm64_emit.rs` (remove fns) | **No counterpart** — the Ferra compiler emits Linux x86-64 only |

**Bootstrap constraint (held throughout):** the Ferra compiler's own source
must be compilable by the pre-port stage-1, so port code is written in
plain v3.3 Ferra only — it implements v3.4 features but never uses them.
Ferra language pitfalls hit while porting (all now in the port notes):
no `mut` on parameters (copy to a local); passing a `&mut` param twice
moves it (reborrow with `&mut *rels`); returning a tuple field moves it
(copy first with `format!("{}", t.1)`); the const table holds i32 only
(`u64` constants are invisible to codegen — use literals or a helper
fn); integer literals must fit in i64 (the FNV-1a offset basis
`0xcbf29ce484222325` is built as `3421674724u64 * 4294967296u64 +
2216829733u64`); no `String::replace` (rebuild tampered text line by
line); test drivers must clear their `/tmp` fixture base at start
(stale fixtures break publish-round-trip / fetch-offline /
git-cache-only on re-run).

## 2. Bug found: `&tuple.N` miscompiles — the address of a tuple field

**Symptom.** After porting the fingerprint helpers, `test_driver` crashed
with "out of memory" (exit 101) right after the first project build, and
the manual smoke test's second build printed `stale: shout, app` instead
of `fresh target/app` — even though the `.fp` files were written with the
right contents.

**Diagnosis.** The fingerprint itself was stable across runs
(`c2268fdd5bf418a2`, matching `app.fp`), and a direct `==` comparison of
the stored line against the recomputed line returned `true`. The fault was
in `registry_stale_packages`: it passed `&fp.1` — the address of a tuple
field — to `registry_fingerprint_is_current`, and the Ferra compiler
miscompiles that address (same class as the documented `&struct.field`
bug, e.g. `&sel.lockfile_dir` in `driver_run_project`). The callee read a
garbage-length string, so the comparison always failed and every package
looked stale. The same miscompile in the fingerprint-write block
(`&fp.1` for the hex) produced the garbage-length string that OOMed
`test_driver`.

**Fix (commit `75d7dde`).** Copy the tuple field out before taking its
address, in all three live sites found by grep (`&[a-z_0-9]*\.[012]`):

- `registry_registry.fer` — `registry_stale_packages`: `let hex =
  format!("{}", fp.1);` then `&hex`.
- `driver.fer` — fingerprint-write block: `let hex = format!("{}",
  fp.1); let norm = format!("{}", fp_norms2[wi]);` (this one had OOMed
  `test_driver`).
- `driver.fer` — `driver_add_write`: `let tv_ok = tv.0; let tvv =
  tv.1;` then `&tvv` (the bool is read before the version is moved out
  — the borrow checker is flow-insensitive, so `let tvv = tv.1;` followed
  by `tv.0` is a "use of moved value" error).

After the fix the smoke test's second build prints `fresh target/app`
and `test_driver` passes 94/94. **Port rule added:** never take `&` of a
tuple field (or a struct field, or a match-bound variable); copy the
value out first.

## 3. The second-build-stale diagnosis, step by step

The stale second build was debugged with three throwaway programs built
under stage-1 (removed afterwards):

1. `registry_package_fingerprint` on the app dir twice → same hex both
   times, matching `app.fp` — the fingerprint computation is stable.
2. `registry_fingerprint_is_current` with the hex taken from the tuple
   (`&f1.1`) → `false` — the comparison itself was the fault, not the
   hash.
3. The same comparison with the strings copied out first → `eq=true`,
   charwise identical — confirming the `&tuple.N` address was garbage.

## 4. Known divergences (asserted, not diffed vs Rust)

- **`ferra add --git` is unverified in the Ferra driver.** Rust verifies
  the URL + ref with `git ls-remote` (silent on success); the Ferra
  driver cannot spawn processes and adds the entry with the note `note:
  git dependency '<url>' added without remote verification; 'ferra build'
  will verify it`. The e2e harness asserts the note on the Ferra side,
  silence on the Rust side, and byte-identical manifests.
- **Git deps are cache-only in the Ferra driver.** Rust clones with the
  `git` CLI into `<ferra-home>/git/<fnv16(url@ref)>/`; the Ferra driver
  never clones — a cache miss is the offline-cache error even without
  `--offline`. The e2e harness copies the Rust side's git cache into the
  s1 home before the compared build (same checkout content, same
  checksum; the lockfile records the ref, not the commit hash, so the
  two sides' differing commit hashes do not matter).
- **`--ferra-home` default differs.** Rust defaults to `$FERRA_HOME`
  else `$HOME/.ferra`; the Ferra driver defaults to `./.ferra` under the
  cwd (Ferra has no `std::env::var` — only `args` and `current_dir`).
  Both accept `--ferra-home <dir>`; the e2e harness passes it
  explicitly on every build.
- **`ferra run` in project mode** still prints the shell-command note
  (G50) instead of executing — unchanged from v3.2.
- **The staleness decision is per-package but the rebuild is
  whole-program** (v2.0 has no object format); per-package codegen is
  future work. Documented in the design doc §6.

## 5. What remains (not in v3.4)

- `[features]` deferred to v4.x (design doc §14): Ferra has no
  `#[cfg(feature)]` mechanism, so the table would be inert metadata.
- FNV-1a 64-bit is integrity-only, not cryptographic; SHA-256 deferred
  (no Rust crates allowed; it would have to be written twice and kept in
  agreement).
- `ferra publish` version monotonicity is a deliberate Ferra rule
  (revisitable); no yank, no `--force` publish.
- No remote registries (`http(s)://` is an error), no public registry
  service, no build scripts (deliberate, for security).
- macOS Intel channel wait/wake bug (found in v3.3) still open.
- The `clean-stage1` vs `port-stage1` pair are byte-identical builds of
  the same sources; `clean-stage*` is the canonical clean-rebuild
  lineage, `port-stage*` the per-version port lineage.

## 6. Commits (local only, not pushed)

| Commit | What |
|---|---|
| `b10b842` | v3.4 Rust chunk 1: registry/git deps — manifest, registry module, fingerprint, resolver, lockfile checksum |
| `7b20ac3` | v3.4 Rust chunk 2: CLI + `std::fs` remove fns (`ferra add` / `publish` / `clean`, `--offline`/`--registry`/`--ferra-home`, incremental builds) |
| `d1b4f76` | v3.4 Rust chunk 3: `tests/registry_e2e.rs`, 7 tests |
| `527cbd5` | v3.4 port chunk A: `std::fs::remove_file` / `remove_dir` in the Ferra compiler |
| `e2ca7e1` | v3.4 port chunk B: registry module + manifest registry/git deps in the Ferra compiler (`test_registry.fer` 11/11, `test_manifest.fer` 45/45) |
| `f3b3c95` | v3.4 port chunk C: registry/git resolution + lockfile checksums in the Ferra compiler (`test_resolve.fer` 32/32) |
| `75d7dde` | v3.4 port chunk D: driver — add/publish/clean, `--offline`/`--registry`/`--ferra-home`, incremental builds; the `&tuple.N` fix (§2) |
| (this chunk) | v3.4 port chunk E: e2e harness v3.4 cases + re-bootstrap + this doc |

## 7. Version bump and release

Not done in this chunk: the version is still `3.3.0` everywhere
(`Cargo.toml`, SPEC header, README, Ferra driver version strings).
Bump to `3.4.0` only after this port verification (this doc), per the
version-work skill — then write `docs/releases/RELEASE-v3.4.0.md`.
