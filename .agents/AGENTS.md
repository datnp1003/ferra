# Ferra — Agent Rules

Rules every agent working on Ferra must follow. Read this before touching
the repo. All Ferra docs are in English; talk to Dat in informal Vietnamese.

## 1. Verify, don't fake

- Every number you report must be measured in this run: `cargo test` count,
  `fib`, `wc`, thread/channel outputs, RSS, binary size, SHA-256.
- Re-run the gates after every phase: `cargo test`, `fib` = 55,
  `wc` = 4 13 75, traits, floats, threads_spawn = 5050, threads_mutex = 4000.
- If something fails or is unverified, say so. Never report a number you did
  not measure. Never claim a step is done when it is only partially done.
- A coordinator must independently re-run the gates itself, not just trust a
  subagent's report.

## 2. Docs in English, always

- All Ferra documentation, specs, release notes, comments in docs: English.
- Dat speaks Vietnamese in chat; deliverables stay in English.

## 3. Logo — do not touch

- Official logo is Dat's PNG: `ferra-logo-final.png`. Do not redraw it as
  SVG, do not "improve" it. Favicons are cropped from the PNG, not redrawn.

## 4. GitHub — push is separate from commit

- Commit locally after each verified task, with a clear message.
  Each task commits itself; do not sweep other tasks' files into your commit.
- **Do not push to GitHub** unless Dat explicitly asks in that turn.
  Push text files only (snapshot push); binaries (stage binaries, `release/`,
  `*.png`, `*.ico`) are git-ignored and never pushed.
- Full snapshots can fail with HTTP 413; push changed files only when needed.
- Before any push: check branch head, the sync record
  (`workspace/work/ferra-lang.muse-github-snapshot-sync.json`), clean built
  binaries, commit locally first, verify the new head SHA, append the sync
  record entry with the exact submitted paths.
- The GitHub connector has no `create_release` / `create_tag` / upload tool.
  Never claim a release was published when only the commit was pushed.
  Tag + release creation is Dat's manual step.

## 5. No Rust crates

- `Cargo.toml` has no dependencies. The Rust compiler uses only the Rust
  standard library; Ferra programs link no Rust crates.

## 6. Keep the plan current

- Update `.agents/plan.md` when a version lands, a gate changes, or the
  roadmap changes. Update `docs/INDEX.md` when a new doc is added.
- Write the design doc (`V1.x.md`) before implementing a new version.
- Bump the version (`Cargo.toml`, SPEC header) only after the
  implementation is verified, not before.

## 7. Scope discipline

- Implement what was asked, document what is explicitly NOT in scope.
- Keep Linux x86-64 working throughout; do not break existing gates to add
  a new feature.
- `/tmp` is ephemeral — never store release binaries there; use `release/`.
- Do not publish to social media without Dat's separate approval.
- Do not bid, pay, or spend anything on Dat's behalf. Do not retry
  AI-model video generation (unavailable for this account/region).
