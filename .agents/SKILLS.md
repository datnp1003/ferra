# Ferra — Agent Skills

Reusable playbooks for working on Ferra. Read the relevant skill before
starting a task of that type.

## release

Prepare a release (do not publish it):

1. Bump version in `Cargo.toml` (+ `Cargo.lock` via cargo), `README.md`,
   and the Ferra-written compiler's `driver.fer` version strings.
2. Re-run all gates (see `.agents/AGENTS.md` §1) and record the numbers.
3. Build with `cargo build --release`; save the binary to `release/`
   (never `/tmp`); record size + SHA-256.
4. Write `docs/releases/RELEASE-vX.Y.md`: changelog, verified-numbers table, exact manual
   publish commands, intro post (Vietnamese + English).
5. Commit locally. Report the local commit hash, binary location + SHA-256,
   and the manual tag/release commands for Dat.

## version-work

Build a new language version (v1.x):

1. Write the design doc `V1.x.md` first: model, API, semantics, borrow-check
   rules, what is explicitly NOT in scope.
2. Implement in the Rust compiler (`src/`), both emitters (direct ELF and
   `--emit-asm`), no libc/pthread — raw syscalls + futex like v1.2/v1.3.
3. Add Rust tests + Ferra e2e tests under `tests/` with verified outputs.
4. Re-run all gates; update docs/SPEC.md to vX.Y; bump `Cargo.toml` only after
   verification.
5. Commit locally with a clear message; report verified numbers + open items.

## bootstrap

Re-bootstrap the Ferra-written compiler:

1. Build stage-1 from `ferra-src-clean/` with the current Rust compiler.
2. Stage-1 builds stage-2; stage-2 builds stage-3.
3. Gate: stage-2 vs stage-3 byte-identical (`cmp`), keep the stage-3 file,
   fib built by both = 55 and byte-identical, wc = 4 13 75.
4. Do not treat a stage-3 result as verified if the file was cleaned up.

## dogfood

Write a real CLI tool in Ferra under `examples/`:

1. Pick a tool Ferra v1.x can actually build (file/text processing, CLI).
2. Verify it under all three compilers (Rust, clean-stage2, port-stage2)
   with byte-identical output on a real fixture.
3. Record missing features hit in `docs/DOGFOOD.md` (append, do not overwrite).
4. Commit locally when verified.

## github-push

Push a committed change to GitHub (only when Dat explicitly asks):

1. Check branch head + sync record; clean built binaries; commit locally.
2. Push changed text files only (full snapshots can fail with HTTP 413).
3. Verify the new head SHA on GitHub; append the sync record entry with
   the exact submitted paths.
4. Report the GitHub commit SHA. Never claim a release/tag was created —
   the connector cannot do that.
