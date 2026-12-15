# Static package index — `ferra add <name>`

Status: implemented in both compilers + verified locally
2026-12-15 (Dat approved, ecosystem wave 1 package 1/4). The
index itself lives in its own repository (`ferra-lang/registry`,
created by Dat; locally `workspace/work/ferra-ecosystem/registry`).
No language change, no manifest-format change, no version bump:
this is package-manager layer only, on top of the v3.4 git
dependencies.

## 1. Why

v3.4 gave Ferra a local file-based registry (`ferra publish`,
`ferra add <name> --version <req> [--registry <path>]`) and git
dependencies (`ferra add <name> --git <url> --tag <t>`). What was
missing is the public name → location mapping: a user who wants
the `json` package should not need to know its repository URL.
The static index is that mapping, kept as data in a git
repository instead of a server: no accounts, no upload API,
publishing is a pull request, mirroring is `git clone`.

## 2. Index format

One JSON file per package in the index repository:
`index/<name>.json`.

```json
{
  "name": "json",
  "description": "JSON parser, accessors, serialiser, and builder (flat-arena document).",
  "versions": [
    {
      "version": "0.1.0",
      "git": "https://github.com/ferra-lang/json.git",
      "tag": "v0.1.0",
      "checksum": "6bed3ad3dda9bcc1"
    }
  ]
}
```

- `name` — valid Ferra package name; matches the file name and
  the package's `ferra.toml` name.
- `description` — one line, at most 200 characters.
- `versions[].version` — strict semver `MAJOR.MINOR.PATCH` (no
  pre-release/build suffixes in index v1), unique per package,
  ascending order, immutable once published.
- `versions[].git` — `https://<host>/<path>.git` or
  `git@<host>:<path>.git`; `ferra.toml` at the repository root.
  Local forms (`file:///abs/path`, absolute paths) are accepted
  by the validator for offline mirrors/fixtures and rejected
  under `--strict` (public-index CI).
- `versions[].tag` — git tag of that version; convention
  `v<version>`.
- `versions[].checksum` — the Ferra package checksum (FNV-1a
  64-bit over the sorted file list, skipping `target/`, `.git`,
  hidden entries; docs/design/V3.4.md §4), 16 lowercase hex
  characters. `ferra publish --dry-run` prints it.

The index repository carries the validator
(`tools/validate_index.py`, standard-library Python: schema,
duplicate names, semver, URL form, tag form, checksum form) and
its tests, plus the contribution guide (PR flow, name policy,
maintainer checks incl. recomputing the checksum from the tagged
tree).

The index starts with the 19 core library packages from
`packages/` (crypto, csv, datetime, dns, encoding, gzip, http,
json, log, pg, redis, regex, smtp, text-utils, tls, ui, uuid,
websocket, xml; demos and the `diamond` workspace fixture are not
indexed). Each entry points at the package's future repository
`https://github.com/ferra-lang/<name>.git` with tag `v<version>`
and a checksum computed over the current `packages/<name>/`
tree. Those repositories do not exist yet, so core entries are
not fetchable until Dat creates them and tags the releases; the
checksum must be recomputed over each split tree (files such as
`ferra.lock` may not carry over), and inter-core path
dependencies (e.g. `http` → `json`) must switch to index/git
dependencies in the split manifests.

## 3. `ferra add` resolution

```
ferra add <name> [--index <dir>] [--version <req>]
    [--features <a,b>] [--no-default-features] [--optional]
    [--offline]
```

- `--index <dir>` selects a local index clone (plain path or
  `file://` URL; `http(s)://` is an error telling the user to
  clone first). A bare `ferra add <name>` uses the default index
  clone at `<ferra-home>/registry-index` and, when the package
  is not there, errors with the exact clone command and the
  alternative source flags.
- `--version <req>` keeps its existing meaning (caret/exact
  requirement); without it, the highest indexed version wins.
  `--version` *without* `--index` still means the v3.4 local
  registry — unchanged behaviour.
- Exactly one source kind: `--path`, `--git`, `--registry`,
  `--index` (or none = default index).
- Resolution writes a pinned git dependency, so fetching,
  caching, lockfile recording and `--offline` are exactly the
  v3.4 git-dependency behaviour:

  ```toml
  whisper = { git = "/path/or/url", tag = "v0.1.0", version = "^0.1.0" }
  ```

- The Rust compiler verifies the indexed repository + tag with
  `git ls-remote` before editing (skipped under `--offline`,
  with a note), exactly like `ferra add --git`. The
  Ferra-written compiler cannot spawn git, so it adds the entry
  unverified with a note — the same documented divergence as
  `--git`. Both print the resolved version, URL, tag and indexed
  checksum.
- Feature flags (`--features` etc.) are appended to the entry
  and validated at build time, like git dependencies (the
  target manifest is not fetched by `add`).

Implementation: `read_static_index` / `parse_static_index` /
`pick_static_version` / `index_dir` / `default_index` in
`src/registry.rs` (using the existing hand-rolled `src/json.rs`);
`registry_read_static_index` / `registry_pick_static_version` /
`registry_index_dir` / `registry_default_index` in
`ferra-src-clean/registry_registry.fer` (using `json_json.fer`,
newly `mod`ed there); the `cmd_add` / `driver_cmd_add` branches
and help text in both drivers. The readers check what
resolution relies on (name match, non-empty versions, semver,
duplicate versions, checksum form, non-empty git/tag); the
index repository's validator is stricter.

## 4. Verification (2026-12-15)

- Index repository: `validate_index.py --strict` →
  `OK: 19 package(s), 19 version(s)`; validator unit tests
  14/14 (`python3 -m unittest discover -s tests`).
- Rust: unit tests `static_index_parse_and_pick` +
  `static_index_rejects_malformed_entries`; e2e
  `static_index_add_and_build` in `tests/registry_e2e.rs`
  (local git repo + local index fixture → `ferra add --index`
  → build → run `whispered`; lockfile checksum equals the
  indexed checksum; unknown package errors; bare add via
  `<ferra-home>/registry-index`).
- Ferra-written compiler: `test_registry.fer` case 12
  (`static-index`) — 12/12 passed under the Rust compiler;
  stage-1 `add --index` + build + run against the same fixture,
  and bare add via `./.ferra/registry-index`.
- Gate fixture (manual, both compilers): hello project +
  `ferra add whisper --index <fixture>` → builds and prints
  `hello from whisper`; `ferra.lock` records
  `source = "git+…@v0.1.0"` and the indexed checksum.
- Full gates (2026-12-15): unit 560/560 (2 new); integration
  dns 2 / http 9 / json 2 / lsp 17 / regex 2 / registry 8
  (1 new) / tls 23 / ui 9 passed (`--test-threads=1`); crypto
  10/12 (`crypto_basic`/`_asm` OOM on the shared host,
  pre-existing, same as v4.8/v4.9 runs); fib 55 under the Rust
  compiler and under stage3; re-bootstrap stage2 == stage3
  byte-identical, 6,818,896 bytes, SHA-256 `afb79b37…`,
  `ferra 4.9.0`.

## 5. Explicitly not in scope / known limits

- **No checksum enforcement at fetch time.** The indexed
  checksum is printed by `add` and the fetched tree's checksum
  is recorded in `ferra.lock`, so a mismatch is reviewable, but
  the build does not compare them. Enforcing it needs the
  expected checksum in the manifest or lockfile resolution —
  future work.
- **No remote index fetching.** The index is a local clone;
  updating it is `git pull` in the clone. No HTTP client is
  added to the compiler for this.
- **No yank/remove, no pre-release versions, no sub-directory
  packages** (the package must be at its repository root) in
  index v1.
- **Core entries are not fetchable yet** (see §2): per-package
  repositories, tags, checksum recomputation and manifest
  dependency switches are Dat's/repo-split steps.
- The Ferra-written compiler's default ferra home is `./.ferra`
  (no environment access), so its default index is
  `./.ferra/registry-index` unless `--index` is given — the
  same pre-existing divergence as the local registry default.
