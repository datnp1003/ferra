# Port v2.0 (package manager) into the Ferra-written compiler

> Status: **gap assessment only — not implemented** (2026-12-09).
> Base lineage: `ferra-src-clean/` (v1.3 port, commit `5e876ad`).
> Rust compiler: v2.0.0 feature-complete (`src/manifest.rs`,
> `src/resolve.rs`, `src/lockfile.rs`, project loader in
> `src/modules.rs`, project CLI in `src/main.rs`; SPEC v2.0 §8.1).
> All docs in English. Nothing committed, nothing pushed to GitHub.
> `docs/releases/RELEASE-v2.0.md`, `release/` binaries, `docs/design/FEROS.md` (untracked),
> and `ferra-logo-final.png` were not touched.

## 0. Baseline (measured in this run)

| Check | Result |
|---|---|
| `cargo test` | **326/326 pass** (verified in this run; `passed=326 failed=0`) |
| Local HEAD | `37189d2` (v2.0.0 release prep incl. LSP + formatter); `cd7ac61` is its parent. The brief's "HEAD cd7ac61" is one commit stale — the tree has one further local commit. |
| `ferra-src-clean/port-stage2 --version` | `ferra 1.3.0` |
| `ferra-src-clean/clean-stage2 --version` | `ferra 1.2.0` |
| `port-stage2 build tests/fib.fer` | `55` |
| `git status` | `M docs/design/WINDOWS-MACOS.md`, untracked `docs/design/FEROS.md`, `editors/` — no `src/` or `ferra-src-clean/` modifications. The v2.0 Rust tree is committed; the Ferra tree is at the v1.3 port. |

### 0.1 Method

For every feature below: (a) what the Rust compiler does, with file +
function + exact error strings; (b) what the Ferra-written compiler does
today, verified by reading the Ferra source and, where a claim was
uncertain, by compiling/running a probe with `port-stage2` (probes in
`/tmp/ferra-probes/`, §0.4); (c) the exact Ferra files/functions that
must change. Gaps are labelled `G01…` and indexed in Appendix A.

Headline result: **the Ferra-written compiler has zero package-manager
support.** It is a single-file compiler: `driver.fer` requires a `.fer`
argument, `modules_loader.fer` merges one `mod` tree with no package
concept, the `Program` struct carries no package field, and the only
filesystem functions the language exposes are `std::fs::read_to_string` /
`write` / `write_bytes` / `set_executable` and `std::env::args`. The port
is therefore a full vertical slice through every layer — three new
compiler modules (manifest, resolve, lockfile), a loader rewrite
(mangling + a whole-AST reference rewriter), type-checker package
rules, a new CLI, and three new `std` functions that must land in the
Rust compiler first — plus the driver version string.

### 0.2 What is NOT needed

- No lexer change. `ferra.toml` is data, parsed by Ferra string code,
  not by the Ferra lexer; `pkg::item` paths already lex and parse.
- No borrow-checker semantic change (G39): the borrow checker names
  only local variables in its diagnostics, and mangled names are opaque
  strings to it. Its `spawn`/`channel` arms from the v1.2/v1.3 port
  already treat `spawn`'s first argument as a name.
- No IR semantic change (G36, G40): generic monomorphization already
  suffixes the (mangled) base name, and `main` is looked up by the
  literal name `main`, which the mangling exception preserves.
- No `--emit-asm` mirror: the Ferra driver rejects `--emit-asm`
  (`driver.fer`, `--emit-asm` arm), so the Rust `--emit-asm` path has no
  Ferra counterpart. Only the direct-ELF path is ported.
- No `--target` flag: the Ferra driver has no `--target` at all, so the
  Windows project-mode target (`target/<name>.exe`, docs/design/V2.0.md §6.2) stays
  Rust-compiler-only. Do not add it opportunistically in this port.
- No `ferra fmt` / `ferra lsp` in the Ferra driver (G51): both are
  Rust-compiler-only commands with no Ferra counterpart; they are out
  of scope for this port, not a gap to close here.
- No `src/*.rs` change for the package semantics themselves: the Rust
  side is complete for v2.0. The **only** Rust-side work this port
  needs is three new `std` functions (G01–G03) — a prerequisite, not a
  redesign.
- No change to the compiler's own language subset: the Ferra compiler
  source is compiled by the Rust compiler into stage-1, so it may use
  any v2.0 feature; it just does not need to (it uses no packages
  itself — the compiler's own sources stay single-file `mod` trees).

### 0.3 Discrepancy found in docs/SPEC.md (not a gap, flag for the coordinator)

docs/SPEC.md:289 says a version requirement is "`^x.y.z` (caret), `=x.y.z`
(exact), or absent (means caret)". That contradicts docs/design/V2.0.md §4.3 ("(absent)
| Any version") and the implementation (`Dependency.version` is
`Option<VersionReq>`; `None` is skipped by `check_requirements` in
`src/resolve.rs`, and the `VersionReq::parse` bare form is caret while
an absent `version` key means "any version"). docs/SPEC.md:289 should say
"absent (any version)". The Ferra port must implement the docs/design/V2.0.md /
Rust behaviour (absent = any), not the SPEC sentence.

### 0.4 Probes run in this assessment (all with `port-stage2`)

| Probe | Result | Conclusion |
|---|---|---|
| `text_utils::Config` in type position | `error: unknown type 'text_utils::Config'` — a typecheck error, not a parse error | `parse_type` already accepts `::` paths (Ferra `parser_parser.fer:1115` uses `parse_path`). docs/design/V2.0.md §10 Q1 answered YES for the Ferra parser too. |
| `fn show_it<T: text_utils::Printable>` | `error: expected '>', found '::' at probe_bound.fer:2:25` | Trait bounds do NOT accept `::` — G37. Same error the Rust compiler gave before its Phase 5 fix. |
| `impl text_utils::Printable for i32` | `error: unknown trait 'text_utils::Printable' in 'impl ...'` — a typecheck error | Qualified trait in `impl` position parses — G38, no parser change. |
| `s.lines()`, `s.split(",")` | `check` passes | Both exist; usable for the TOML parser. |
| `std::fs::read_dir(".")` | `error: unknown function 'std::fs::read_dir'` | No directory listing — G02. |
| `std::env::current_dir()` | `error: unknown function 'std::env::current_dir'` | No cwd query — G03. |
| `std::fs::write("out.txt", "hi")` | `check` passes | Text file writing exists; lockfile + `new`/`init`/`add` can write. |
| `c as i32 - 48` digit loop, `i64` literal | Builds and prints `123`, `-1`, `1234567890123` | Hand-written integer parsing works; no `str::parse` needed. |
| `s.parse()`, `v.sort()`, `c.is_ascii_digit()` | `error: no method 'parse' / 'sort' / 'is_ascii_digit' for this type` (the error itself enumerates the full method inventory) | No string-to-int parse, no `Vec::sort`, no char digit test — all must be hand-written (G07, G14). |

## 1. New `std` functions — Rust-side prerequisite

The Ferra language, as the compiler exposes it, has exactly five
path-callable `std` functions (`src/typecheck.rs` arms, each also
mirrored in `src/elf.rs` / `src/codegen.rs` runtime helpers):

- `std::fs::read_to_string(path: &str) -> Result<String, String>`
  (`typecheck.rs:3524`), `std::fs::write(path, content)` (`:3550`,
  `-> Result<(), String>`), `std::fs::write_bytes(path, bytes)` (`:3584`),
  `std::fs::set_executable(path)` (`:3622`), `std::env::args()`
  (plus the v1.2/v1.3 `std::thread::spawn` / `std::sync::mpsc::channel`).

There is no `read_dir`, no `create_dir` / `create_dir_all`, no
`current_dir`, no `canonicalize`, no `exists`, no `metadata` — verified
by grep over `src/*.rs` for those names as Ferra-callable functions
(the `create_dir_all` hits in `src/modules.rs` / `src/main.rs` are the
Rust compiler's own host-side calls, not language surface) and by the
`read_dir` / `current_dir` probes above. The project CLI cannot be
written in Ferra without three of them.

### Gaps

- **G01** — New `std::fs::create_dir_all(path: &str) -> Result<(), String>`
  in the Rust compiler (`src/typecheck.rs` arm + `src/elf.rs` runtime
  helper using the `mkdir` syscall, mirroring `set_executable`'s shape),
  so the Ferra driver can create `hello/src/`, `target/`, and member
  directories for `ferra new` / `init` and project builds. The Ferra
  side cannot work around this: Ferra has no process spawning
  (`driver.fer` header) and no shell-out, so there is no "call `mkdir`"
  fallback. This is a Rust-side change, but it is on this port's
  critical path: stage-1 must be rebuilt from a Rust compiler that
  knows the new function before any Ferra project-mode code can even
  be compiled. Suggested signature follows `std::fs::write` (path
  `&str`, `Result<(), String>`), creating parents like Rust's
  `fs::create_dir_all` (the Rust CLI uses it at `main.rs:992` for
  `target/`).
- **G02** — New `std::fs::read_dir(path: &str) -> Result<Vec<String>, String>`
  in the Rust compiler, so the Ferra resolver can expand workspace
  globs (`crates/*`, `src/resolve.rs:expand_workspace_members`, which
  does `fs::read_dir` + sort). The return shape (names only, or
  full paths — decide at implementation time and record it; the Rust
  side returns `PathBuf`s, the Ferra side needs strings) must be fixed
  before the Ferra workspace code is written. Without it, `[workspace]
  members` with a `*` glob is unimplementable in Ferra; literal member
  paths would still work.
- **G03** — New `std::env::current_dir() -> Result<String, String>` (or
  `String`, panicking on failure — decide and record; the Rust CLI uses
  `std::env::current_dir()` at `main.rs:570` and propagates the error)
  in the Rust compiler, so the Ferra driver can do the manifest
  walk-up (`discover_manifest`, `src/main.rs:557`). Without it, project
  mode can only work with an explicit `--manifest-path`.
- **G04** — No `fs::canonicalize` in Ferra, and none can be added
  cheaply as a pure Ferra function (it needs symlink resolution). The
  Rust resolver canonicalizes every dependency directory
  (`src/resolve.rs`, `Walker::visit`: `fs::canonicalize(&manifest.dir)`)
  and keys identity on the canonical path, so two spellings of one
  directory (`../text-utils` vs `./../text-utils`) load once
  (test `same_package_two_spellings_loads_once`). The Ferra port must
  implement **lexical** path normalization instead: collapse `.`
  segments, resolve `..` segments against the preceding segment
  (string code, using the existing `loader_dir_of` / `loader_file_name`
  byte-scan style in `modules_loader.fer`), and join with `/`. That
  covers the two-spellings case but **cannot** see through symlinks:
  a symlinked module or dependency directory escaping its package
  will not be detected (see G22), and two different symlink spellings
  of one directory will load twice. Record the limitation in the port
  doc; do not claim canonical-path identity. The normalization helper
  belongs in the new resolver module (G09) and is shared by the
  lockfile `source` computation (G15), which the Rust side computes
  from canonical directories via `relative_path` (`src/resolve.rs`).

### P0 implementation notes (verified 2026-12-09)

Decisions (recorded here so P1–P8 code can rely on them):

- `create_dir_all`: mkdir -p, mode 0o755, SYS_mkdir = 83. An
  existing directory is `Ok`; an existing **file** is `Err`
  (checked with SYS_newfstatat = 262, AT_FDCWD = -100, `st_mode`
  u32 at offset 24 of `struct stat`, S_ISDIR =
  `(mode & 0xF000) == 0x4000`, stat buffer via `ferra_alloc(144)`).
  Intermediate prefixes treat EEXIST as `Ok` (a file in the middle
  fails later with ENOTDIR on the final mkdir). Matches Rust
  `fs::create_dir_all`.
- `read_dir`: entry **names only** (not full paths), filesystem
  order (the caller sorts when needed — the resolver does), `.` and
  `..` excluded, via SYS_getdents64 = 217, O_RDONLY|O_DIRECTORY =
  65536, 4096-byte dent buffer, `linux_dirent64` =
  `{d_ino:8, d_off:8, d_reclen:u16 @ 16, d_type:u8 @ 18, d_name @ 19}`.
  The Vec lives in callee-saved %rbx.
- `current_dir`: `Result<String, String>` (not a bare `String`),
  SYS_getcwd = 79 into a 4096-byte buffer.
- Error strings (both emitters): "cannot create directory",
  "cannot read directory", "cannot get current directory".
- Windows/macOS: all three helpers return `Err` with the same
  message (no Win32 directory API is imported; the Ferra-written
  compiler has no Windows target). Documented limitation.
- docs/SPEC.md:289 fixed as flagged in §0.3: absent version requirement
  is "any version", not "means caret" (matches docs/design/V2.0.md §4.3 and the
  Rust implementation, where `Dependency.version` is
  `Option<VersionReq>` and `None` = any version).

Borrowck — a new std function must be added to **three hardcoded
lists in both compilers**, or the Ferra compiler miscompiles or
panics: `bc_expr_ty_call` (return-type reconstruction),
`bc_expr_borrow_of` (origins — these return owned values), and the
call case of `bc_check_expr` (arguments are `Read`). In the Rust
compiler these are `expr_ty`, `borrow_of`, and the call case of
`check_expr` in `src/borrowck.rs`. Without the entries,
`bc_expr_ty` returns -1 for the call, a `match` on its `Result`
never declares the binding in the borrowck, `&names` is then
reported as a reference to a temporary, a `for` loop over it
panics the compiler at compile time ("index out of bounds" in
borrowck) or miscompiles to a binary that panics at runtime. Found
by bisecting with `--stop-after-typecheck` /
`--stop-after-borrowck` (typecheck passes, borrowck panics).

For-loop rule (pre-existing design, both compilers): `for v in
&vec` with a non-`Copy` element type is **rejected** ("cannot move
out of borrowed content" from `check_for_iter`) because the loop
variable holds the element by value. Iterate a `Vec<String>` by
index (`while i < names.len() { ... names[i] ... }`) instead. The
P0 fixture `tests/fs_dirs.fer` does this. Note the Rust compiler
used to accept the for-loop shape over a `read_dir` result only
because its borrowck could not see the call's type (`Ty::Error`
leniency); with the borrowck entries added, both compilers reject
it consistently.

`--emit-asm` (`src/codegen.rs`) is **not** optional: it emits all
runtime helpers unconditionally (test `runtime_helpers_are_emitted`
asserts every label), so the three helpers got AT&T-syntax mirrors
there too (libc `malloc`/`free` instead of `ferra_alloc`/
`ferra_free`; the `read_dir` asm adds `sub $8, %rsp` after the
`push %rbx` to keep the stack 16-aligned for libc calls), plus the
three rodata strings and a new test `fs_dirs_emit_runtime_calls`.
Pre-existing bug spotted, **not** fixed here: the asm rodata says
`.quad 22` for "cannot set executable", which is 21 bytes — the
`--emit-asm` `Err` payload for `set_executable` carries one trailing
NUL byte. (The ELF path uses the slice length and is correct.)

Verification (2026-12-09): Rust `cargo test` **329 total (320 +
9), 0 failed** (326 baseline + 2 new tests + 1 new asm test);
stage-1 rebuilt from the real tree reports `ferra 1.3.0` and the
probe + `tests/fs_dirs.fer` print `mkdir ok`, `mkdir again ok`,
`entries: 2`, `has hello.txt: true`, `has c: true`,
`missing err: cannot read directory`,
`mkdir file err: cannot create directory`, `cwd: <dir>`; gates
under stage-1: fib 55, wc 4 13 75, traits/floats byte-identical to
Rust-built binaries, threads spawn 5050 / mutex 4000, channels
mpsc 1000 / pipeline 110. The `--emit-asm` output assembles and
links (the driver produces a runnable ELF) and runs the fixture
with the same output. Note: the real-tree `cargo test` at the time
also showed 2 failures in `tests::mac_imports_exact` /
`tests::mac_stub_helper_bytes` — the parallel macOS coordinator's
in-progress Mach-O tests (off-by-one in their test's slice
indexing, `src/main.rs:3553`), unrelated to P0; the /tmp scratch
tree (HEAD `dad4773` + P0 only) was 329/329 green.

## 2. TOML-subset parser + manifest model

### Rust behaviour

- `src/manifest.rs`, `parse_manifest_text` (~660) → `parse_sections`
  (~480): line-based, `#` comments stripped outside strings
  (`strip_comment`), sections `[package]` / `[dependencies]` / `[lib]`
  / `[[bin]]` / `[workspace]` only — any other section is
  `error: invalid ferra.toml at <path>:<line>: unknown section '[registry]'`;
  duplicate sections and duplicate keys are errors naming the key;
  a key/value line before any section is an error; dotted keys are
  rejected (`dotted keys (e.g. 'a.b = 1') are not supported`); values
  are double-quoted strings (escapes `\n \t \r \\ \"`, anything else
  is `unsupported escape '\x' in string`), arrays of double-quoted
  strings (multi-line arrays are joined by the caller), or inline
  tables **only** as dependency values (`inline tables are only allowed
  as dependency values in [dependencies]`). Every failure is
  `error: invalid ferra.toml at <path>:<line>: <reason>` with a line
  number. `parse_value` (~340) rejects anything else with
  `unsupported value '...': only double-quoted strings, arrays of strings, and inline tables are supported`.
- `parse_manifest_text` then validates per section (`check_keys`):
  `[package]` allows `name version edition ferra authors description`
  only (`unknown key 'versoin' in [package]`); `name`/`version` are
  required (`missing required field 'version' in [package]`);
  `validate_package_name` (~270): `[a-z][a-z0-9_-]*`, ≤ 64 chars, else
  `error: invalid package name 'Text_Utils' in ferra.toml at ../text-utils/ferra.toml:2: package names must start with a lowercase letter and contain only lowercase letters, digits, '-' and '_'`;
  `std` is reserved (`error: package name 'std' is reserved in ferra.toml at ...:2`).
  `Version::parse` (~40): strict `MAJOR.MINOR.PATCH`, all numeric, else
  `error: invalid ferra.toml at ...: version '1.2' is not valid semver MAJOR.MINOR.PATCH`;
  `-`/`+` gives `error: version '1.0.0-alpha' in ferra.toml at ...: prerelease versions are not supported in v2.0`.
  Dependency entries must be inline tables (`dependency 'x' must be an inline table, e.g. 'x = { path = "../x" }'`),
  `path` is required (`dependency 'x' requires a 'path'`), any other key
  is `error: unsupported dependency key 'git' for 'text-utils' in ferra.toml at <path>:<line>: only 'path' and 'version' are supported in v2.0`.
  `[lib] name` / `[[bin]] name` must be valid identifiers after `-`→`_`
  (`invalid library name '...'`, `invalid binary name '...'`).
  `[workspace]` requires `members` (`[workspace] requires 'members'`,
  `key 'members' must be an array of strings`). A manifest with neither
  `[package]` nor `[workspace]` is `missing [package] section`.
- `Manifest::bin_targets` (~230): no `[lib]` and no `[[bin]]` → one
  implicit bin `(normalized_name, "src/main.fer")`; `[[bin]]` without
  `path` defaults to `src/bin/<name>.fer`; `[lib]` defaults to
  `src/lib.fer`. `lib_name` / `lib_path` apply the same defaults.
- `VersionReq::parse` (~110): `=x.y.z` exact, `^x.y.z` caret, bare
  `x.y.z` caret (text rewritten to `^x.y.z`); anything else is
  `error: unsupported version requirement '~1.2.3' for 'text-utils' in ferra.toml at <path>:<line>: supported forms are '^x.y.z', '=x.y.z', 'x.y.z' (caret), or no version (any)`.
  `range()` (~150): exact → `[v, v+patch]`; caret → `[v, major+1.0.0)`
  / `[v, 0.minor+1.0)` / `[v, 0.0.patch+1)` by leftmost non-zero
  component. `satisfies` is `lo <= v < hi`; `overlaps` is interval
  intersection. `Version::parse_partial` (~70) accepts `"1"`, `"1.3"`,
  `"1.3.2"` for the `[package] ferra` field.
- `check_compiler_compat` (~1000): edition != `"1"` →
  `error: package 'app' requires edition 2, but this compiler supports edition 1`;
  `ferra` minimum with caret semantics, only the lower bound enforced
  (`cur < lo` → `error: package 'app' requires ferra >= 1.3.0, but this compiler is ferra 1.2.0`).
  A newer compiler is never an error (§7).

### Ferra compiler today — absent, but the raw material exists

- No TOML parsing anywhere in `ferra-src-clean/` (grep for `ferra.toml`
  returns nothing outside this assessment's probes). No manifest type.
- Present and reusable: `String` methods `.lines()`, `.split()`,
  `.starts_with()`, `.ends_with()`, `.contains()`, `.find()`,
  `.trim()` / `.trim_start()` / `.trim_end()` (enumerated by the
  "no method" probe error); byte indexing `s[i]` and `s.len()`
  (used by `loader_dir_of`, `modules_loader.fer`); `format!` string
  building; `Vec<String>` / `Vec<i32>` arenas; `HashMap` with
  `.insert()` / `.get()` / `.contains()` / `.remove()` / `.keys()`
  (used in `types_ty.fer`, `ir_lower.fer`); `char as i32` casts and
  `i64` (verified by the `probe_charcast` probe: hand-rolled digit
  parsing works). Absent and needed: no `str::parse`, no `Vec::sort`,
  no `char::is_ascii_digit` (probe-verified) — all three must be
  hand-written loops.
- `parser_parser.fer:1115` (`parse_type`) already accepts `::` paths,
  so the manifest parser does not need the Ferra lexer/parser at all:
  it is plain string code over `String::lines()`.

### Gaps

- **G05** — New file `manifest_manifest.fer` (following the
  `<area>_<module>.fer` flat naming of `modules_loader.fer`): the
  TOML-subset parser. Line-based, over `content.lines()` (note:
  `String::lines()` semantics — trailing newline, `\r\n` handling —
  must be verified against the Rust `str::lines()` behaviour the
  tests assume; if `.lines()` strips `\r`, say so, else strip it in
  the parser). Must implement, in order: `strip_comment` (track
  in-string state + `\\` escapes, exactly like `manifest.rs`), section
  headers (`[x]` / `[[bin]]`, malformed-header errors), key/value
  split on the first `=` (dotted-key rejection), multi-line array
  joining, `parse_quoted` with the five escapes and the
  `unsupported escape` / `unterminated string` errors, inline-table
  parsing (comma-split, `key = "value"` only), duplicate
  section/key detection, and the `error: invalid ferra.toml at
  <path>:<line>: <reason>` shape with 1-based line numbers on every
  failure. This is the largest single block of new Ferra string code
  in the port; write it against the Rust unit tests in
  `src/manifest.rs` (17 tests) as the oracle, ported as Ferra driver
  cases (G52).
- **G06** — `manifest_manifest.fer`: the `Manifest` model + validation.
  A struct (or parallel `Vec`s, following the `Program`/`ProgramInfo`
  flat style) holding name, version (3× `i32`/`i64`), edition,
  `ferra`, authors, description, dependencies (name/path/req/line),
  lib (name/path), bins, workspace members, `has_package`, path/dir,
  `package_line`. Implement `validate_package_name` (first char
  lowercase ASCII, rest lowercase/digit/`-`/`_`, length ≤ 64, `std`
  reserved — all byte checks via `c as i32` ranges, since there is no
  `is_ascii_*`), `normalize_name` (`-` → `_`, a char loop or
  `to_lowercase` is **not** a substitute — normalization is hyphens
  only), `bin_targets` / `lib_name` / `lib_path` defaults (§2.5),
  `check_keys` per section, `req_str` missing-field errors, and the
  `[lib]`/`[[bin]]` identifier validation. The `Manifest.dir` /
  `path` fields must be carried through: resolution error messages
  name the manifest path (`app/ferra.toml:8`).
- **G07** — `manifest_manifest.fer`: `Version` (3 ints) +
  `VersionReq` (kind 0 = caret / 1 = exact, version, original text)
  with `parse` (strict 3-part numeric; prerelease error; note the
  bare form's text is rewritten to `^x.y.z`, which the mismatch
  error prints — `src/resolve.rs` `check_requirements` formats
  `req.text`), `range` (caret leftmost-non-zero rule), `satisfies`,
  `overlaps`. Integer parsing is the hand-rolled digit loop verified
  by `probe_charcast`; version components are `i32`/`i64` (Rust uses
  `u64` — no realistic version overflows `i32`, but record the type
  choice). Also `parse_partial` for the `ferra` field (`"1"`, `"1.3"`).
  Note the docs/SPEC.md:289 discrepancy (§0.3): absent `version` key =
  any version, not caret.
- **G08** — `manifest_manifest.fer`: `check_compiler_compat(manifest,
  compiler_version)` — edition check first, then the `ferra` minimum
  with caret lower-bound only (`cur < lo` errors; newer is fine),
  with the exact Rust messages. The compiler version string comes
  from `driver_version()` (G49) — after the sync it is `"ferra 2.0.0"`,
  and the compat check must parse the `"2.0.0"` out of it (or take a
  separate version constant; decide at implementation time, do not
  parse the display string ad hoc in two places).

### P1 implementation notes (verified 2026-12-09)

New files: `ferra-src-clean/manifest_manifest.fer` (~1450 lines) and
`ferra-src-clean/test_manifest.fer` (43 cases, `mod manifest_manifest;`,
PASS/FAIL per case, exits 0/1). No `src/*.rs` changes in P1. No loader,
CLI, or driver changes yet — the module is tested standalone.

What it contains (faithful port of Rust `src/manifest.rs`):
`ManifestVersion` / `ManifestReq` (caret/exact, `lo`/`hi`/`satisfies`/
`overlaps`, caret leftmost-non-zero rule), `Manifest` with flat parallel
vecs (deps in `dep_*`, `[[bin]]` in `bin_*`, absent optionals as empty
strings + `has_*` flags), the line-based TOML-subset parser
(`parse_sections` into flat section/entry/item/table arenas,
multi-line arrays joined by the caller, `#` comments stripped outside
strings), validation in Rust order (check_keys, then name/version,
then edition/ferra/authors/description, deps, lib, bins, workspace),
and `check_compiler_compat` (edition first, then `ferra` minimum with
caret lower-bound only). All error strings byte-identical to the Rust
implementation, including 1-based line numbers; the 17 Rust
`src/manifest.rs` unit tests are covered (4 with exact full-string
comparison) plus 26 Ferra-side extras (req text rewriting,
parse_partial, multi-line arrays, comments in strings, escapes,
duplicate sections, dotted keys, keys before any section, missing
`[package]`, inline-table/array shape errors, `[[bin]]`/lib name
validation, dependency/workspace shape errors, edition/`ferra`
validation, `dir` computation, `parse_file` on a real file + a missing
file). `bin_targets` uses the RAW bin name in the default path
(`src/bin/<name>.fer`, not normalized); `lib_name` normalizes.

Representation rules (flat-arena style, as in the rest of the
compiler): parse into separate local `Vec`s passed as `&mut` params,
build the `Manifest` once at the end by whole-field assignment
(a struct's `Vec` fields cannot be pushed to). Version components
are `i32`, not Rust's `u64` (huge components wrap instead of
erroring). Known divergences: `manifest_parse_file` cannot reproduce
the OS error text in `error: cannot read <path>: <os error>` (Ferra
runtime only reports "cannot open file" / "cannot read file").

Error reporting follows the `LexResult` / `ParseResult` /
`BorrowckResult` idiom: codegen v0.1 only allows single-slot `Result`
payloads (`i32`/`bool`/`f64`/`String`/`Box`/`Vec`/slice/`&T`/user
enum/`()` — `src/ir.rs` `check_enum_payload`), so a struct or a tuple
CANNOT be a `Result` payload. Fallible helpers return a plain
`(ok, ...)` tuple — `(bool, ManifestVersion)`, `(bool, i32, String)`
where the `String` is the value on success and the error message on
failure — and `manifest_parse_text` / `manifest_parse_file` return
the `Manifest` itself, with `ok == false` and `err` set on failure.
`Result<(), String>` and `Result<i32, String>` are fine. Unwrap a
`Result` inside `parse_text` with a `match` whose `Err` arm returns
`manifest_failed(...)`.

Ferra miscompiles found while testing P1 — all SILENT (the compiler
accepts the code and produces a binary that reads garbage or
misbehaves; no error, no panic). These rules are load-bearing for
every later phase (also recorded in the header of
`manifest_manifest.fer`):
- Never take `&` of a struct field (`&s.name`, owned or behind
  `&S`): the `&str` gets a garbage pointer AND length (observed len
  140723708725776 — it dumped process memory). Copy the field to a
  local `String` first (`format!("{}", s.name)`) and take `&` of
  that. (`format!("{}", s.name)` and `s.name.len()` are fine; `&` of
  a local `String`, a `Vec` element, or a temporary is fine.)
- Never take `&` of a variable bound by a match pattern
  (`Ok(text) => { ... &text ... }`): same miscompile (it surfaced as
  a bogus "unknown variable" error at a distant line). Copy to a
  `let` first (`let t = format!("{}", text); ... &t ...`).
- Never take `&` of a `&str`-typed binding: string literals bind as
  `&str` (`let v: String = "x"` is a type error), so `&lit_binding`
  is `&&str`, accepted but miscompiled the same way (right length,
  garbage data). Pass the binding directly instead.
- Never destructure a tuple (`let (a, b) = call()` — or `let (a, b)
  = tuple_var`): the Ferra-written compiler mis-types the
  surrounding code when a module function does this (bogus "unknown
  variable `ok0`" / "cannot index a value of type `bool`" errors at
  distant lines; the existing compiler modules never use the shape).
  Bind the call result and use field access instead
  (`let r = call(...); ... r.0 ... r.1 ...`). Destructuring works in
  single-file mode and in the Rust compiler — it is the Ferra-written
  compiler's `mod` loading that breaks it. (Bisected with minimal
  probes: a one-function lib with `split` + a tuple-returning helper
  + destructuring fails under stage-1 via `mod`, works single-file
  and works with field access.)
- Tuples have NO partial moves: moving one field out (`let x = t.0;`)
  forbids any later use of `t`. Read all `Copy` fields before moving
  a `String`/struct field out, or use the fields directly at the use
  sites (`bt.0.len()`, `bt.0[0]`). (Structs DO allow partial moves:
  `dep_req_text.push(dep_req.text)` is fine.)
- `String` methods (`push` / `push_str`) do NOT work through a `&mut
  String` receiver (the Rust typechecker checks `bt != Ty::String`
  without stripping refs) — string results must be RETURNED by value,
  never passed out through `&mut`. (`Vec::push` DOES work through
  `&mut Vec`.) This corrects the P0 note that claimed string
  out-parameters could be append-only via `push_str`; that was never
  actually verified for `&mut String`.
- A value-position `match` whose `Err` arm diverges (`return ...`)
  is rejected by the Ferra-written typechecker ("match arms have
  different types: `i32` vs `()`" — it does not treat `return` as
  diverging, unlike the Rust compiler). Use the statement form
  instead (`let mut x: i32 = -1; match ... { Ok(e) => { x = e; },
  Err(e) => { return ...; } }`).
- Formatting a `char` VARIABLE with `{}` prints its code point as a
  number (`'x'` -> `120`); only a char LITERAL in `format!` prints
  the character (`println!`/`eprintln!` always print the code).
  Convert a char variable to a 1-char `String` with `push` before
  formatting it.
- Indexing a `Vec` out of bounds segfaults (no message) — never index
  a failed manifest's (empty) vecs; the driver guards every index
  behind an `ok` check (`&&`/`||` DO short-circuit).

Verification (2026-12-09): `cargo test` 329 + 9 passed, 0 failed;
`ferra-src-clean/test_manifest.fer` **43 passed, 0 failed under the
Rust compiler AND under stage-1** (`/tmp/stage1-p1`, `ferra 1.3.0`,
rebuilt from the current tree); gates under stage-1 byte-identical to
Rust-built binaries — fib 55, wc 4 13 75, traits + floats identical,
threads spawn 5050 / mutex 4000, channels mpsc 1000 / pipeline 110,
`tests/fs_dirs.fer` all 8 expected lines. `src/elf.rs` P0 changes are
now committed in `0f21c25` (macOS commit); the other P0 `src/` files
remain uncommitted in the working tree.



## 3. Resolution + lockfile

### Rust behaviour

- `src/resolve.rs`, `resolve(root_manifest_path, lockfile_dir)` (~300):
  a `Walker` with `visited: HashMap<canonical dir, idx>`,
  `by_name`, `by_normalized`, `as_written`, DFS `stack`, `requirers`,
  `packages` (post-order push = topological, dependencies first).
  Per visit: parse the manifest (invalid manifest → §2.2 error);
  virtual manifest (no `[package]`) →
  `error: invalid ferra.toml at <path>: manifest has no [package] section; a dependency must be a package`;
  already-visited → return (requirements re-checked later);
  on-stack → `error: circular package dependency: app -> b -> app`
  (chain from the stack position, names joined with ` -> `);
  same original name at a different canonical dir →
  `error: package 'd' is provided by two different paths: ../d1 and ../d2; rename one of them`
  (paths as written by each requirer);
  same normalized name from different original names →
  `error: duplicate package name 'text_utils': packages 'text-utils' and 'text_utils' normalize to the same name; rename one of them`;
  `check_compiler_compat` per package; then per dependency in manifest
  order: `manifest.dir.join(path)` must exist, else
  `error: cannot find dependency 'text-utils' (looked for ../text-utils) declared in ferra.toml at app/ferra.toml:8`
  (path as written, manifest path + dep line); must contain a
  `ferra.toml`, else
  `error: dependency 'text-utils' at ../text-utils has no ferra.toml; a dependency must be a package (see docs/design/V2.0.md §2.1)`;
  canonical dir == own dir →
  `error: package 'app' depends on itself`.
  After the walk, `check_requirements`: conflict first — any two
  requirers' requirements with no overlap →
  `error: version conflict for package 'd': 'b' requires d ^0.1.0, but 'c' requires d ^0.2.0`
  + second line `  (no single version of 'd' can satisfy both requirements; v2.0 allows only one version of a package per build)`;
  then per-edge, in requirer order →
  `error: package 'app' requires 'text-utils' ^0.2.0, but ../text-utils is version 0.1.0`
  (path as written by the requirer). `source` is `"path+"` +
  `relative_path(lockfile_dir, canonical dir)` (`.` for the root).
  `display_path` relativizes manifest paths against the cwd for
  error messages.
- `src/resolve.rs`, `expand_workspace_members` (~360): `**` / `?` →
  `error: unsupported workspace member pattern '...': only a single-segment '*' glob is supported in v2.0`;
  `base/*` requires exactly one `*` and a trailing `/*`, reads the
  directory, sorts entries, every subdirectory must contain a
  `ferra.toml` (`error: workspace member '...' is not a package (no ferra.toml in ...)`);
  a missing base dir → `error: workspace member '...' does not exist (looked for ...)`;
  literal members must contain a `ferra.toml` (same "not a package"
  error). Duplicates are deduped by canonical path.
- `src/lockfile.rs`, `lockfile_text` (~20): exact format — 3-line
  header comment, blank line, `version = 1`, then per package sorted
  by name a blank line + `[[package]]` + `name = "..."` +
  `version = "..."` + `source = "path+..."`. `write_lockfile_if_changed`
  (~50): byte-compare with the existing file; write only on change
  (mtime untouched otherwise); returns whether it wrote.
  `read_lockfile` (~60): line parser, `version` must be present and
  `1`, else `error: unsupported ferra.lock format version 2 (this compiler supports version 1); delete ferra.lock and rebuild`;
  malformed lines → `error: invalid ferra.lock at <path>:<line>: ...`.
  `verify_locked` (~130): missing file →
  `error: ferra.lock not found; run 'ferra build' to generate it (or remove --locked)`;
  per-package version mismatch →
  `error: ferra.lock is out of date: 'text-utils' is 0.1.0 in the lockfile but resolves to 0.1.1; run 'ferra build' to update it`;
  source mismatch and extra/missing entries have their own wordings
  (see `src/lockfile.rs`).

### Ferra compiler today — absent

- No graph walk, no lockfile code, no `HashMap<PathBuf, …>` equivalent
  for canonical dirs (identity is by string — G04). No directory
  listing (G02) and no cwd (G03), so workspace expansion and the
  walk-up cannot even start. `std::fs::read_to_string` returns
  `Result<String, String>`, which is the existence probe the Rust
  side does with `Path::exists` (a failed read = missing file, modulo
  the error text).

### Gaps

- **G09** — New file `resolve_resolve.fer`: the graph walk. State
  mirrors `Walker`: visited dirs (`Vec<String>` of normalized
  canonical-ish paths + parallel package indices — linear scan is
  fine at v2.0 graph sizes, or `HashMap<String, i32>`; decide, but
  see G14), `by_name` / `by_normalized` maps, `as_written` map, DFS
  stack (`Vec<String>` of names + dirs, same pattern as the loader's
  `loading` stack in `modules_loader.fer`), requirers per dir,
  `packages` in post-order. The walk is recursive (the Ferra loader
  already recurses in `loader_load_file`, so recursion depth is the
  same shape); each step reads + parses a manifest (G05/G06), checks
  compat (G08), and iterates dependencies in manifest order. Path
  joining is string concatenation (`dir + "/" + path`, reusing the
  `loader_dir_of` style); every joined path goes through the lexical
  normalizer (G04). The `display_path` relativization (strip the cwd
  prefix) needs `current_dir` (G03) — without it, error messages show
  absolute paths, which still name the file but do not match the Rust
  strings.
- **G10** — `resolve_resolve.fer`: cycle detection on the DFS stack
  with the exact `error: circular package dependency: a -> b -> a`
  chain (names from the stack slice + the repeated name). The
  loader's existing cycle error (`circular module dependency: ...`,
  `modules_loader.fer`) is the pattern to copy, but the package
  cycle names packages, not files, and has no file location.
- **G11** — `resolve_resolve.fer`: the two identity errors —
  same-name-different-paths (paths as written by each requirer, so
  `as_written` must be recorded per dir) and duplicate normalized
  name — with the exact Rust wordings. Both fire during the walk,
  before loading.
- **G12** — `resolve_resolve.fer`: self-dependency — canonical
  (normalized) dep dir == own dir →
  `error: package 'app' depends on itself`. Note the Rust check
  compares canonical dirs, so `path = "."` and `path = "./"` both
  trip it; the Ferra lexical normalizer must collapse `"."` and
  `"./"` to the same string for this to hold.
- **G13** — `resolve_resolve.fer`: post-walk requirement checks in
  the Rust order — **conflict first** (pairwise `overlaps` over each
  package's requirers, §4.3), then per-edge satisfaction in requirer
  order, with the exact messages including the two-line conflict note
  and the path-as-written in the mismatch error (looked up from the
  requirer's manifest dependency entry, as `check_requirements` does).
  Getting the order wrong changes which error a conflicting graph
  reports (docs/design/V2.0.md §11, "Requirement checking order").
- **G14** — Determinism trap, `resolve_resolve.fer` +
  `lockfile_lockfile.fer`: the Rust walk is deterministic because
  dependencies are visited in manifest order and the lockfile is
  sorted by name. Ferra `HashMap` iteration order (`.keys()`) is hash
  order (djb2 in the Ferra lowerer, per `CLEAN_BOOTSTRAP.md`), **not**
  insertion order — so no graph or lockfile ordering may ever come
  from iterating a `HashMap`. Keep order in `Vec`s (manifest order
  for the walk, post-order for the package list) and sort the
  lockfile entries with a hand-written sort: there is no `Vec::sort`
  (probe-verified), so write an insertion sort over `Vec<String>`
  (or sort indices) in the lockfile module. The T1 `--locked`
  reproducibility gate (§8.3: T1 rebuilds byte-identically under
  `--locked`) fails if the sort is ever wrong.
- **G15** — New file `lockfile_lockfile.fer`: `lockfile_text`
  (byte-exact format incl. the 3-line header comment, `version = 1`,
  packages sorted by name, `source = "path+..."` relative to the
  lockfile directory — computed lexically from the lockfile dir, since
  there is no canonicalize; the Rust side computes it from canonical
  dirs, so the Ferra result must agree on the normal cases
  `path+.` / `path+../text-utils`), `write_lockfile_if_changed`
  (read the existing file, byte-compare, write only on change via
  `std::fs::write`, return whether it wrote — the caller prints
  `ferra.lock updated` on stdout, `src/main.rs:697`), and the
  `source` for transitive dependencies (relative to the lockfile dir,
  not as written in the manifest — docs/design/V2.0.md §11, "Lockfile `source` is
  relative to the lockfile directory").
- **G16** — `lockfile_lockfile.fer`: `read_lockfile` (line parser for
  `version = N` + `[[package]]` blocks with `name`/`version`/`source`,
  the `unsupported ferra.lock format version {n}` error, the
  `invalid ferra.lock at <path>:<line>` errors) and `verify_locked`
  (missing file, version mismatch, source mismatch, entry missing
  from lockfile, entry missing from graph — all four wordings in
  `src/lockfile.rs:verify_locked`, each ending with
  ``; run `ferra build` to update it`` — backticks, not single
  quotes).
  from iterating a `HashMap`. Keep order in `Vec`s (manifest order
  for the walk, post-order for the package list) and sort the
  lockfile entries with a hand-written sort: there is no `Vec::sort`
  (probe-verified), so write an insertion sort over `Vec<String>`
  (or sort indices) in the lockfile module. The T1 `--locked`
  reproducibility gate (§8.3: T1 rebuilds byte-identically under
  `--locked`) fails if the sort is ever wrong.
- **G15** — New file `lockfile_lockfile.fer`: `lockfile_text`
  (byte-exact format incl. the 3-line header comment, `version = 1`,
  packages sorted by name, `source = "path+..."` relative to the
  lockfile directory — computed lexically from the lockfile dir, since
  there is no canonicalize; the Rust side computes it from canonical
  dirs, so the Ferra result must agree on the normal cases
  `path+.` / `path+../text-utils`), `write_lockfile_if_changed`
  (read the existing file, byte-compare, write only on change via
  `std::fs::write`, return whether it wrote — the caller prints
  `ferra.lock updated` on stdout, `src/main.rs:697`), and the
  `source` for transitive dependencies (relative to the lockfile dir,
  not as written in the manifest — docs/design/V2.0.md §11, "Lockfile `source` is
  relative to the lockfile directory").
- **G16** — `lockfile_lockfile.fer`: `read_lockfile` (line parser for
  `version = N` + `[[package]]` blocks with `name`/`version`/`source`,
  the `unsupported ferra.lock format version {n}` error, the
  `invalid ferra.lock at <path>:<line>` errors) and `verify_locked`
  (missing file, version mismatch, source mismatch, entry missing
  from lockfile, entry missing from graph — all four wordings in
  `src/lockfile.rs:verify_locked`, each ending with
  ``; run `ferra build` to update it`` — backticks, not single
  quotes).
- **G17** — `resolve_resolve.fer`: `expand_workspace_members` — literal
  members (must contain `ferra.toml`) and single-segment `*` globs
  (list via `read_dir`, G02; **sort** the entries — Rust sorts, and
  `read_dir` order is filesystem order; without a sort, member order
  is nondeterministic and `-p` selection / lockfile order can vary
  run to run). `**` / `?` and a `*` not in last position are the
  `unsupported workspace member pattern` error. A glob matching a
  directory without `ferra.toml` is the "not a package" error, not a
  skip — the Rust side errors (it does not silently skip
  non-packages). Nested-workspace detection (`[workspace]` inside a
  member → `error: package 'x' at ... declares [workspace]; nested workspaces are not supported in v2.0`) lives in the CLI selection
  (`src/main.rs:select_package`), not the resolver — see G45.

### P2 implementation notes (verified 2026-12-09)

New files: `ferra-src-clean/resolve_resolve.fer` (~1150 lines) and
`ferra-src-clean/lockfile_lockfile.fer` (~450 lines), plus the test
driver `ferra-src-clean/test_resolve.fer` (26 cases, `mod
resolve_resolve; mod lockfile_lockfile;`, PASS/FAIL per case, exits
0/1). No `src/*.rs` changes in P2. No loader, CLI, or driver changes
yet — the modules are tested standalone (they are not `mod`-ded into
`main.fer`/`driver.fer` yet, so the stage-1 compiler binary is
byte-for-byte unaffected by P2 code).

What it contains (faithful port of Rust `src/resolve.rs` +
`src/lockfile.rs`):
- Lexical path helpers: `resolve_normalize_path` (collapse `.`,
  resolve `..` against the preceding segment, drop trailing `/`;
  empty/`.` → `.`, `/` → `/`; relative keeps leading `..`, e.g.
  `a/../../b` → `../b`), `resolve_join` (absolute second path
  replaces the dir), `resolve_dir_of`, `resolve_relative_path`,
  `resolve_display_path` (strip the cwd prefix), `resolve_file_exists`
  / `resolve_dir_exists` (probed via `read_to_string` /
  `read_dir` success), byte-wise `resolve_str_cmp` and insertion
  `resolve_sort_strings` (Ferra has no ordering operators on
  `String` and no `Vec::sort`).
- `ResolveGraph` (flat parallel vecs; scalar accessors only — no
  tuple returns, since a tuple forbids moving more than one owned
  field out) and `resolve_visit`: recursive walker mirroring Rust
  `Walker::visit` (~35 `&mut Vec` params threaded through the
  recursion; `st[0]` is the DFS stack depth). Order: parse manifest
  → virtual-manifest check → record requirer edge (also for
  already-visited dirs) → visited check → cycle check (chain
  `a -> b -> a`) → same-name check → normalized-name check →
  `manifest_check_compiler_compat` → insert by_name/by_norm → push
  stack → deps in manifest order (existence probe via `read_dir`,
  `ferra.toml` probe via `read_to_string`, self-dep via normalized
  dirs, then recurse) → pop stack → push package post-order with
  `source = "path+" + resolve_relative_path(lockfile_dir, dir)`.
  All error strings byte-identical to Rust.
- `resolve_check_requirements`: conflict first (pairwise
  `manifest_req_overlaps`, message includes the literal
  `\n (no single version of '...' can satisfy both requirements;
  v2.0 allows only one version of a package per build)`), then
  per-edge satisfaction in requirer order with the path-as-written
  looked up from the requirer's dep edges.
- `resolve_expand_workspace_members` returning an `ExpandMembers`
  struct (`ok`, `dirs`, `err`) — a struct, not a tuple, so callers
  can read all three fields (structs allow partial moves, tuples do
  not). Literal members and single-segment `base/*` globs; `**`/`?`
  and misplaced `*` → unsupported-pattern error; glob lists via
  `read_dir`, filtered to dirs, hand-sorted, every dir must contain
  `ferra.toml`; dedupes by normalized dir.
- `LockEntries` + `lockfile_text` (exact format: 3-line header
  comment, blank line, `version = 1`, per package sorted by name via
  hand-written insertion sort over indices using `resolve_str_cmp`),
  `lockfile_write_if_changed` (write failure approximated as
  `error: cannot write {path}: cannot write file`),
  `lockfile_read` (line parser; `version` must be present and 1,
  `error: unsupported ferra.lock format version {n} (this compiler
  supports version 1); delete ferra.lock and rebuild`; malformed
  lines → `error: invalid ferra.lock at {path}:{line}:...`;
  version-parse errors reconstructed to match Rust `Version::parse`
  texts, including the double `error:` prefix, which is faithful
  Rust behaviour), `lockfile_verify` (missing file →
  ``error: ferra.lock not found; run `ferra build` to generate it (or
  remove --locked)`` — backticks, per Rust source; the PORT doc
  paraphrase with single quotes is wrong; per-package
  version/source/missing/extra errors each ending
  ``; run `ferra build` to update it``).

Ferra miscompiles / compiler behaviours found while testing P2
(all silent unless noted; add to the P1 list in §2):
- A local variable that SHADOWS a `&mut Vec` parameter name makes
  `&mut *name` in a later call dereference the local (a `String`
  here) instead of reborrowing the parameter: "cannot dereference a
  value of type `String`" at the call site. In P2 the dep-loop local
  `let dep_norm = manifest_normalize_name(...)` shadowed the
  `dep_norm: &mut Vec<String>` parameter, so the recursive
  `resolve_visit(..., &mut *dep_norm, ...)` dereferenced the local
  `String`. Renamed the local to `dep_norm_s`. Rule: never let a
  local shadow a `&mut` parameter that is reborrowed later in the
  same function. (The compiler's error location for this is also
  unreliable: it reported the root file with a fixed line 802:1
  regardless of which file was checked; bisect in a scratch copy in
  `/tmp` — stub the suspect call, then restore it against a
  same-signature stub — to find the real site.)
- Passing a `&mut Vec` parameter DIRECTLY where `&Vec` is expected
  is a type error ("expected `&Vec<String>`, found
  `&mut Vec<String>`"); the shared reborrow is `&*param`
  (proven in `expand_expand.fer:674`), and the mutable reborrow is
  `&mut *param`. But `&mut *local_vec` (a `let mut` local, not a
  reference) is a deref error — for locals use `&mut local`. And
  `&local` of a `let mut` local IS accepted where `&Vec` is
  expected (manifest precedent: `&sec_names`).
- An inline `Vec::new()` in a struct literal defaults to
  `Vec<i32>` and fails codegen for `Vec<String>` fields ("field
  `pkg_norm` of struct `ResolveGraph` has wrong type: expected
  `Vec<String>`, found `Vec<int>`"). Give every empty vec a typed
  local first (`let e_s1: Vec<String> = Vec::new();`, one per field,
  each moved once).
- The borrow checker is flow-insensitive about moves: returning a
  struct that moves a `Vec` from TWO branches ("use of moved value
  `out` (moved at line N)") fails even when the branches are
  exclusive. Restructure to a single exit: `ok`/`err` locals and
  one final `return` that moves the vec once.
- A wrong requirer name silently produces wrong errors, not a
  compile error: the recursive call must pass the CURRENT package's
  name (`&mname`) as `requirer_name`, not the dep's name — passing
  the dep's name made the conflict message read `'d' requires d
  ^0.1.0` instead of `'b' requires d ^0.1.0` and made the
  path-as-written lookup in the mismatch error miss (falling back to
  the absolute dir).

Verification (2026-12-09): `cargo test` 329 + 9 passed, 0 failed;
`ferra-src-clean/test_resolve.fer` **26 passed, 0 failed under the
Rust compiler AND under a fresh stage-1** (`/tmp/stage1-p2`, built
from the current tree); gates under stage-1 — fib 55, wc 4 13 75,
traits 10, floats 1e-9, threads spawn 5050 / mutex 4000, channels
mpsc 1000 / pipeline 110, `test_manifest.fer` 43/43 (both compilers).
Single-file behaviour is identical to v1.3 (same outputs); the
Rust-built and stage-1-built binaries are NOT byte-identical to each
other (15395 vs 16604 bytes for fib — the two codegens never
produced identical bytes; this predates P2 and P2 modules are not
in the compiler build). The byte-identity gate that matters here is
stage-2 vs stage-3 at P8. Known divergence carried from P1:
`resolve_dir_exists` on a FILE named as a dep gives "cannot find
dependency" instead of Rust's "has no ferra.toml" (the `read_dir`
probe cannot distinguish file from missing dir) — documented,
accepted.

## 4. Loader: `load_project`, mangling, and the rewriter

### Rust behaviour

- `src/modules.rs`, `load_project(roots: &[ProjectPackage])` (~402) →
  `load_project_with_overrides` (~415). `ProjectPackage` (~300):
  `root` (target root file), `pkg` (normalized), `pkg_orig`, `pkg_dir`,
  `is_lib`, `is_main_target`, `direct_deps` (normalized direct
  dependency names). Three phases: **A** — `ProjectLoader::load_file`
  parses every root + its `mod` tree (load-once by canonical path,
  cycle error naming files, `mod` resolved relative to the declaring
  file, §3.4 containment check — see below); **B** — build the item
  index (`ItemRec`: kind, internal name, display name, public, file,
  line, module, pkg, enum variants) with the collision check; **C** —
  `RewriteCtx::rewrite_item` rewrites every item's references and
  merges into one flat `Program` with `visibility` (now with
  `package`), `display_names` (internal → qualified display),
  `package_names` (normalized → original), `pkg_deps` (normalized →
  direct deps), `item_files`.
- `mangle_name` (~328): root module `__ferra__{pkg}__{name}`; module
  `m1::m2` → `__ferra__{pkg}__{m1}__{m2}__{name}`. `display_name`
  (~336): `{pkg}::{module}::{name}`. The root binary target's `fn main`
  keeps the internal name `main` (`load_project_with_overrides`, the
  `file.is_root && file.root_is_main_target && file.module.is_empty() && name == "main"` arm); every other `main` is mangled normally.
  Collision: two items mangling to one internal name →
  `error: internal name collision: '__ferra__text_utils__double' is defined by both text_utils::double (src/lib.fer:1:1) and text_utils::__ferra__text_utils__double (src/lib.fer:9:1); do not name items starting with '__ferra__'`
  (paths relative to the package dir, line numbers included).
- `ProjectLoader::load_file_inner` (~899): `mod` target is
  `dir.join("{name}.fer")`, canonicalized; if the canonical path does
  not start with the package dir →
  `error: module 'other' in package 'app' resolves outside the package directory (../other.fer); use a [dependencies] entry instead`
  (docs/design/V2.0.md §11: the parser already rejects `..` in `mod` names, so in
  practice this fires via a symlinked module file).
  Library `fn main` check (per lib root's file set) →
  `error: library package 'text-utils' defines fn main in src/lib.fer:3:1; only binary targets may define fn main`.
  Module-vs-dependency clash (§5.3 rule 4) →
  `error: name 'text_utils' is both a module of package 'app' and a dependency; rename the module`.
- `RewriteCtx` (~1070–1700): `lookup_bare` (current package only,
  across its modules; >1 candidate →
  `error: ambiguous name 'helper' at src/main.fer:5:5: candidates are app::cli::helper and app::net::helper; qualify it with the module path`
  — note the Rust loader formats this one as `error: ambiguous name '...' at <file>:<line>:1: ...` via `err_at`, i.e. column hardcoded 1;
  0 candidates → `Ok(None)`, left for the type checker);
  `lookup_qualified` (module-first-then-package: first segment ==
  current package → same package; first segment in the current
  package's module-first-segments → same package, whole path;
  first segment a direct dependency → that package; `Type::Variant`
  2-segment form; `std::` untouched; anything else → `None`);
  `resolve_fn_path` / `resolve_type_path` / `resolve_trait_path`
  (builtins and type parameters never rewritten); `rewrite_type`
  (recurses into `Ref`/`Array`/`Slice`/`Tuple`/named args);
  `rewrite_fn` (params, return, body; `bound_names` = params + all
  `let`/`for`/match bindings collected first, `type_params` = the
  fn's own); `rewrite_item` (Fn/Struct/Enum/Const/Trait/Impl —
  Impl rewrites target, trait name, and methods; inherent methods on
  builtin targets renamed `{method}__ferra_pkg_{pkg}`, trait methods
  never renamed); `rewrite_expr` (every expression form; Ident:
  locals untouched, bare consts resolved, qualified consts resolved;
  Call: `std::thread::spawn` arg 0 resolved as a **name**, other args
  as values; Field callee: base rewritten, method name renamed when
  it is a builtin-impl method of this package; Struct literals:
  type name resolved; Match: patterns rewritten); `rewrite_stmt` /
  `rewrite_stmts` / `rewrite_pattern` (variant paths, bindings).
  Unresolvable names are left **as written** — the type checker
  reports them (unknown function / not-a-dependency / private).
- `src/ast.rs`: `Program` gains `display_names`, `package_names`,
  `pkg_deps` (`modules.rs:122` initialises them empty in
  `load_program`); `ItemVis` gains `package` (`ast.rs:46–54`).
  Generic monomorphization suffix (`src/ir.rs:7193`):
  `"__mono_{}_{}"` — appended **after** the base name, so it composes
  with mangling (docs/design/V2.0.md §11 Q2).
- `src/modules.rs` `load_program` (single-file) is **not modified**
  except to share helpers; single-file mode produces byte-identical
  output to v1.3 (§5.2 hard boundary).

### Ferra compiler today — single-file only, no rewriting

- `modules_loader.fer`, `loader_load_program(root)` (~800): reads the
  root file with `std::fs::read_to_string`, lexes + parses it
  (`parse_source`), merges items into one flat `Program` via
  `loader_merge`, recurses into `mod foo;` from the same directory
  (`loader_load_file`, ~660). Identity is the path **string** as
  constructed (`<dir>/<name>.fer`) — the header documents "No
  `fs::canonicalize` exists in Ferra, so file identity is the path
  STRING as constructed… Two spellings of the same file would load
  twice". Cycle error names files by file name only; the loader
  returns status 2 for "cycle, location pending".
- `Program` struct (`modules_loader.fer:88`): `roots/nodes/children/
  strs/files/file_modules/node_files/vis_names/vis_modules/vis_public/
  trait_impls` — **no package field anywhere**: `vis_names` is keyed
  by source name, `vis_modules` by module path, `vis_public` by 0/1.
  `program_vis_lookup` is a linear scan by name; `program_vis_module`
  / `program_vis_public` are the only accessors.
- `loader_merge` records visibility per item under its **source**
  name (for `impl`, per method under the `ast_method_fn_name`
  mangled free-function name, `ast_ast.fer:689`:
  `__method_{mangle}_{method}`).
- `loader_remap` is the kind-aware arena remap (node slots, children
  lists, `strs` offsets) — the precedent for any post-merge
  transformation: it shows exactly which slots hold node indices vs
  string indices vs child-list indices per node kind.
- The parser rejects `mod` paths: `parser_parser.fer:540` parses
  `mod` with `parse_expect_ident` then expects `';'` — `mod a::b;`
  fails with `expected ';', found '::'`, and `mod ../x;` fails with
  `expected identifier`. The loader header documents this.
- No reference rewriting exists anywhere: `expand_expand.fer` rewrites
  method calls to `__method_…` free functions and trait calls to
  `__trait_…`, but it never renames an item and never consults a
  package. `expand_method_fn_name` (`expand_expand.fer:260`) builds
  `__method_{mangle}_{method}` from the target type's erased mangle;
  `expand_trait_method_fn_name` (`:379`) builds
  `__trait_{trait}_{mangle}_{method}`.

### Gaps

- **G18** — `modules_loader.fer`: new entry `loader_load_project(roots)`
  taking a list of (root file, normalized pkg, original pkg, pkg dir,
  is_lib, is_main_target, direct deps) — the Ferra analogue of
  `ProjectPackage` / `load_project`. It must keep `loader_load_program`
  untouched for single-file mode (byte-identical behaviour, §5.2
  boundary). Structure mirrors the Rust three phases: **A** parse every
  root + its `mod` tree with the existing `loader_load_file` (extended
  to record which package each file belongs to — G21); **B** build the
  item index by scanning the merged arena's roots (item kind, source
  name, module, file, line, public flag from the `vis_*` tables);
  **C** rewrite + merge. The index needs per-package tables: the
  Ferra `Program` has no `HashMap<(String, String), i32>` literal —
  use parallel `Vec`s (`idx_module`, `idx_name`, `idx_internal`,
  `idx_display`, …) with linear scans (the v1.2/v1.3 port already uses
  this flat-`Vec` style for loans/vars), or `HashMap<String, i32>`
  keyed by a joined `"pkg\0module\0name"` string. Record the choice;
  do not silently build an index keyed by bare name (that reintroduces
  the flat-namespace collision the port exists to remove).
- **G19** — `modules_loader.fer`: `mangle_name(pkg, module, name)` and
  `display_name(pkg, module, name)` exactly per §5.2, the `main`
  exception (root binary target's `fn main` in the root module only
  → internal `main`), and the collision check with the exact Rust
  message (both qualified paths, both `file:line:1` locations, paths
  relative to the package dir). The check runs in Phase B, before any
  rewriting: a collision means a user item literally named
  `__ferra__…` (or a compiler bug), and without the check it would
  silently overwrite an item. Note the `main` exception interacts
  with `ir_lower.fer:8853/8868/8881`, which finds `main` by literal
  name — the exception is what keeps that working.
- **G20** — `modules_loader.fer`: extend the `Program` struct with
  `vis_packages: Vec<String>` (parallel to `vis_names`/`vis_modules`/
  `vis_public`), `display_names` (two parallel `Vec<String>`:
  internal → qualified display, or a `HashMap<String, String>`),
  `package_names` (normalized → original) and `pkg_deps` (normalized
  → direct deps, as a flat `[pkg, n_deps, d1, …]` record like
  `trait_impls`). Add accessors (`program_vis_package`,
  `program_display_name`, `program_pkg_deps`) and thread the new
  fields through `program_new`, `program_to_parse_result` (display
  only — the printer does not need the maps), and every `program_new`
  call site (grep first: the struct is constructed in exactly one
  place, `loader_load_program`, plus tests). Every downstream pass
  that constructs or copies a `Program` must carry the fields or the
  build breaks — audit `expand_expand.fer` (it builds a new
  `Program`? it mutates in place — verify) and the test drivers.
- **G21** — `modules_loader.fer`: per-file package attribution.
  Today a file is identified by (`files`, `file_modules`) only.
  `loader_load_file` needs a package index parameter (like the Rust
  `ProjectLoader`, which carries `pkg_idx` per file), recorded in a
  new parallel `Vec` (`file_packages`) so Phase B/C can attribute
  every item. The `mod` recursion must propagate the same package
  (a submodule is always the same package as its declarer), and the
  root's package comes from the `roots` list (G18). The
  `file_set_per_root` concept (which files belong to which root, for
  the lib-`main` check) also needs a Ferra equivalent: a parallel
  `Vec<i32>` of root indices per file.
- **G22** — `modules_loader.fer`: the §3.4 containment rule. The
  Rust check canonicalizes the module path and tests
  `starts_with(pkg_dir)`. In Ferra, with only lexical normalization
  (G04), the check is: normalize `dir + "/" + name + ".fer"` lexically
  and test that it starts with the normalized package dir + `"/"`.
  That catches `mod ../other;` — except the parser already rejects
  `..` in `mod` names (verified above), so the reachable case is a
  **symlink** escaping the package dir, which Ferra cannot detect at
  all (no canonicalize, no metadata). The Ferra port must therefore
  implement the lexical check (it is still load-bearing for
  `mod` paths constructed with redundant `./` / `a/../b` spellings,
  if any reach the loader) and document the symlink blind spot
  explicitly; do not claim the Rust error is fully replicated. The
  error string is
  `error: module 'other' in package 'app' resolves outside the package directory (../other.fer); use a [dependencies] entry instead`
  (path relative to the package dir).
- **G23** — `modules_loader.fer`: the library `fn main` check — for
  each lib root, scan its file set (G21) for an `fn main` item and
  report
  `error: library package 'text-utils' defines fn main in src/lib.fer:3:1; only binary targets may define fn main`
  (path relative to the package dir, line of the `fn`, column 1).
  Note the Rust check runs on the **parsed** items before rewriting,
  so a `main` in a lib's submodule is caught too — the Ferra check
  must scan all files of the lib root, not just `lib.fer`.
- **G24** — `modules_loader.fer`: the module-vs-dependency clash
  (§5.3 rule 4) — if any first segment of a package's module paths
  equals one of its direct dependency names →
  `error: name 'text_utils' is both a module of package 'app' and a dependency; rename the module`.
  The module-first-segments set is built in Phase B from
  `file_modules` (`loader_join_module` already builds `a::b` paths;
  split on `::` — `String::split` exists, or scan for `:`).
- **G25** — `modules_loader.fer` (new, largest loader change): the
  reference rewriter — a whole-AST walk over the **merged** arena
  (after `loader_remap`, so all indices are final). It must mirror
  `RewriteCtx` exactly: per file, track `bound_names` (parameters +
  all `let`/`for`/match bindings — collect before rewriting the body,
  as `rewrite_fn` does) and `type_params` (never rewrite a type
  parameter name, never rewrite a builtin type name — the Rust list
  is `i8…u64, f32/f64, bool, char, str, String, Vec, Box, Option,
  Result, HashMap, Mutex, MutexGuard, JoinHandle, Sender, Receiver,
  Range, Self, __Self`; the Ferra rewriter needs the same list as a
  string predicate); rewrite every item kind (Fn params/return/body,
  Struct/Enum field types, Const type+value, Trait method signatures,
  Impl target + trait name + methods); rewrite every expression form
  (Ident, Call incl. the `std::thread::spawn` arg-0-as-name special
  case at `modules.rs:1557`, Field, Struct literals, Match patterns,
  Cast types, Try/Range/Index/Array/Tuple/Block/Loop/While/For/If);
  rewrite every type form (Named with args, Ref, Array, Slice,
  Tuple); rewrite trait bounds (via `resolve_trait_path`); leave
  `std::…` paths untouched; leave unresolvable names as written.
  The sharp edge is the arena representation: a name lives as a
  `strs` index in a node's `text` slot (or in a `children` entry for
  params/fields/variants). Rewriting a name means interning the new
  string (`ast_ss_push` — does not dedup, per the `Program` header
  comment) and patching the slot — **without** shifting any other
  index (append-only interning is safe; the remap is already done).
  The walk must be kind-aware exactly like `loader_remap` (same
  per-kind slot table, `modules_loader.fer` pass-1/pass-2 comments):
  a wrong slot patched as a string index corrupts the program
  silently. This is the single biggest implementation risk (§10.1).
  Alternative shape (rewrite per-file **before** merging, on each
  file's own `ParseResult` arena): equivalent work, but then Phase B's
  index must be built from rewritten names while `loader_remap` still
  has to run — decide at implementation time and record it; do not
  do both.
- **G26** — `modules_loader.fer` (rewriter) + `expand_expand.fer`
  (no change, but verify): inherent methods on builtin targets are
  renamed `{method}__ferra_pkg_{pkg}` in the impl **and** at every
  call site in that package (`modules.rs:rewrite_expr` Field arm +
  `rewrite_item` Impl arm). Trait methods are never renamed. In
  Ferra, the rename happens in the rewriter (impl method names +
  Field-callee names); `expand` then generates
  `__method_i32_double__ferra_pkg_app` from the already-renamed name
  on both sides, so no `expand` change is needed — but verify this by
  test, because `expand`'s trait-implementation check
  (`expand_expand.fer:1284`, "impl of trait … does not implement
  method …") compares method names, and an early Rust version that
  renamed trait methods too broke it (docs/design/V2.0.md §11). The v2.0
  limitation also carries over: a cross-package call to an inherent
  method on a builtin target does not work (the caller's package
  cannot know the defining package's rename) — use a free function.
- **G27** — `modules_loader.fer` (rewriter): the ambiguity error —
  a bare name with >1 candidate in the current package →
  `error: ambiguous name 'helper' at src/main.fer:5:5: candidates are app::cli::helper and app::net::helper; qualify it with the module path`
  (file = the file being rewritten, line/col = the reference site;
  the Rust loader formats it with column 1 via `err_at`, while the
  Ferra loader's convention is the real column — record which one
  the port uses, cf. `modules_loader.fer` header deviation on
  columns). Zero candidates → leave the name for the type checker
  (G34/G35), exactly as Rust does.
- **G28** — Ordering decision, `modules_loader.fer`: the Rust loader
  builds the index from parsed files, then rewrites, then merges.
  The Ferra loader merges first (`loader_merge` + `loader_remap`),
  so the Ferra order is necessarily merge → index → rewrite. That
  means Phase B's index is built from **source** names read out of
  the merged arena (via `program_node_text` / `vis_*` tables), and
  the rewrite then patches `strs` slots in place. Two consequences
  to verify at implementation time: (1) the `vis_*` tables are
  keyed by source name at merge time, so after rewriting they must
  be re-keyed by internal name (or rebuilt in Phase C, as the Rust
  loader does when it records visibility under the rewritten name);
  (2) `node_files` / `files` / `file_modules` are unaffected by
  rewriting (they are not names). The `loader_remap` pass-1/pass-2
  comments are the authoritative slot table for what the rewriter
  may touch.
- **G29** — Verified non-gap, `parser_parser.fer`: `mod ../x;` is
  rejected by the parser (`parse_expect_ident`, `parser_parser.fer:540`),
  matching the Rust parser behaviour (docs/design/V2.0.md §11). No parser change
  for `mod`. The §3.4 error is therefore only reachable via symlinks
  (G22). Do not "fix" this by teaching the parser `..` paths.

### P3 implementation notes (verified 2026-12-09)

Order decision (resolves G28): collect → index → rewrite per-file
→ merge. The Ferra loader merges first in single-file mode, but
for projects the index must be complete before any rewriting
(`lookup_bare` needs every item of the package), and rewriting
must happen before merging so `loader_merge` records visibility
under the already-mangled names (the G28 re-keying problem
disappears). Cost: each file is parsed twice — pass A collects
declarations only (the arenas are discarded, only content strings
are kept), pass 2 re-parses from the stored content, rewrites
(P4), and merges. P3 implements collect + index + checks + a
pass-2 merge WITHOUT rewriting; the merged program therefore
still carries SOURCE names (see "not yet runnable" below).

Changed files: `ferra-src-clean/modules_loader.fer` (Program
extensions, `loader_merge`/`loader_load_file` signature updates,
`loader_load_project` + helpers) and `ferra-src-clean/expand_expand.fer`
(carry-through of the new `Program` fields + the float-prelude
merge call). New test driver `ferra-src-clean/test_loader_project.fer`
(11 cases). One P2 touch-up: `resolve_contains` made `pub`
(it was private; the loader needs it for the qualified-target
check).

`Program` extensions (G20): `vis_packages: Vec<String>`
(parallel to `vis_names`/`vis_modules`/`vis_public`),
`display_keys` / `display_names` (internal → qualified display),
`package_names` / `package_origs` (normalized → original),
`pkg_dep_pkgs` / `pkg_dep_names` (parallel rows, one per direct
dependency edge, normalized names). `program_new` grew from 16
to 23 parameters; its only call sites are `loader_load_program`
and `expand_program`, both updated (expand copies the new
fields element-wise like the others, and the float-prelude merge
extends `vis_packages2` with `""` entries). New accessors:
`program_vis_package`, `program_display_name` ("" when absent —
no identity fallback), `program_pkg_orig`, `program_pkg_deps`,
`program_pkg_is_dep`. The display map is NOT built by
`loader_merge`: in project mode the arena is rewritten before
the merge (P4), so by merge time the source name is gone; the
project loader builds the map from its index, where both names
are known. In single-file mode all project maps stay empty
(Rust `load_program`); `loader_merge` only records
`vis_packages` ("" in single-file mode).

`loader_load_project(g: &ResolveGraph, target_roots,
target_is_lib, target_is_main) -> Program`: the roots are
parallel vecs aligned with graph package indices ("" skips a
package), so no `Vec<ProjectRoot>` is needed (no `Vec` of a
user struct exists anywhere in the compiler — the graph already
carries pkg/dir/deps). Phase A (`loader_collect_file`,
recursive, mirrors `loader_load_file`'s cycle stack / load-once
/ `mod`-relative-to-declaring-file walk) records per file: path,
package index, module, content string, root flags, target-root
index, plus per-item declarations (`decl_*` flat vecs: kind 0 fn,
1 struct, 2 enum, 3 const, 4 trait, 5 impl; name/line/public;
enum variants CSV; impl target first-named type, trait name,
method names CSV). Phase B builds the index (`rec_*` flat vecs:
internal/display via `loader_mangle_name` /
`loader_display_name`, with the §5.2 `main` exception for the
root binary target) and runs, in Rust order: the collision
check (exact message, both displays, both `file:line:1`
locations relative to the package dir, channel = current
file/line/col 1), module-first-segments + builtin-impl-methods
per package (inherent impls whose target first-named type is
not a struct/enum of any loaded package; a qualified target
name never counts as a user type, per Rust
`target_mentions_user_type`), the module-vs-dependency clash
(exact message, channel = the package's root file, line 1,
col 1), and the lib-`fn main` check over each lib root's file
set (exact message with `file:line:1`, channel = file/line/
col 1 — a `main` in a lib SUBMODULE is caught too). Pass 2
re-parses each collected file and merges it with package
attribution; the project maps are built from the index and the
graph. Per-file package attribution (`file_pkgs` etc.) stays
project-loader-local state, NOT in `Program` (G21's
`file_packages` vec is the loader's, not the program's); the
type checker (P5) reads packages from `vis_packages`.
Containment (G22) is the lexical predicate
`loader_path_inside_pkg` (normalized path starts with
normalized pkg dir + `"/"`); the §3.4 error text is exact and
its channel is the `mod` item's line, col 1.

Ferra behaviours found while testing P3 (add to the §2 list):
- Enum children hold (name, fields start, fields len) TRIPLES,
  so the variant loop bound is `v * 3 < llen`, not `v < llen`
  (the wrong bound reads past the list and the binary dies
  with `index out of bounds`).
- `let x: String;` followed by assignment in branches is a
  compile error ("cannot assign to immutable variable") — the
  binding needs `let mut x: String;` even when assigned exactly
  once per path.
- A two-`return` function that moves a `String` on one path
  trips the flow-insensitive borrow checker (same trap as P2's
  `ExpandMembers`); `loader_module_first_seg` uses a
  single-exit `done` flag.
- The compiler's error location is unreliable for errors in
  `mod` files (it reported the root file with a fixed line);
  bisect in a scratch copy when the location looks wrong.

Verification (2026-12-09): `cargo test` 329 + 9 passed, 0 failed;
`ferra-src-clean/test_loader_project.fer` **11 passed, 0 failed
under the Rust compiler AND under a fresh stage-1**
(`/tmp/stage1-p3`); gates under stage-1 — fib 55, wc 4 13 75,
traits 10, floats 1e-9, threads spawn 5050 / mutex 4000,
channels mpsc 1000 / pipeline 110, `test_manifest.fer` 43/43,
`test_resolve.fer` 26/26. Single-file mode unaffected (the
`loader_merge` / `loader_load_file` signature changes only add
a `""` package and a parallel vec).

NOT yet runnable (P4): the P3 merged program carries SOURCE
names — a cross-package reference such as
`text_utils::double(21)` in `app`'s `main` is still written
that way in the arena, so the program does not typecheck or
run as a project yet. P4 (the rewriter, notes below) rewrites
each file's arena between the pass-2 parse and the merge. The
symlink containment case (G22) is a documented blind spot: the
lexical check cannot see through a symlink, so a symlinked
module file escaping the package directory LOADS in the Ferra
port (the Rust loader rejects it); the predicate itself is
unit-tested (`containment-predicate` case), the symlink path is
not.

### P4 implementation notes (verified 2026-12-09)

The rewriter (G25–G27) lives in
`ferra-src-clean/modules_loader.fer` — a separate
`modules_rewrite.fer` would need `loader_mangle_name` from the
loader while the loader mods it, a mod cycle the loader rejects
as a circular module dependency. It mirrors Rust `RewriteCtx`
(`src/modules.rs` lines 1070–1860) as a whole-AST walk over
each file's arena between the pass-2 re-parse and the merge:
`loader_load_project` copies the file's arena vecs element-wise
into locals (the `program_to_parse_result` pattern — never
mutate a `ParseResult`'s `Vec` fields in place, BUG-4),
rewrites them, rebuilds a fresh `ParseResult` via
`ast_parse_result_new`, and merges that, so `loader_merge`
records visibility under the already-mangled names. The index
is complete before any file is rewritten (G28, decided in P3);
each file is parsed twice (pass A collects declarations only,
pass 2 re-parses from the stored content strings).

Functions (`rw_` prefix): `RwRef` struct (`kind`: 0 not found,
1 item, 2 enum variant; `idx`; `variant`), `rw_fail` /
`rw_clear_err`, `rw_is_builtin_type` (the Rust list, plus
`__Self`), `rw_split_path` / `rw_join_segs` / `rw_starts_with` /
`rw_contains`, `rw_intern` (append-only interning),
`rw_node_text` / `rw_set_text` (intern + patch the text slot),
`rw_kind_ok` (classes: 0 fn, 1 type struct|enum, 2 const, 3
trait, 4 enum-only), `rw_lookup_bare`, `rw_lookup_qualified`,
`rw_resolve_fn_path` / `rw_resolve_type_path` /
`rw_resolve_trait_path`, `rw_type_contains_mangled`,
`rw_rewrite_type` / `rw_rewrite_bounds` /
`rw_collect_type_param_names` / `rw_is_bound` /
`rw_collect_bound_names_stmts` / `_stmt` / `_expr` / `_pattern`,
`rw_rewrite_stmt` / `rw_rewrite_stmts` / `rw_rewrite_expr` /
`rw_rewrite_pattern`, `rw_rewrite_fn` / `rw_rewrite_item` /
`rw_rewrite_items` (per-file driver over `pr.roots`, skipping
`Mod`), `rw_item_internal` (index lookup, falling back to
`loader_mangle_name`). Canonical parameter order everywhere:
arena `nd`/`ch`/`ss`; index `rp`/`rm`/`rn`/`rk`/`ri`/`rd`
(rec pkg / module / name / kind / internal / display);
module-first-segs `sp`/`sn`; builtin-impl-methods `bp`/`bn`;
graph `g`; current package `cpi`/`cm`/`cp` (index / module /
normalized name); bound names `bd` and type params `tp`; error
channel `rw` = `[ok, err_line, err_col]`, `rwm` =
`[err_message]`. Bound names / type params are FRESH vecs per
`rw_rewrite_fn` call (no save/restore — no nested fns in
Ferra). Only the ambiguity error is produced by the rewriter.

Semantics mirrored from Rust: `lookup_bare` (current package
only, across modules; >1 candidate → ambiguity error; 0 →
leave for the typechecker); `lookup_qualified` (first segment
== current package → same package, rest after it; first segment
in the current package's module-first-segs → same package,
whole path; first segment a direct dependency → that package,
rest after it; 2-segment `Type::Variant` form via bare enum
lookup; `std::` untouched; else None; then (module, item)
split of the rest; enum-variant form `...::Type::Variant`);
`resolve_fn_path` / `resolve_type_path` /
`resolve_trait_path` (builtins and type parameters never
rewritten; variant resolutions resolve to nothing for types;
trait ambiguity is swallowed); `rewrite_type` (Named args
first, `std::` untouched, Ref/Array/Slice recurse, Tuple each
element); `rewrite_bounds` (trait paths);
`rewrite_fn` (type_params = the fn's own; bound_names = params
+ `collect_bound_names_*`; rename; rewrite tp bounds, param
types, return type, body); `rewrite_item` (Fn with the `main`
exception; Struct with its type params; Enum variant field
types; Const with empty bound/tp; Trait method param/return
types only — NOT method type-param bounds; Impl: rewrite target
+ trait name, builtin target = trait none AND NOT
`type_contains_mangled` on the REWRITTEN target, inherent
methods on builtin targets renamed
`{method}__ferra_pkg_{pkg}`, trait methods never renamed);
`rewrite_expr` (Ident: locals untouched, bare consts resolved,
qualified consts resolved; Call: `std::thread::spawn` arg 0
resolved as a NAME, other args as values, callee unchanged;
other callee Ident without `!` → fn lookup, else const
fallback via rewriting the callee; Field callee → base
rewritten, method renamed when in the current package's
`builtin_impl_methods`; struct literals → type resolved, field
names unchanged; match patterns rewritten); `rewrite_stmt` /
`rewrite_pattern` (variant paths; pattern lookup uses the Fn
kind filter); `collect_bound_names_*` (Let/LetTuple names, For
vars, match pattern idents, recursing into Block/If/Loop/While/
For/Match). The ambiguity message is byte-exact:
`error: ambiguous name 'helper': candidates are
app::cli::helper and app::net::helper; qualify it with the
module path` (the `error: ` prefix matches the loader's other
legacy messages; channel = the reference node's real line/col
— Ferra renders real columns, Rust hardcodes line 1 via
`err_at`, a documented deviation; Rust e2e tests only
`contains`-assert these strings).

Two pre-existing `loader_remap` bugs found and fixed in P4
(they only bite multi-file programs, so nothing in the
single-file suite ever exercised them):
- Type-parameter walk: the old code remapped the first `i0`
  entries of the type-param list, but the layout is
  `[name, n_bounds, b1, ...]` per parameter — it corrupted the
  `n_bounds` count of the second parameter when a fn had 2+
  type params, and never remapped bounds at all. New helper
  `loader_remap_type_params` walks parameter by parameter
  (names and bounds +`soff`, counts untouched), used by the
  Fn/TraitMethod and Struct blocks.
- TraitMethod params: pass 2's "(strs, node) pairs" branch
  covered `Fn`/`Struct` but not `TraitMethod` (kind 407), so a
  trait method's parameter names and type nodes kept
  file-local indices after a merge — the expand pass then read
  a garbage first-parameter name and rejected the trait with
  "must take `self`..." whenever the trait lived in a non-root
  file. Verified with a probe (`/tmp/remap-probe/`: a generic
  fn with 2 type params + a generic fn with a trait bound in a
  mod file, prints `1 42` under both compilers; it failed
  under stage-1-p3 and passes under stage-1-p4b).

Builtin-impl rename semantics, verified against the Rust
compiler (ground truth, not assumed): the rename is
package-local by design — a call site is renamed only when
the method is in the CURRENT package's `builtin_impl_methods`,
so a cross-package call to another package's `impl i32` method
does NOT resolve in Rust either (`ferra build` on an app
calling `v.doubled()` where `doubled` is defined in
text-utils fails with `error: no method 'doubled' for this
type`). The Ferra port matches Rust exactly here (same rename
rule, same per-package bim scoping). Impl methods have no
index records in either compiler (Rust skips `Item::Impl` in
Phase B; the Ferra index skips kind 5), so the display map has
no entry for them — the rename test asserts on node texts,
not displays.

Test changes: `test_loader_project.fer` grew 11 → 13 cases.
The P3 vis lookups by source name now look up internal names
(`vis_names` hold mangled names after rewriting — the correct
Rust behaviour; `program_vis_lookup(&p1, "double")` is -1,
`program_vis_lookup(&p1, "__ferra__text_utils__double")` is
0). New cases: `ambiguity-exact` (Rust
`project_ambiguous_bare_name_is_error` fixture, exact
message) and `builtin-impl-rename` (same-package `impl i32`
method renamed to `doubled__ferra_pkg_text_utils` at both the
item and the call site; a method on a user struct keeps its
name). New accessor `program_node_text_has` scans node TEXT
slots, not the raw `strs` table — interning is append-only,
so a renamed item's old name still sits orphaned in `strs`
after the rewrite and a table scan would false-positive.
Also fixed in passing: the P3 `pub` on struct fields in the
new fixture does not parse in Ferra v1.0 (`pub v: i32` inside
a struct → "expected identifier, found 'pub'").

Ferra behaviours found while testing P4 (add to the §2 list):
- A `&mut Vec` parameter forwarded to another `&mut Vec`
  parameter must be reborrowed as `&mut *out` at EVERY call
  site — passing it bare moves the reference and the next use
  fails ("use of moved value"). Same for `&Vec` params:
  `&*out`.
- Returning the same struct value from two `return` sites
  moves it twice — build a fresh literal per return instead
  (the `none_ref` → fresh `RwRef {...}` fix in
  `rw_lookup_qualified`).
- `let x: String;` assigned in branches needs `let mut`
  (already in §2 from P3; hit again for `module`/`item`/
  `vmodule`/`type_name` in `rw_lookup_qualified` and
  `internal`/`renamed` in `rw_rewrite_item`).

Verification (2026-12-09): `cargo test` 329 + 9 passed, 0
failed; `ferra-src-clean/test_loader_project.fer` **13 passed,
0 failed under the Rust compiler AND under a fresh stage-1**
(`/tmp/stage1-p4b`, built from the fixed sources); gates under
stage-1 — fib 55, wc 4 13 75, traits 10, floats 1e-9, threads
spawn 5050 / mutex 4000, channels mpsc 1000 / pipeline 110,
`test_manifest.fer` 43/43, `test_resolve.fer` 26/26,
`test_driver.fer` 56/56 under stage-1. The remap probe prints
`1 42` under stage-1-p4b and under the Rust compiler.
Single-file mode: the two `loader_remap` fixes only change
behaviour for previously-broken programs (multi-param
generics / bounds / traits in non-root files); all
single-file gates are unchanged. NOTE: the shell harness
`ferra-src/check_driver_outputs.sh` still reports
`DRIVER: 54 passed, 2 failed` (`dump-ir-hello`,
`dump-ir-fib`) — it builds `ferra-src/test_driver.fer`, the
OLD incremental tree, which this task does not touch (no
`ferra-src/` file is modified in the working tree); the
clean tree's driver is 56/56.

NOT yet runnable end-to-end: the loader now produces a
fully rewritten program, but projects still cannot build or
run — P5 (typechecker: visibility boundary, not-a-dependency,
unknown-function hint, display routing) and P6 (driver/CLI:
discovery, `target/` output, `--bin`, `--locked`) are still
to come. After P4, a loaded T1 program's arena is correct;
whether it typechecks is P5's gate.

## 5. Type checker: qualified paths, visibility, hints

### Rust behaviour

- `src/typecheck.rs`, `TypeChecker` holds `cur_module` / `cur_package`
  (set per item via `set_cur_item`, ~915, from `vis`'s module/package),
  `display` (`prog.display_names`), `package_names`, `pkg_deps`.
  `disp(name)` (~925) maps an internal name to its display name for
  every diagnostic. `is_module_first_seg` (~934) and
  `package_first_seg_error` (~942): for a qualified path whose first
  segment is lowercase, not `std`, not the current package, not a
  module of the current package — if it names a package in the graph
  but not a direct dependency →
  `package 'text-utils' is not a dependency of 'app' (add it to [dependencies] in ferra.toml)`;
  if it names no package at all →
  `package 'd' is not a dependency of 'app' (no such package in the dependency graph)`.
  Single-file mode (`cur_package` empty) skips all of it.
- `check_visible` (~1007): another package's non-`pub` item →
  `'{display}' is private; it is defined in package '{orig}' but not marked 'pub'`
  (message uses the display name and the **original** package name);
  same-package module rule unchanged (`'...' is private to module '...';
  mark it 'pub' to use it from another module`), except prelude items
  (package `""`) skip the module rule when called from a project
  package. `check_program` pass 1 still rejects duplicate item names
  (now mangled, so cross-package duplicates are legal).
- Unknown function (`infer_call` Ident arm, ~3857): when the name is
  bare and a dependency defines it, the error carries a hint —
  `` unknown function `double` (note: 'text_utils::double' exists — qualify it with the package name) ``
  (one candidate) or `unknown function 'double' (note: 'a' and 'b' exist — qualify one with the package name)`
  (2–3 candidates, "at most 3 candidates, in dependency order",
  §5.3 rule 1). No candidate → the plain `unknown function 'double'`.
- Type-position paths: `parse_type` uses `parse_path`, so
  `text_utils::Config` parses (docs/design/V2.0.md §11 Q1); the loader has
  already rewritten it to the internal name by the time the checker
  sees it. Trait bounds on generic functions needed a parser fix in
  Rust Phase 5 (`src/parser.rs`: the bound loop now reads each bound
  with `parse_path`; before it failed with `expected '>', found '::'`);
  `impl Trait for Type` already accepted a qualified trait name.
- Borrow checker (`src/borrowck.rs`): no semantic change; the one
  requirement is display-name routing for any diagnostic naming a
  function — the Rust implementer had to grep for it (§5.5).

### Ferra compiler today — flat, package-blind

- `types_typecheck.fer`: `tc_check_visible` (~1065) implements only
  the module rule — `program_vis_lookup(p, name)` by source name,
  compares `program_vis_module` with the checker's current module
  (`ck[TC_CK_CUR_MODULE]`), error
  `` `{name}` is private to module `{module}`; mark it `pub` to use it from another module` ``.
  `tc_is_visible` (~1085) is the predicate twin. There is **no**
  `TC_CK_CUR_PACKAGE` slot (checker state constants at
  `types_typecheck.fer:~100`: `TC_CK_SELF_TY = 12`,
  `TC_CK_NSLOTS = 13`), no package field in `ProgramInfo`
  (`types_typecheck.fer:122`: `tys/tych/ss/ch/defs/vartypes` only),
  and no display-name map anywhere.
- `tc_infer_call` (~4623): the Ident arm looks up free functions by
  name in `defs` and, failing that (after `tc_try_variant_call`),
  reports `unknown function '{name}'` (`types_typecheck.fer:5124`)
  with no hint. The Field arm dispatches methods by name first
  (`lock`/`join`/`send`/`recv`/… arms at ~5154–5704), then the
  generic `type '{bt}' has no method '{m}()'`.
- `tc_resolve_type` (~1231): resolves named types against `defs` /
  `tnames` by name string; unknown → `unknown type '...'`. It takes
  no package context.
- `types_ty.fer`: `ty_is_copy` / `ty_contains_ref` exist; no
  package-aware predicate exists or is needed (visibility is not a
  type property).
- `parser_parser.fer:629–650` (type-param bounds): each bound is read
  with `parse_expect_ident` — a bare identifier only. Probe-verified:
  `fn f<T: text_utils::Printable>` fails with
  `error: expected '>', found '::'` (the exact Rust pre-fix error).
- `parser_parser.fer:791` (`parse_impl`): the trait is read via
  `parse_type` (`:800`), so a qualified trait name parses; the
  `must be a plain identifier` message at `:816` is stale (it only
  fires when the trait has generic args). Probe-verified: `impl
  text_utils::Printable for i32` reaches the typechecker
  (`unknown trait 'text_utils::Printable' in 'impl …'`), not a
  parse error.

### Gaps

- **G30** — `types_typecheck.fer`: add current-package state. A new
  checker slot (e.g. `TC_CK_CUR_PACKAGE`, bumping `TC_CK_NSLOTS`),
  set per item from the item's visibility record (the Ferra analogue
  of `set_cur_item`: `program_vis_package` from G20 + the existing
  `program_vis_module`), plus the current file (already tracked for
  diagnostics). Every item-check entry point must set it — the
  checker iterates `Program.roots`, so the set happens in the same
  place `TC_CK_CUR_MODULE` is set today (find that site first; it is
  the `set_cur_item` equivalent). `ProgramInfo` does **not** need the
  package (borrowck/IR need no package state), but the checker needs
  `display_names` / `package_names` / `pkg_deps` from the `Program`
  — thread them as parameters (the Ferra checker already threads
  `p: &Program` everywhere) rather than copying them into
  `ProgramInfo`.
- **G31** — `types_typecheck.fer`: display-name routing audit. Add a
  `tc_disp(p, name)` helper (internal → display, identity when
  absent — the Rust `disp()`), and route **every** diagnostic that
  formats an item name through it: unknown function, has-no-method,
  private-to-module, duplicate item, unknown type, trait errors,
  method errors. This is an audit, not a single arm: grep every
  `format!` in `types_typecheck.fer` that interpolates a name and
  decide. A missed site leaks `__ferra__text_utils__double` to the
  user, which docs/design/V2.0.md §5.5 forbids ("a user must never see
  `__ferra__text_utils__double` in an error unless it is the
  collision error"). The borrow checker needs no such routing (G39).
  The `--dump-ast` / `--dump-ir` printers are exempt by design
  (compiler-internal output shows mangled names, §5.5).
- **G32** — `types_typecheck.fer`: `package_first_seg_error` — for a
  qualified path the loader left unresolved (not a dependency, not a
  module, not `std`, not the current package): if the first segment
  is lowercase and names a package in the graph but not a direct
  dependency → the "(add it to [dependencies] in ferra.toml)" error;
  if it names no package → the "(no such package in the dependency
  graph)" error. Hook it into every qualified-path failure site:
  `tc_infer_call` Ident arm, `tc_resolve_type` named-type arm, variant
  resolution (`tc_try_variant_call`), and the trait-bound /
  `impl`-trait lookups. The hook needs `package_names` + `pkg_deps`
  (G20) and the current package (G30). Note the Rust guard: type
  names start uppercase, so a first segment starting uppercase is
  never a package name — the hook must return "not a package" for
  those and let the generic error apply.
- **G33** — `types_typecheck.fer`, `tc_check_visible` (~1065) +
  `tc_is_visible` (~1085): add the package boundary **before** the
  module rule — another package's non-`pub` item →
  `'{display}' is private; it is defined in package '{orig}' but not marked 'pub'`
  (display name + original package name from `package_names`).
  Same-package behaviour unchanged; prelude items (no package
  record) skip the module rule when called from a project package
  (the Rust `skip_module_rule`). `tc_is_visible` needs the same
  boundary, because variant resolution swallows visibility failures
  into caller-specific messages (see its header comment).
- **G34** — `types_typecheck.fer`, `tc_infer_call` Ident arm
  (~5124): the unknown-function hint. When a bare name has no local
  candidate, search the current package's **direct dependencies'**
  public items for that source name (the loader's index is gone by
  now — the checker must search via `display_names` + `pkg_deps`:
  display names of the form `dep::name` / `dep::mod::name` where
  `dep` is a direct dependency; candidates in dependency order, at
  most 3) and append the Rust hint text. One candidate:
  `unknown function 'double' (note: 'text_utils::double' exists — qualify it with the package name)`;
  several: `(note: 'a' and 'b' exist — qualify one with the package name)`.
  Note the Rust message uses backticks around the bare name and an
  em-dash (`—`, U+2014) — byte-identical reproduction needs the same
  characters in Ferra source (Ferra strings are UTF-8; verify the
  em-dash survives the Ferra lexer/parser — it appears in Ferra
  string literals elsewhere, e.g. `driver.fer` help text uses `—`).
- **G35** — `types_typecheck.fer`, `tc_resolve_type` (~1231) +
  variant/trait sites: hook `package_first_seg_error` (G32) into
  type resolution, so `let c: d::Config = …` in a package that does
  not depend on `d` reports the not-a-dependency error instead of
  `unknown type 'd::Config'`. After loader rewriting, a resolvable
  qualified type arrives already mangled, so `tc_resolve_type`
  itself needs no name-resolution change — only the error hook for
  the names the loader deliberately left alone.
- **G36** — Verified non-gap, `ir_lower.fer:6018`: generic
  monomorphization builds `__mono_{name}_{mangled-type-args}` from
  the (already mangled) base name — the suffix composes with
  mangling exactly as docs/design/V2.0.md §11 Q2 requires. No change. (The
  Ferra `ir_ty_mangle` must produce the same erased mangle for
  mangled type names as for plain ones — it operates on IR types,
  whose named types carry the mangled string, so this holds; verify
  with the T4 e2e fixture, G53.)
- **G37** — `parser_parser.fer`, type-param bounds (`:629–650`): read
  each bound with `parse_path` instead of `parse_expect_ident`, so
  `fn f<T: text_utils::Printable>` parses (the Rust Phase 5 fix,
  docs/design/V2.0.md §11 Q1). The bounds are stored as `strs` indices in `ch`;
  `parse_path` returns a `strs` index the same way, so the layout
  is unchanged. The error for a malformed bound changes from
  `expected identifier` to the `parse_path` error — match the Rust
  behaviour (the Rust parser's `parse_path` failure mode) or record
  the deviation.
- **G38** — Verified non-gap, `parser_parser.fer:791`: `impl
  Trait for Type` reads the trait via `parse_type`, so qualified
  traits parse. Only the stale error string at `:816` ("a trait name
  … must be a plain identifier") should be updated if the code is
  touched — it fires only when the trait has generic arguments, and
  its wording is now misleading. Optional cleanup, not a behaviour
  gap.
- **G39** — Verified non-gap, `borrowck_borrowck.fer`: no
  borrow-checker change. Its diagnostics name local variables
  (`use of moved value 'x' (moved at line N)`, `borrowck_borrowck.fer:734/793`)
  or anonymous positions — a grep for function-name interpolation in
  its error messages finds none. Mangled function/type names flow
  through `ProgramInfo.defs` (keyed by the mangled strings the
  loader produced) and are opaque to it. The `spawn` arg-0 rule
  (arg 0 not checked as a value) already exists from the v1.2 port
  and operates on the rewritten (mangled) name identically. Record
  this as checked, not assumed.
- **G40** — `ir_lower.fer` + `driver.fer`: the IR requires `main`.
  `ir_lower` reports `no 'fn main' found; every Ferra program needs 'fn main()'`
  when no root is named `main` (`ir_lower.fer:8853–8881`: `main_idx`
  from `fname == "main"`, `gnames` check, root lookup by
  `program_node_text == "main"`). The mangling exception (G19) keeps
  the root binary's `main` literally `main`, so binary targets lower
  unchanged. But a **library** target has no `main` by design — the
  driver must never call `ir_lower` for a lib target (see G47: the
  Rust CLI skips `--dump-ir` for libs and never lowers them, docs/design/V2.0.md
  §11 Q3). No `ir_lower` change; the carve-out is driver-side.

### P5 implementation notes (verified 2026-12-09)

`ferra-src-clean/types_typecheck.fer` (G30–G35): checker state `ck`
gains slot `TC_CK_CUR_PACKAGE = 13` (`TC_CK_NSLOTS = 14`); every
item registration goes through `tc_set_cur_item` (module + package
from the `vis_*` tables). `tc_check_visible` / `tc_is_visible`
enforce the package boundary before the module rule (prelude
items, package `""`, skip the module rule). `tc_disp` /
`tc_disp_path` route every item-name interpolation through the
display map (identity when unmapped); `Ty` renderings are NOT
routed — see the divergence below. The not-a-dependency hook
(`tc_package_first_seg_error`) runs for qualified calls, type
positions, and patterns (Rust hooks it there, but NOT for
`impl`-trait or bound lookups — Ferra matches); the unknown-function
hint (G34) follows the Rust code, not the docs/design/V2.0.md §5.3 paraphrase:
candidates are display values whose last segment equals the bare
name, excluding `{cur_package}::` prefixes, sorted alphabetically,
deduped, truncated to 3 (docs/design/V2.0.md says "dependency order" — the Rust
code sorts, and the Ferra port follows the code). `parser_parser.fer`
(G37): bounds now parse via `parse_path`; the stale `impl` message
(G38) updated. `expand_expand.fer`: `expand_disp` /
`expand_disp_path` (local copies — `types_typecheck.fer` mods
`expand_expand.fer`, so sharing `tc_disp` would be a mod cycle)
applied to the two `impl`-trait messages. `test_loader_project.fer`
grew 13 → 26 cases: `t1-typecheck`, `private-cross-package` (§8.2
case 7), `not-a-dependency-call` / `-unknown` / `-type` /
`-pattern` (case 8 and its type/pattern forms),
`hint-one-candidate` (case 9), `hint-two-candidates`,
`t4-typecheck`, `qualified-trait-bound` (G37), `cross-package-types`,
`unknown-type-display`, `arg-count-display`. §8.2 case 10
(ambiguous bare name) was already covered by the P4
`ambiguity-exact` case; case 11 (module escapes package) is covered
at predicate level only (`containment-predicate`, P3 — the full
error fires only via a symlinked module, which the Ferra test
harness cannot create); case 12 (lib `main`) by P3's
`lib-main-exact`.

Two bugs found and fixed during P5 verification (both pre-existing
latent issues, first exposed by the new checker reads):

- **Generated method fns had no `vis_packages` entry.**
  `expand_program` pushed `vis_names2` / `vis_modules2` /
  `vis_public2` for generated `__trait_...` / `__method_...` free
  functions but not `vis_packages2`, so the expanded program's
  `vis_names` was one entry longer than `vis_packages`. Nothing
  read `vis_packages` before P5, so it never fired; `tc_set_cur_item`
  reads it for every item, and any program with a trait impl crashed
  with `index out of bounds` in pass 3 (first seen on the
  `qualified-trait-bound` fixture; `test_typecheck.fer` also crashed
  on its trait cases). Fixed in `expand_expand.fer`: both sites now
  push `expand_vis_package(p, &loader_name)` (the impl's package,
  looked up from the loader's own vis record under the
  `__method_<target>_<name>` name). Belt-and-braces:
  `program_vis_module` / `program_vis_public` /
  `program_vis_package` in `modules_loader.fer` now return
  `""` / `0` on an out-of-range index instead of crashing, since
  the four `vis_*` tables are parallel by convention only.
- **`&` of a `&str`-typed binding miscompiles to a segfault.**
  The P5 edits first wrote `tc_disp(p, &name)` /
  `tc_disp_path(p, &name)` in `tc_infer_ident` and
  `tc_try_variant_call`, where `name` is already a `&str`
  parameter — the Ferra-written compiler accepted it but the
  callee received an empty/garbage slice, and `format!` on it
  segfaulted (`test_typecheck.fer` died with exit 139 on
  `oracle-unknown-var`). This is the §2 pitfall "never take `&`
  of a `&str`-typed binding", now confirmed with a crash: pass the
  `&str` directly (`tc_disp(p, name)`). All other P5 call sites
  pass `&string` where the binding is an owned `String` and are
  unaffected.

Known divergences (match Rust, or documented Ferra convention):

- The not-a-dependency error is located at the real AST node
  (line+col); Rust reports it at line 1 of the current item.
  Ferra convention is real columns.
- A `Ty` rendering can leak a mangled name (e.g. `found
  \`__ferra__text_utils__Config\``) — the Rust compiler does the
  same (probe-verified 2026-12-09), so `ty_to_string` was left
  alone. The P5 "no `__ferra__`" gate applies to the §8.2 e2e
  outputs, which contain no such case (grep over the
  `test_loader_project` / `test_typecheck` outputs: 0 matches).


### P6 implementation notes (verified 2026-12-09)

`ferra-src-clean/driver.fer` (G40–G49): `new` / `init` / `add`
(`driver_cmd_new` / `driver_cmd_init` / `driver_cmd_add`,
`driver_write_new_package`, `driver_insert_dependency_line` —
the insertion algorithm matches Rust byte-for-byte, verified
against a Rust `ferra add` probe for the no-section case);
discovery walk-up (`driver_discover_manifest`); selection
(`driver_select_package`, single-exit style); resolve+lock
(`driver_resolve_and_lock`, `driver_resolve_workspace_union` —
empty workspace reports a clean error instead of Rust's
`members[0]` panic); roots (`driver_project_roots`,
`driver_check_target`, `driver_build_program`); execution
(`driver_run_one_package[_g]`, `driver_run_workspace`,
`driver_run_project`); `driver_run` restructured (new/init/add
dispatch, flag-first parsing, project vs single-file dispatch).
Version synced to `ferra 2.0.0` (`driver_version()`, help first
line + project sections/flags); no `--target` / `fmt` / `lsp`
(G51); `ferra run` prints the shell-command note, exit 0 (G50).
`loader_program_failed` made `pub` in `modules_loader.fer`.

Three bugs found and fixed during P6 verification:

1. **Own-lib root overwritten (T5).** `driver_project_roots`
   indexed roots by graph package index, so a bin target's root
   overwrote the package's own lib root at the same index and
   bare `greet()` calls from `src/lib.fer` failed with
   `unknown function`. Fixed by making the loader's roots a
   FLAT list (`loader_load_project` gains a parallel
   `target_pkgs: &Vec<i32>`; Phase A iterates roots, the
   lib-`fn main` check iterates roots, the module-vs-dep clash
   uses `loader_root_for_pkg`); `DriverRoots` gains `pkgs`;
   `test_loader_project.fer` helpers (`t_place` pushes flat
   entries, `t_roots_init` deleted) updated at all 25 sites.
2. **`&` of a String struct field (workspace lockfile).**
   `driver_run_project` passed `&sel.lockfile_dir` to
   `driver_run_workspace`; the callee received a garbage slice,
   so `--workspace` builds wrote `ferra.lock` and `target/` into
   the cwd instead of the workspace root (and lockfile sources
   came out as `path+../tmp/...`). Probe-verified under both
   compilers: `&s.name` (String field) yields a garbage pointer
   AND length (len 132029963288624 in one probe), while `&` of
   Vec fields works and direct field access works — the
   documented rule (`manifest_manifest.fer:26`, §2 pitfall 3) is
   load-bearing. Fixed by copying the field out with
   `format!` first (the `-p` path already did this, which is
   why only `--workspace` was affected). One stray repo-root
   `ferra.lock` from the buggy build was deleted.
3. **Value-position `match` with a diverging arm
   (`driver_cmd_add`).** `let text = match ... { Err(e) => {
   ...; return 1; } }` is accepted by the Rust compiler but
   rejected by stage-1 ("arms have different types: `String`
   vs `()`", §2 pitfall 5). Rewrote to the statement form.

Verification: `test_driver.fer` grows 56 → 94 cases (pure-function
`new`/`insert_dependency_line` tests, `discover_manifest`
errors, in-test fixtures under `/tmp/ferra-driver-test` for
T1/T5/T3/lib-only/new-package; `check_clean_driver_outputs.sh`
updated 56 → 94). Harness: 20 matched, 2 mismatched — the 2 are
`--dump-ir` for `hello.fer`/`fib.fer` only: the Ferra optimizer
(`ir_opt.fer`) folds integer constants only, while the Rust
optimizer also folds float constants in the float prelude
(`0 as f64 / 10 as f64` → `f64(0x0)`). Proven pre-existing, not
a P6 regression: the untouched v1.3-era `clean-stage2`
(`ferra 1.2.0`) produces IR that also differs from Rust, and is
byte-identical to current stage-1 IR for `hello.fer`.
Observable behaviour is identical (all runtime gates pass).
Float constant folding in `ir_opt.fer` is a separate follow-up,
not done in P6.


### P7 implementation notes (verified 2026-12-09)

New harness `ferra-src-clean/check_port_e2e.sh` (59 cases):
every fixture is built twice in mirrored dirs
(`$WORK/rust/<case>`, `$WORK/s1/<case>`); combined
stdout+stderr and the exit code are compared after
normalising the dir prefixes, built binaries are executed
and their stdout compared byte-for-byte, lockfiles are
compared with `cmp`. T1 42, T2 7/7 (one `d` in lockfile),
T3 `-p wc` 42 + `--workspace` + virtual-root error, T4
42/43, T5 `a 1`/`b 1` + multi-bin errors, T6 whole
`new`/`init`/`add` flow (per-command outputs + source trees
via `diff -r`), T7 not-found/stale/locked-ok + lockfile
format, T1 `--locked` byte-identical rebuild, workspace
lockfile deterministic across rebuilds. §8.2 negatives 1–6,
13 (six bad-manifest variants), 14, 16 compare exactly;
negatives 7–12 compare message-exact with locations
normalised (see divergences below). T8 is not applicable
(no `--target` in the Ferra driver, G51).

One driver bug found and fixed in P7: `program_to_error`
(`modules_loader.fer`) passed the loader's `err_message`
straight to `diag_at`, but the loader's messages
inconsistently carry the `"error: "` prefix (ambiguity,
lib-main, collision, containment, module-vs-dep do;
"cannot find module" does not) while `diag_render` always
adds it — so the driver printed `"error: error: ..."` for
loader errors (e2e neg10/neg12). Fixed with
`loader_strip_error_prefix` in `program_to_error` (the
loader's own `err_message` keeps the prefix, matching Rust
and the `test_loader_project` pins). The fix itself almost
reintroduced pitfall 3 (`&p.err_message` — a `&` of a String
struct field); the message is copied out with `format!`
first.

Documented divergences (asserted in the harness, not
papered over):

- **Error locations.** Typecheck errors: Rust reports the
  current item's start (1:1); the Ferra driver reports the
  real call-site column (P5, "Ferra convention is real
  columns"). Loader errors: Rust uses paths relative to the
  package dir (`src/main.fer`); the Ferra loader records
  absolute paths. Parse errors: Rust renders
  `at <line>:<col> in <file>`, Ferra renders
  `at <file>:<line>:<col>`. The harness compares message
  text exactly and normalises locations for neg7–neg12.
- **Lib-main trailing location.** Rust prints the lib-main
  loader error verbatim (its message already embeds
  `in src/lib.fer:1:1`); the Ferra driver appends the
  error's own file (`at <abs>/src/lib.fer:1:1`), duplicating
  the embedded location. Message text is identical.
- **§8.2 case 11 (symlink).** The true case-11 fixture is a
  symlinked module (`src/other.fer` → `outside.fer`): Rust
  rejects it ("resolves outside the package directory");
  the Ferra loader is lexical and loads it (G22 blind
  spot). The harness asserts this divergence exactly
  (Rust fails, Ferra checks ok). The literal
  `mod ../../outside;` form is a parse error in BOTH
  compilers (same message, format-normalised).
- **`ferra run` in project mode** prints the shell-command
  note instead of executing (G50); asserted exactly.


### P8 implementation notes (verified 2026-12-09)

Re-bootstrap from `ferra-src-clean/main.fer` (bootstrap skill):
port-stage1 built by the Rust compiler (2.6 s), port-stage2
built by port-stage1 (20.7 s), port-stage3 built by
port-stage2 (19.6 s). Sizes: stage-1 2,929,092 bytes,
stage-2 and stage-3 2,931,165 bytes each, `cmp` exit 0 —
byte-identical, stage-3 kept. (Stage-1 vs stage-2 are NOT
expected to be identical: different builders.) Stage-2
rebuild measured with `resource.getrusage`: 19.9 s wall,
max RSS 718 MB — under the 1 GB gate (the v1.0-era stage-2
build peaked at 2278 MB; the slab/freelist allocator from
the RAM optimisation work shows here). All three stage
binaries report `ferra 2.0.0`.

Full gates under port-stage2 (all green): `cargo test`
329+9; `test_manifest` 43/43, `test_resolve` 26/26,
`test_loader_project` 26/26, `test_typecheck` 63/63,
driver suite 94/94; fib 55 from both stage-2 and
stage-3-built binaries (byte-identical), wc 4 13 75;
traits/floats/threads spawn 5050, mutex 4000, channels mpsc
1000, pipeline 110; e2e harness 59/59 with
`FERRA_BIN=$PWD/ferra-src-clean/port-stage2` (the harness
`cd`s into fixture dirs, so a relative `FERRA_BIN` fails
with "not found" — pass an absolute path). `packages/wc`
proof: `examples/wc.fer` moved into a package depending on
`text-utils` (with a `text_utils::double(21) == 42`
assertion) builds under port-stage2 and prints 4 13 75
(docs/design/V2.0.md §8 layout-as-proof).

Docs updated in P8: `.agents/plan.md` (the "Ferra-written
compiler does not yet support v2.0 projects" limitation
removed; version-sync line updated — both compilers now
report `ferra 2.0.0`), `docs/INDEX.md` (docs/self-hosting/PORT-V2.0.md entry:
P0–P8 done), docs/SPEC.md §8.1 (Ferra-written compiler now
supports v2.0 projects).

## 6. CLI / driver: project mode

### Rust behaviour

- `src/main.rs`, `main()` dispatch (~1549): `new` / `init` / `add` /
  `fmt` / `lsp` subcommands; `build` / `run` / `check` take an
  optional `.fer` file as `args[2]` — a file argument means
  single-file mode, no file argument means project mode
  (`run_project`). `.fer` + project flags →
  `error: cannot combine a .fer file argument with project flags (-p, --manifest-path, --locked)`.
  Missing file / non-`.fer` file are usage errors (exit 2).
  `run` on a Windows target →
  `error: cannot run a windows-x86_64 binary on this host; build it with 'ferra build' and run it on Windows or under Wine`.
- `discover_manifest` (~557): `--manifest-path` must be a file
  (`error: --manifest-path '<p>' is a directory; pass a ferra.toml file`,
  `error: file not found: <p>`); otherwise walk up from the cwd
  looking for `ferra.toml`; none found →
  `error: could not find ferra.toml in this directory or any parent directory; run 'ferra new' to create a project, or pass a .fer file to build it directly`.
- `select_package` (~603): `-p` + `--workspace` →
  `error: cannot combine -p and --workspace`; `--workspace` without a
  `[workspace]` section →
  `error: --workspace requires a workspace manifest (no [workspace] section in this ferra.toml)`;
  `-p <unknown>` in a workspace →
  `error: unknown package '<p>' in workspace; members are: a, b`;
  `-p <unknown>` for a single package →
  `error: unknown package '<p>'; this manifest defines package '<name>'`;
  virtual workspace with no `-p` →
  `error: 'ferra.toml' is a virtual workspace; pass -p <package> or cd into a member package`;
  a member with `[workspace]` → the nested-workspace error (G17);
  a member without `[package]` →
  `error: workspace member at ... has no [package] section`.
  Name matching is after normalization (`-p text-utils` and
  `-p text_utils` both match).
- `resolve_and_lock` (~686): resolve, then `--locked` → verify (G16)
  or write-if-changed and print `ferra.lock updated` on **stdout**.
  `resolve_workspace_union` (~700): resolve every member, merge
  (same normalized name with different version/source →
  `error: version conflict for package '...' across workspace members: ... vs ...`),
  one lockfile at the workspace root. `project_roots` (~741):
  transitive-dependency closure only (in graph order, deps first);
  a dependency without a lib →
  `error: package 'x' has no library target and cannot be used as a dependency`;
  missing lib/bin root →
  `error: cannot find library target '...' (looked for src/lib.fer) in package '...'` /
  `error: cannot find binary target 'app' (looked for src/main.fer) in package 'app'`.
  `run_one_package` (~892): `check` loads + checks each target
  (lib + all bins) and prints
  `ok: <name>: parsed <N> items, typechecked ok, borrowchecked ok`;
  `build` on a lib-only package →
  `error: package '<name>' has no binary targets to build; use 'ferra check' to check it`;
  `run` with several bins and no `--bin` →
  `error: package '<name>' has multiple binary targets (tool-a, tool-b); pass --bin <name> to choose one`;
  `--bin <unknown>` →
  `error: package '<name>' has no binary target '<bin>'`;
  output `target/<name>` (`.exe` on Windows), `built target/<name>`
  on stderr per binary; `--output` in project mode →
  `error: --output is only valid in single-file mode; project builds write to target/`.
  `run_workspace` (~1032): `ferra run --workspace` →
  `error: 'ferra run --workspace' is not supported; pass -p <package> to run one member`;
  `build --workspace` skips pure-library members (checked as part
  of dependents).
- `cmd_new` (~1146) / `cmd_init` (~1178) / `cmd_add` (~1222): `new`
  validates the name (`validate_package_name`, line 2 in the error),
  refuses a non-empty directory
  (`error: directory 'hello' already exists and is not empty`),
  writes `ferra.toml` (`[package] name/version/edition + [dependencies]`,
  `[lib]` for `--lib`), `.gitignore` (`/target`), `src/main.fer`
  (`fn main() { println!("hello, ferra"); }`) or `src/lib.fer`
  (`pub fn hello() -> String { String::from("hello from <name>") }`),
  prints `created package '<name>' at ./<name>` + the file list.
  `init` takes the name from the cwd's last component and refuses a
  non-empty directory unless it contains only `.git`
  (`error: current directory is not empty; use 'ferra new <name>' instead`),
  prints `created package '<name>' at .`. `add` parses
  `add <name> --path <dir> [--version <req>]`, verifies the target
  exists and has a `ferra.toml` whose package name matches
  (`error: package at '<dir>' is named 'x', not '<name>'`;
  `error: cannot find '<dir>'`; `error: '<dir>' has no ferra.toml; a dependency must be a package`),
  errors if the dependency already exists
  (`error: dependency '<name>' already exists in ferra.toml; edit the file directly to change it`),
  inserts the line textually after the last `[dependencies]` entry
  (or appends a new section) preserving every other byte
  (`insert_dependency_line`), warns on stderr when `--version` is
  not satisfied by the target's actual version
  (`warning: '<name>' is version 0.1.0, which does not satisfy ^0.2.0; 'ferra build' will fail until this is fixed`),
  prints `added dependency '<name>' to ferra.toml`. `add` does not
  build and does not touch the lockfile.
- `--help` gains the project commands (§6.1); `--version` prints
  `ferra 2.0.0` (bumped only after verification, `.agents/AGENTS.md` §6).
  `ferra check` in project mode still writes/updates `ferra.lock`.

### Ferra compiler today — single-file CLI only

- `driver.fer`, `driver_run(args)` (~230): `args.len() < 2` → help,
  exit 0; `--help` / `-h`, `--version` / `-V`; anything else must be
  `build` / `run` / `check`, else `error: unknown command: <cmd>` +
  `Run 'ferra --help' for usage.`, exit 2. `args.len() < 3` →
  `error: ferra <cmd> needs a file, e.g. ferra <cmd> main.fer`,
  exit 2. The file is read first (`error: file not found: <file>`,
  exit 2), must end with `.fer` (`error: expected a .fer file, got: <file>`).
  Flags after the file: `--dump-ast`, `--dump-ir`, `--dump-tokens`,
  `--stop-after-*`, `--output <path>` / `--output=<path>`;
  `--emit-asm` / `--emit-elf` / `--direct` are unknown-flag errors;
  anything else → `error: unknown flag: <f>`, exit 2. `--` splits
  program args. Pipeline: `loader_load_program` → `expand_program` →
  `typecheck_check_with_info` → `borrowck_check` → (`check`: optional
  `--dump-ir` lowering + `ok: parsed <N> items, typechecked ok, borrowchecked ok`)
  → (`build`/`run`: lower → optimise → codegen → `write_bytes` +
  `set_executable`, `built <path>` on **stderr** via `eprintln!`).
  `run` does **not** execute (header: "Ferra v1.0 has no process
  spawning"); it prints the shell command as a note.
- `driver_version()` (`driver.fer:98`) returns `"ferra 1.3.0"`;
  `driver_help()` (`:102`) says `Ferra 1.3.0 — …`.
  `test_driver.fer:414,419` assert the help contains `Ferra 1.3.0`
  and `driver_version() == "ferra 1.3.0"`.
- `main.fer` is entry-point only: `mod driver;`, `fn main` reads
  `std::env::args()`, calls `driver_run`, returns the code.
- Known deviations (header): errors print with `println!` (stdout),
  not stderr — the Ferra driver has no `eprintln!` in v1.0 per the
  header, though the code now uses `eprintln!` for the `built` notice
  (the header comment is stale on that point; behaviour: build
  notices go to stderr, errors to stdout — the port must preserve
  whichever stream each message uses today, and note the Rust CLI
  prints all errors to stderr).

### Gaps

- **G41** — `driver.fer`: `new` / `init` / `add` subcommands with the
  exact Rust file contents, messages, and exit codes (2 for usage /
  validation errors, 1 for I/O errors, 0 on success). Needs
  `create_dir_all` (G01) for `hello/` + `hello/src/` and
  `std::fs::write` (already present) for the three files. `new`'s
  name validation is `validate_package_name` (G06) with the manifest
  path `"<name>/ferra.toml"` and line 2 in the error. `init` needs
  the cwd's last component as the name — `current_dir` (G03) + a
  last-segment split — and the "only `.git`" emptiness check, which
  needs a directory listing (G02) to enumerate the cwd. `add` needs
  the textual insertion (`insert_dependency_line` equivalent: find
  `[dependencies]`, insert after its last non-empty non-comment line,
  else append `\n[dependencies]\n<entry>\n`) with byte preservation —
  implement over `String::lines()` + rejoin, being careful that
  rejoining preserves the file's trailing newline exactly (the Rust
  test asserts the rest of the file is byte-identical; a naive
  `lines().join("\n")` that drops a trailing `\n` or normalizes
  `\r\n` fails it). `add`'s pre-edit verification reads the target
  manifest (G05/G06) and the current manifest (to test for an
  existing dependency) — both through the new parser, not by string
  search.
- **G42** — `driver.fer`: manifest discovery walk-up. From the cwd
  (G03), test `<dir>/ferra.toml` (existence probe: `read_to_string`
  succeeds — or a future `exists` std fn; do not invent one
  silently), then strip the last path segment and repeat until the
  root. String code only: no path-parent API exists in Ferra. The
  error when nothing is found is the exact §4.5 sentence. Note the
  Rust walk uses `current_dir` + `Path::pop`; the Ferra version must
  handle a cwd of `/` (no parent — stop) and trailing slashes.
- **G43** — `driver.fer`: `--manifest-path <path>` — must be a file
  (a directory argument is the `error: --manifest-path '...' is a directory; pass a ferra.toml file` error — detecting "is a
  directory" needs either `read_dir` succeeding on it (G02) or a
  failed `read_to_string` with a directory-specific error, which
  Ferra does not expose; decide at implementation time and record
  the approximation), missing file is `error: file not found: <p>`.
  The build then runs as if invoked from that manifest's directory:
  relative dependency paths resolve from there, and `target/` +
  `ferra.lock` live there (so the driver must thread a "project
  dir" through resolution, locking, and output — not the process
  cwd).
- **G44** — `driver.fer`: project-mode dispatch. `build`/`run`/`check`
  with no `.fer` argument → project mode; a `.fer` argument plus any
  of `-p` / `--manifest-path` / `--locked` →
  `error: cannot combine a .fer file argument with project flags (-p, --manifest-path, --locked)`;
  `--output` in project mode →
  `error: --output is only valid in single-file mode; project builds write to target/`;
  `--lib` outside `new`/`init` is a usage error (Rust:
  `error: --lib is only valid with 'ferra new' / 'ferra init'`);
  `run` with a Windows target is N/A (no `--target` flag, §0.2).
  Flag parsing must accept both `--flag value` and `--flag=value`
  forms (the existing driver already handles `--output=`; the Rust
  `parse_flags` accepts both for `--manifest-path`, `-p`/`--package`?,
  `--bin` — check the exact Rust flag spellings in `src/main.rs`
  `parse_flags` before writing the Ferra parser: `-p` is short for
  `--package`, and `--workspace`, `--locked`, `--bin`, `--target`,
  `--manifest-path`, `--dump-ir`, `--dump-ast`, `--dump-tokens`,
  `--output` are the long forms).
- **G45** — `driver.fer`: package selection (`select_package`
  equivalent) — `-p` vs `--workspace` conflict, `--workspace`
  without `[workspace]`, unknown `-p` (listing members), virtual
  workspace with no `-p`, nested-workspace member error, member
  without `[package]`. All with the exact Rust messages. Member
  manifests are parsed with G05/G06; member dirs come from G17.
  The selected package's manifest + the lockfile dir (workspace root
  vs package dir — docs/design/V2.0.md §11: the lockfile lives next to the
  **discovered** manifest) must be threaded through to resolution
  and output.
- **G46** — `driver.fer`: project build/run/check execution.
  Per-target merged programs via `loader_load_project` (G18) with
  roots from `project_roots` (G09 + the transitive-closure +
  lib/bin existence errors); each binary target is a separate merged
  program (a dependency is loaded once per target program); output
  `target/<name>` under the lockfile dir (`create_dir_all` for
  `target/`, G01), `built target/<name>` on stderr per binary;
  `build` builds all bins; `run` builds then prints the shell-command
  note (it cannot execute — G50) for the single binary or the
  `--bin` one, with the multiple-bin / unknown-`--bin` errors;
  `check` checks the lib (if any) plus all bins, printing
  `ok: <name>: parsed <N> items, typechecked ok, borrowchecked ok`
  per target (note the Rust per-target label — the Ferra driver's
  current `check` line has no label; project mode needs the label).
  `ferra run --workspace` is the "not supported" error. Pure-library
  members are skipped by `build --workspace` but checked by
  `check --workspace`.
- **G47** — `driver.fer`: the lib-`check` carve-out (G40). `check`
  for a library target must run load → expand → typecheck →
  borrowcheck only, and must **not** call `ir_lower` (which
  hard-requires `main`) and must skip `--dump-ir` for libs (the Rust
  CLI does both). The `ok: <lib-name>: parsed …` line is still
  printed. A `build` on a lib-only package is the
  `error: package '<name>' has no binary targets to build; use 'ferra check' to check it` error.
  Also: `ferra check` in project mode still writes/updates
  `ferra.lock` (resolution happens before checking) — the driver
  must not skip the lockfile step for `check`.
- **G48** — `driver.fer`: `--locked` wiring — resolve, then verify
  (G16) or write-if-changed and print `ferra.lock updated` on
  stdout (note: stdout, unlike the `built` line which is stderr).
  `--locked` applies to `build`/`run`/`check` and to `--workspace`
  (via the union graph). A stale/missing lockfile aborts before any
  compilation.
- **G49** — `driver.fer:98,102` + `test_driver.fer:414,419`: version
  sync to `2.0.0` (`ferra 2.0.0` / `Ferra 2.0.0`), plus the new
  `--help` text (project commands, same format as the existing help;
  review it against docs/design/V2.0.md §6, not invented at the keyboard).
  The `s1-version` harness check
  (`check_clean_driver_outputs.sh:108`) compares stage-1 vs Rust
  `--version` — it passes once both report `2.0.0`. Also check
  `main.fer` and any other `1.3.0` literal (the PORT-V1.2-V1.3 grep
  found only the two driver sites; re-grep at implementation time).
- **G50** — Documented deviation, unchanged: `ferra run` (single-file
  and project mode) cannot execute the built program — Ferra has no
  process spawning. The driver prints the shell command note, exit 0
  on a successful build. Do not "fix" this by adding process
  spawning to the port; that is a separate language feature.
- **G51** — Out of scope, record: `ferra fmt` and `ferra lsp` have no
  Ferra-driver counterpart and are not part of this port. The Ferra
  driver reports `error: unknown command: fmt` / `lsp` today, and
  will keep doing so. If Dat later wants them in the Ferra compiler,
  that is a separate port (the formatter is a token-stream rewrite,
  the LSP a stdio JSON-RPC server — both large, neither needed for
  packages).

## 7. Test coverage

### Ferra compiler today

- `test_loader_expand.fer` (47 tests in the v1.3 port baseline),
  `test_typecheck.fer` (63), `test_borrowck.fer` (53),
  `test_ir.fer` (21 + 1 documented difference), `test_codegen_smoke.fer`
  (4), `test_codegen.fer` (19 + 1), `test_driver.fer` (56),
  `test_lexer.fer` (13), `test_parser.fer` (32) — total 308 passed +
  2 documented differences under `port-stage2` (docs/self-hosting/PORT-V1.2-V1.3.md
  §0.5). No test mentions manifests, packages, TOML, or lockfiles
  (verified by grep for `ferra.toml` / `package` in
  `ferra-src-clean/test_*.fer` — no hits outside this doc).
- The Rust-side fixtures already exist and are the e2e oracle:
  `tests/packages/` (`t1-text-utils`, `t2-diamond`, `t3-workspace`,
  `t4-collisions`, `t5-multibin`), built by the subprocess harness
  `e2e_proj_checked_in_fixtures` in `src/main.rs`, which also covers
  the §8.3 lockfile-reproducibility gate (T1 rebuilds byte-identically
  under `--locked`).

### Gaps

- **G52** — Driver coverage, following the PORT-V1.1 pattern (new
  fixtures + driver counts updated). New `test_manifest.fer` (or
  cases under `ferra-src/manifest_cases/`): full-example parse,
  lib+bins, virtual workspace, unknown section/key (with line
  numbers), duplicate key, bad name, `std` reserved, prerelease,
  bad version, unsupported requirement/key, missing field, caret
  rules incl. `^0.2.3` / `^0.0.3` boundaries, `overlaps`, compiler
  compat (too-old / edition-2). New `test_resolve.fer` /
  `test_lockfile.fer`: T1 graph order + sources, diamond-once,
  mismatch/conflict/cycle/same-name/normalized-duplicate/self-dep
  errors, two-spellings-load-once, lockfile exact text, write-if-
  changed (mtime), stale `--locked`, unsupported lockfile version.
  These tests need temp directories with manifests — the Ferra test
  drivers run as compiled programs, so the fixtures must be created
  by the test program itself (via `std::fs::write` + `create_dir_all`,
  G01) or shipped as files under `ferra-src-clean/` and read
  relative to the cwd — decide at implementation time; the Rust
  tests use `std::env::temp_dir()` (no Ferra equivalent — G03 only
  gives the cwd, so tests likely use a fixed `./tmp-…` dir under
  the repo root, cleaned up afterwards).
  Extend `test_loader_expand.fer`: mangled names in `--dump-ast`,
  collision error, lib-`main` error, module-outside-package error,
  ambiguity error, builtin-impl rename. Extend `test_typecheck.fer`:
  not-a-dependency (direct + transitive), private cross-package,
  unknown-function hint (1 and 2–3 candidates), qualified trait
  bounds (G37). Extend `test_driver.fer`: version `2.0.0` (G49),
  `new`/`init`/`add` outputs, project `build`/`check` outputs.
- **G53** — End-to-end fixtures under the ported compiler: the
  `tests/packages/` T1–T5 fixtures must build + run under
  port-stage2 (and port-stage3) with byte-identical stdout to the
  Rust compiler (T1 `42`, T2 `7`/`7`, T4 `42`/`43`, T5 both bins,
  T3 `-p wc` / `--workspace` / virtual-root error), plus the §8.2
  negative cases 1–16 with exact error strings, plus T7 lockfile
  behaviour (delete → `--locked` not-found; bump 0.1.0 → 0.1.1 →
  `--locked` stale; rebuild → updated), plus the T1 `--locked`
  byte-identical rebuild gate. T8 (Windows) is **not** applicable
  (no `--target` in the Ferra driver, §0.2). No flake loop is needed
  (no threads/channels involved — resolution is deterministic), but
  the glob-expansion sort (G17) and lockfile sort (G14) must be
  verified by running the workspace fixture repeatedly and diffing
  `ferra.lock`.
- **G54** — Re-bootstrap (after the port): rebuild stage-1 (Rust) →
  stage-2 → stage-3 from `ferra-src-clean/main.fer`; gate is stage-2
  vs stage-3 byte-identical (`cmp` exit 0, keep the stage-3 file),
  fib 55 from both stage-2/3-built binaries, wc `4 13 75`, and the
  full Ferra driver suite green under port-stage2 (current baseline:
  308 pass + 2 documented differences). Expect stage binaries to
  grow (the v1.1 port added ~252 KB; the v1.2/v1.3 port added ~155 KB
  stage-1→stage-2); record the sizes. Watch build RSS/time: the
  loader now holds per-package tables and the resolver holds the
  graph — the driver `check` on the compiler's own sources is the
  large-file case; re-measure RSS against the 213 MB v1.3 figure and
  the 1 GB gate (docs/design/V2.0.md §8.3), do not assume.
- **G55** — Docs (implementer step, not this assessment): update
  `.agents/plan.md` (remove "Ferra-written compiler does not yet
  support v2.0 projects" and the version-sync line), `docs/INDEX.md`
  if a doc is added, and docs/SPEC.md §8.1 with one line noting the
  Ferra-written compiler now supports v2.0 projects (plus fix the
  docs/SPEC.md:289 "absent (means caret)" sentence, §0.3). No SPEC
  semantics change: the port implements the existing spec.

## 8. Phased implementation order

Phases are ordered by dependency; do not start a later phase until
the earlier one's gates are green. Each phase ends with `cargo test`
+ the Ferra driver suite under a fresh stage-1 built from
`ferra-src-clean/main.fer`. The P0 Rust-side std work is a
prerequisite for everything Ferra-side — it must land and be
verified before P1 writes any Ferra code that calls the new
functions.

| Phase | Work | Gaps | Depends on | Gate |
|---|---|---|---|---|
| **P0** | Rust baseline + new `std` functions. Add `std::fs::create_dir_all`, `std::fs::read_dir`, `std::env::current_dir` to the Rust compiler (typecheck arms + runtime helpers, both emitters if the asm path needs them — the Ferra driver uses direct ELF only, so the ELF path is the gate). Rebuild stage-1; verify the three functions from a Ferra probe program. | G01–G03 | — | `cargo test` green (326+new); probe program lists a dir, creates a dir, prints the cwd under stage-1 |
| **P1** | Manifest model + TOML-subset parser in Ferra (`manifest_manifest.fer`): parser, validation, `Version`/`VersionReq`, compat check. No loader or CLI changes yet. | G05–G08 | P0 | New driver tests for every `src/manifest.rs` unit-test case; error strings byte-identical incl. line numbers |
| **P2** | Resolution + lockfile (`resolve_resolve.fer`, `lockfile_lockfile.fer`): graph walk, cycle/conflict/duplicate/self-dep errors, topo order, lockfile render/parse/verify, workspace glob expansion. | G04, G09–G17 | P1 | T1/T2 graphs resolve; all §8.2 cases 1–6, 14–15 errors exact; lockfile text byte-identical to Rust output |
| **P3** | Loader: `load_project`, index, mangling, collision check, containment (lexical), lib-`main` check, module-vs-dep clash, `Program` extensions, per-file package attribution. | G18–G24, G28, G29 | P2 | T2/T4 fixtures load in-process with the right internal names; collision / lib-main / ambiguity errors exact; single-file mode byte-identical to v1.3 |
| **P4** | The rewriter (the big AST walk) + builtin-impl rename. **DONE and verified 2026-12-09**: `rw_*` in `modules_loader.fer`, hooked into pass 2 (copy arena → rewrite → rebuild → merge); `test_loader_project.fer` 13/13 under Rust compiler AND fresh stage-1 (`/tmp/stage1-p4b`); ambiguity error byte-exact; builtin-impl rename verified (package-local by design, matching Rust ground truth); two pre-existing `loader_remap` bugs fixed (type-param walk, TraitMethod params). | G25–G27 | P3 | T1/T4/T5 programs rewrite correctly (`--dump-ast` shows mangled names, calls resolve); `spawn` arg-0 still a name; trait-method check still passes |
| **P5** | Type checker: current-package state, visibility boundary, not-a-dependency, unknown-function hint, display routing; parser bound extension. **DONE and verified 2026-12-09**: `test_loader_project.fer` 26/26 and `test_typecheck.fer` 63/63 under both the Rust compiler and a fresh stage-1 (`/tmp/stage1-p5b`); `cargo test` 329+9 green; fib 55, wc 4 13 75, spawn 5050, mutex 4000, mpsc 1000, pipeline 110 under stage-1; driver suite 56/56 under stage-1; no `__ferra__` in any e2e output (grep). §8.2 cases 7–12 exact (case 11 at predicate level — see notes). | G30–G35, G37, G38 | P4 | §8.2 cases 7–12 errors exact; T1/T4 typecheck; no `__ferra__` string in any user-facing error (grep the e2e outputs) |
| **P6** | Driver/CLI: `new`/`init`/`add`, discovery walk-up, `--manifest-path`, `-p`/`--workspace`, `target/` output, `--bin`, `--locked`, lib-`check` carve-out, `--help`, version sync. **DONE and verified 2026-12-09**: T1 42, T2 7/7, T3 `-p wc` 42 + `--workspace`, T4 42/43, T5 `a 1`/`b 1` + multi-bin errors, T6 `new`/`init`/`add` trees and messages byte-exact, T7 `--locked` not-found/stale exact; `ferra.lock updated` prints once on first build only; version `2.0.0` (`--version`, help, `check_clean_driver_outputs.sh` s1-version MATCH); `cargo test` 329+9 green; `test_manifest` 43/43, `test_resolve` 26/26, `test_loader_project` 26/26, `test_typecheck` 63/63, driver suite 94/94 (56+38 new project cases) under a fresh stage-1 (`/tmp/stage1-p6`); fib 55, wc 4 13 75, spawn 5050, mutex 4000, mpsc 1000, pipeline 110 under stage-1; harness 20/22 (only the 2 pre-existing dump-ir float-folding mismatches — see notes). | G40–G49 | P5 | T3/T5/T6 pass; §8.2 case 16; `ferra.lock updated` prints once; version `2.0.0` |
| **P7** | Tests + e2e fixtures under port-stage2. **DONE and verified 2026-12-09**: new harness `ferra-src-clean/check_port_e2e.sh` — **59 passed, 0 failed** (T1–T7 incl. T7 lockfile behaviour, T1 `--locked` byte-identical rebuild, workspace lockfile determinism; §8.2 negatives 1–16, incl. the symlink case 11 asserted as a divergence, see notes). Run under fresh stage-1 (`clean-stage1`); P8 re-runs it under port-stage2. Driver suite 94/94; `cargo test` 329+9. | G52–G53 | P6 | All T1–T7 fixtures byte-identical to Rust; §8.2 negatives 1–16 exact; driver suite green (308+new) |
| **P8** | Re-bootstrap stage-1 → 2 → 3, full driver suite under port-stage2, docs. **DONE and verified 2026-12-09**: port-stage1 (Rust, 2,929,092 bytes, 2.6 s) → port-stage2 (20.7 s, 2,931,165 bytes) → port-stage3 (19.6 s, 2,931,165 bytes); **port-stage2 vs port-stage3 byte-identical** (`cmp` exit 0, stage-3 kept). Stage-2 rebuild peaks at 718 MB RSS (under the 1 GB gate; v1.0-era stage-2 build peaked at 2278 MB). Full gates under port-stage2: fib 55 (stage-2 and stage-3 binaries byte-identical), wc 4 13 75, `packages/wc` (with text-utils) 4 13 75, traits/floats/threads (5050/4000)/channels (1000/110), driver suite 94/94, e2e harness 59/59, `cargo test` 329+9. | G54–G55 | P7 | Stage-2 vs stage-3 byte-identical; drivers green; `.agents/plan.md` updated |

Notes on the order:

- **P0 before P1** because the Ferra manifest/resolver code cannot
  even be compiled by stage-1 until the Rust compiler exposes the
  new `std` functions — and stage-1 is rebuilt from the Rust
  compiler, so the Rust change must land first. This is the one
  phase that touches `src/*.rs`.
- **P1 before P2** because everything reads manifests; the parser is
  also the most string-heavy new code, so it gets its own phase and
  its own driver tests before anything depends on it.
- **P3 before P4** because the rewriter needs the index and the
  mangled names; writing the walk first means compiling against
  tables that do not exist.
- **P4 before P5**: the type checker operates on the rewritten
  program — checking an unrewritten program would resolve bare names
  across packages (the exact bug the port exists to fix) and produce
  false passes.
- **P5 before P6**: the CLI is a thin shell over load + check +
  build; a CLI bug is debugged against a checker that is already
  known-good.
- **P6's version sync is last among the driver changes** so the
  `s1-version` harness check goes red only at the end, not
  mid-port. (It goes red the moment the Rust compiler reports
  `2.0.0` while the Ferra driver still reports `1.3.0` — that
  mismatch is already the status quo in this tree, since the Rust
  side bumped to 2.0.0 in the v2.0 work while the Ferra driver
  still says `1.3.0`.)
- **P7's `--locked` reproducibility gate is a gate, not a nicety**:
  a lockfile whose bytes vary run to run (unsorted members, hash
  order) breaks CI. Diff `ferra.lock` across repeated builds.

## 9. Risks (ranked)

1. **The reference rewriter (G25).** The largest new code in the
   port and the sharpest edge: a whole-AST walk over the flat arena
   that must touch every reference form (calls, types, bounds,
   patterns, struct literals, variants, consts, impl targets,
   `spawn` arg 0) and patch exactly the right `strs` slots. A missed
   form silently mis-resolves (a call binds to the wrong package's
   function, or fails to bind at all); a wrong slot patched as a
   string index corrupts the program silently — the failure is a
   miscompile, not a compiler error. Mitigation: port `RewriteCtx`
   arm-by-arm against `src/modules.rs`, with a dedicated
   `--dump-ast` test per reference form (call, type, bound, pattern,
   struct literal, variant, const, `spawn`) before the type-checker
   phase; the `loader_remap` slot table is the authoritative guide
   to which slots are strings.
2. **No `canonicalize` (G04, G09, G22).** Identity, containment, and
   lockfile `source` paths are all lexical in Ferra where the Rust
   side uses canonical paths. Two spellings of one directory that
   the normalizer fails to collapse load twice (duplicate-item
   errors or, worse, two copies of one package's state); a symlinked
   module escaping its package is undetectable; a `source` path
   computed lexically can disagree with the Rust lockfile for exotic
   spellings, breaking the T1 `--locked` byte-identity gate.
   Mitigation: implement the normalizer first (P2), with a dedicated
   test matrix of spellings (`../x`, `./../x`, `x/./y`, `x/a/../y`,
   `.`, `./`, trailing `/`); document the symlink blind spot.
3. **New `std` functions are a Rust-compiler change on the critical
   path (G01–G03).** The Ferra port cannot compile any project-mode
   code until the Rust compiler exposes `create_dir_all` /
   `read_dir` / `current_dir` and a stage-1 is rebuilt from it.
   Each new `std` function needs a typecheck arm, an ELF runtime
   helper, and (for `read_dir`) a return-shape decision — and the
   Ferra-written compiler's own build must keep working throughout.
   Mitigation: P0 is a separate, small, independently verifiable
   phase; do not start P1 until the three probes pass under a fresh
   stage-1.
4. **Determinism: `HashMap` iteration order (G14, G17).** Ferra
   `HashMap.keys()` returns hash order, not insertion order. Any
   graph or lockfile ordering that accidentally flows through a
   `HashMap` is nondeterministic run to run — the lockfile bytes
   vary, `--locked` fails spuriously, and workspace member order
   varies. Mitigation: order lives only in `Vec`s; hand-written
   insertion sort for lockfile entries and glob results; diff
   `ferra.lock` across repeated builds in P7.
5. **Display-name audit (G31, G34).** Every diagnostic naming an item
   must go through the display map. The type checker has dozens of
   `format!` sites; a missed one leaks `__ferra__text_utils__double`
   to the user — a visible, user-facing regression that no
   compile-failure test catches unless the e2e tests assert error
   text. Mitigation: grep every error site in `types_typecheck.fer`
   during P5, and assert the §8.2 negative outputs byte-identically
   (they are the sites most likely to leak).
6. **Loader index + rewrite ordering vs `loader_remap` (G18, G28).**
   The Rust order (index → rewrite → merge) cannot be copied
   literally because the Ferra loader merges first. The Ferra order
   (merge → index → rewrite-in-place) requires re-keying the `vis_*`
   tables by internal name after rewriting; if the re-keying is
   missed or partial, visibility lookups (`program_vis_lookup`, by
   name) silently miss and every item looks public — or every item
   looks missing. Mitigation: decide the order in P3 design, before
   writing the rewriter; add a loader test that checks `vis_*`
   contents after a project load.
7. **TOML parser edge cases (G05).** Multi-line arrays, `#` inside
   strings, escapes, duplicate keys, and exact line numbers in
   errors — the §8.2 case-13 tests assert exact strings with line
   numbers, and a parser that is "mostly right" fails them. The
   Ferra `String::lines()` semantics (trailing newline, `\r\n`)
   must match what the Rust tests assume. Mitigation: port the Rust
   unit tests as Ferra driver cases in P1, before anything depends
   on the parser.
8. **Lib-`check` carve-out (G40, G47).** `ir_lower` hard-requires
   `main`. If the driver ever lowers a library target (e.g. via a
   `--dump-ir` flag passed through blindly), `ferra check -p <lib>`
   fails with a confusing "no `fn main`" error in exactly the
   workflow workspaces encourage. Mitigation: the carve-out is a
   named gate in P6 (check a lib-only package, with and without
   `--dump-ir`).
9. **Version sync + harness (G49).** The `s1-version` check already
   fails in this tree (Rust `2.0.0` vs Ferra driver `1.3.0`). The
   port must not "fix" it early by syncing the string before the
   behaviour exists — a green `s1-version` with a driver that cannot
   build projects would be a false signal. Sync in P6, with the
   behaviour.
10. **Scope creep: `fmt` / `lsp` / `--target` (G51, §0.2).** All three
    are visible "missing" commands in the Ferra driver once project
    mode lands, and all three are large separate ports. Mitigation:
    keep them explicitly out of scope (G51); do not add a stub
    `--target` flag or a partial `fmt` to make the CLI look complete.

## Appendix A — Gap index (55 gaps)

| Gap | Area | Ferra file(s) | Change |
|---|---|---|---|
| G01 | `create_dir_all` std fn | `src/typecheck.rs`, `src/elf.rs` (Rust-side) | New `std::fs::create_dir_all`, P0 prerequisite |
| G02 | `read_dir` std fn | `src/typecheck.rs`, `src/elf.rs` (Rust-side) | New `std::fs::read_dir`, P0 prerequisite |
| G03 | `current_dir` std fn | `src/typecheck.rs`, `src/elf.rs` (Rust-side) | New `std::env::current_dir`, P0 prerequisite |
| G04 | Lexical path normalization | `resolve_resolve.fer` (new) | Collapse `.`/`..` by string; symlink blind spot documented |
| G05 | TOML-subset parser | `manifest_manifest.fer` (new) | Sections/values/comments/line-numbered errors |
| G06 | Manifest model + validation | `manifest_manifest.fer` | Name/version/lib/bin/workspace rules + defaults |
| G07 | `Version` / `VersionReq` | `manifest_manifest.fer` | Semver parse, caret/exact, `satisfies`/`overlaps` |
| G08 | Compiler compat | `manifest_manifest.fer` | Edition + `ferra` minimum, exact messages |
| G09 | Graph walk | `resolve_resolve.fer` (new) | DFS, visited-once, edges/requirers, topo order |
| G10 | Cycle error | `resolve_resolve.fer` | `circular package dependency: a -> b -> a` |
| G11 | Identity errors | `resolve_resolve.fer` | Same-name-different-paths, normalized duplicate |
| G12 | Self-dependency | `resolve_resolve.fer` | Canonical-dir equality, exact message |
| G13 | Requirement checks | `resolve_resolve.fer` | Conflict-first, then per-edge, exact messages |
| G14 | Determinism | `resolve_resolve.fer`, `lockfile_lockfile.fer` | `Vec` order only; hand-written sort (no `Vec::sort`) |
| G15 | Lockfile write | `lockfile_lockfile.fer` (new) | Exact format, sorted, write-if-changed |
| G16 | Lockfile read/verify | `lockfile_lockfile.fer` | Parse, version check, `--locked` errors |
| G17 | Workspace glob | `resolve_resolve.fer` | Literal + single-segment `*`, sorted, errors |
| G18 | `load_project` entry | `modules_loader.fer` | Roots list, phases A/B/C, single-file untouched |
| G19 | Mangling | `modules_loader.fer` | `__ferra__{pkg}__{mod}__{name}`, `main` exception, collision check |
| G20 | `Program` extensions | `modules_loader.fer` | `vis_packages`, `display_names`, `package_names`, `pkg_deps` |
| G21 | Per-file package attribution | `modules_loader.fer` | Package idx per file + file-set per root |
| G22 | Containment rule | `modules_loader.fer` | Lexical §3.4 check; symlink escape undetectable |
| G23 | Lib `fn main` check | `modules_loader.fer` | Per lib root file set, exact message |
| G24 | Module-vs-dep clash | `modules_loader.fer` | §5.3 rule 4, exact message |
| G25 | Reference rewriter | `modules_loader.fer` | Whole-AST walk, all forms, `spawn` arg 0, bounds |
| G26 | Builtin-impl rename | `modules_loader.fer` (rewriter) | `{m}__ferra_pkg_{pkg}` at impl + call sites; trait methods never |
| G27 | Ambiguity error | `modules_loader.fer` (rewriter) | Bare name, >1 candidate, exact message |
| G28 | Merge/index/rewrite order | `modules_loader.fer` | Merge → index → rewrite-in-place; re-key `vis_*` |
| G29 | `mod ..` parser | `parser_parser.fer` | Verified non-gap: parser already rejects |
| G30 | Checker package state | `types_typecheck.fer` | `TC_CK_CUR_PACKAGE` slot, set per item |
| G31 | Display-name routing | `types_typecheck.fer` | `tc_disp` audit over every name-bearing diagnostic |
| G32 | Not-a-dependency error | `types_typecheck.fer` | `package_first_seg_error`, all qualified-path sites |
| G33 | Package visibility | `types_typecheck.fer` (`tc_check_visible`) | Cross-package `pub` boundary, exact message |
| G34 | Unknown-fn hint | `types_typecheck.fer` (`tc_infer_call`) | 1 / 2–3 candidates, dependency order |
| G35 | Type-resolution hook | `types_typecheck.fer` (`tc_resolve_type`) | Not-a-dependency instead of `unknown type` |
| G36 | Mono suffix | `ir_lower.fer:6018` | Verified non-gap: suffix composes with mangling |
| G37 | Qualified trait bounds | `parser_parser.fer` (bounds loop) | `parse_expect_ident` → `parse_path` |
| G38 | Qualified `impl` trait | `parser_parser.fer:791` | Verified non-gap: parses via `parse_type` |
| G39 | Borrow checker | `borrowck_borrowck.fer` | Verified non-gap: no function names in diagnostics |
| G40 | IR `main` requirement | `ir_lower.fer:8853` | No IR change; lib carve-out is driver-side (G47) |
| G41 | `new` / `init` / `add` | `driver.fer` | Exact contents/messages/codes, byte-preserving insert |
| G42 | Manifest walk-up | `driver.fer` | Cwd walk, exact not-found error |
| G43 | `--manifest-path` | `driver.fer` | File-not-dir, not-found, project-dir threading |
| G44 | Project dispatch | `driver.fer` | No-file → project; flag-combination errors |
| G45 | `-p` / `--workspace` | `driver.fer` | Selection, virtual-root, unknown-package errors |
| G46 | Build/run/check execution | `driver.fer` | `target/<name>`, multi-bin, `--bin`, `built` lines |
| G47 | Lib-`check` carve-out | `driver.fer` | Skip lowering + `--dump-ir` for libs; lockfile still written |
| G48 | `--locked` wiring | `driver.fer` | Verify-or-write, `ferra.lock updated` on stdout |
| G49 | Help + version sync | `driver.fer`, `test_driver.fer` | `2.0.0`, project help text |
| G50 | `run` cannot execute | `driver.fer` | Documented deviation, unchanged |
| G51 | `fmt` / `lsp` | — | Out of scope, Rust-only |
| G52 | Driver test coverage | `ferra-src-clean/test_*.fer` | Manifest/resolve/lockfile/loader/typecheck/driver cases |
| G53 | E2E fixtures T1–T7 | `tests/packages/` | Build + run under port-stage2/3, byte-identical |
| G54 | Re-bootstrap | (verification only) | Stage-1→2→3 byte-identity + drivers |
| G55 | Docs | `.agents/plan.md`, `docs/INDEX.md`, docs/SPEC.md | Mark port done; fix docs/SPEC.md:289 |

## Appendix B — Exact error messages to replicate (Rust wording, byte-identical)

Manifest / version (`src/manifest.rs`):
`error: invalid ferra.toml at <path>:<line>: <reason>` (all parse
failures, incl. `unknown section '[registry]'`, `unknown key 'versoin' in [package]`,
`duplicate key 'name'`, `duplicate section '[package]'`,
`key/value line before any section; expected a section header like '[package]'`,
`dotted keys (e.g. 'a.b = 1') are not supported`,
`unterminated string`, `unsupported escape '\x' in string`,
`array items must be double-quoted strings`,
`inline tables are only allowed as dependency values in [dependencies]`,
`unsupported value '…': only double-quoted strings, arrays of strings, and inline tables are supported`,
`missing required field 'version' in [package]`,
`dependency 'x' must be an inline table, e.g. 'x = { path = "../x" }'`,
`dependency 'x' requires a 'path'`,
`[workspace] requires 'members'`, `key 'members' must be an array of strings`,
`missing [package] section`);
`error: invalid package name 'Text_Utils' in ferra.toml at ../text-utils/ferra.toml:2: package names must start with a lowercase letter and contain only lowercase letters, digits, '-' and '_'`;
`error: package name 'std' is reserved in ferra.toml at <path>:<line>`;
`error: version '1.0.0-alpha' in ferra.toml at <path>:<line>: prerelease versions are not supported in v2.0`;
`error: invalid ferra.toml at <path>:<line>: version '1.2' is not valid semver MAJOR.MINOR.PATCH`;
`error: unsupported version requirement '~1.2.3' for 'text-utils' in ferra.toml at <path>:<line>: supported forms are '^x.y.z', '=x.y.z', 'x.y.z' (caret), or no version (any)`;
`error: unsupported dependency key 'git' for 'text-utils' in ferra.toml at <path>:<line>: only 'path' and 'version' are supported in v2.0`;
`error: package 'app' requires ferra >= 1.3.0, but this compiler is ferra 1.2.0`;
`error: package 'app' requires edition 2, but this compiler supports edition 1`.

Resolution (`src/resolve.rs`):
`error: could not find ferra.toml in this directory or any parent directory; run 'ferra new' to create a project, or pass a .fer file to build it directly`;
`error: cannot find dependency 'text-utils' (looked for ../text-utils) declared in ferra.toml at app/ferra.toml:8`;
`error: dependency 'text-utils' at ../text-utils has no ferra.toml; a dependency must be a package (see docs/design/V2.0.md §2.1)`;
`error: package 'app' requires 'text-utils' ^0.2.0, but ../text-utils is version 0.1.0`;
`error: version conflict for package 'd': 'b' requires d ^0.1.0, but 'c' requires d ^0.2.0` +
`  (no single version of 'd' can satisfy both requirements; v2.0 allows only one version of a package per build)`;
`error: package 'd' is provided by two different paths: ../d1 and ../d2; rename one of them`;
`error: duplicate package name 'text_utils': packages 'text-utils' and 'text_utils' normalize to the same name; rename one of them`;
`error: circular package dependency: app -> b -> app`;
`error: package 'app' depends on itself`;
`error: unsupported workspace member pattern 'crates/**': only a single-segment '*' glob is supported in v2.0`;
`error: workspace member 'crates/x' is not a package (no ferra.toml in ...)`;
`error: workspace member 'crates/*' does not exist (looked for ...)`.

Lockfile (`src/lockfile.rs`):
`error: unsupported ferra.lock format version 2 (this compiler supports version 1); delete ferra.lock and rebuild`;
`error: ferra.lock not found; run 'ferra build' to generate it (or remove --locked)`;
`error: ferra.lock is out of date: 'text-utils' is 0.1.0 in the lockfile but resolves to 0.1.1; run 'ferra build' to update it`;
`error: ferra.lock is out of date: 'text-utils' source in the lockfile is '…' but resolves to '…'; run 'ferra build' to update it`;
`error: ferra.lock is out of date: 'text-utils' is not in the lockfile but resolves to …; run 'ferra build' to update it`;
`error: ferra.lock is out of date: 'text-utils' is in the lockfile but not in the resolved graph; run 'ferra build' to update it`.

Loader / mangling (`src/modules.rs`):
`error: internal name collision: '__ferra__text_utils__double' is defined by both text_utils::double (src/lib.fer:1:1) and text_utils::__ferra__text_utils__double (src/lib.fer:9:1); do not name items starting with '__ferra__'`;
`error: library package 'text-utils' defines fn main in src/lib.fer:3:1; only binary targets may define fn main`;
`error: module 'other' in package 'app' resolves outside the package directory (../other.fer); use a [dependencies] entry instead`;
`error: name 'text_utils' is both a module of package 'app' and a dependency; rename the module`;
`error: ambiguous name 'helper' at src/main.fer:5:5: candidates are app::cli::helper and app::net::helper; qualify it with the module path`.

Type checker (`src/typecheck.rs`):
`package 'text-utils' is not a dependency of 'app' (add it to [dependencies] in ferra.toml)`;
`package 'd' is not a dependency of 'app' (no such package in the dependency graph)`;
`'text_utils::secret' is private; it is defined in package 'text-utils' but not marked 'pub'`;
`` unknown function `double` (note: 'text_utils::double' exists — qualify it with the package name) ``;
`` unknown function `double` (note: 'text_utils::double' and 'math_extra::double' exist — qualify one with the package name) ``.

CLI (`src/main.rs`):
`error: cannot combine a .fer file argument with project flags (-p, --manifest-path, --locked)`;
`error: --output is only valid in single-file mode; project builds write to target/`;
`error: cannot combine -p and --workspace`;
`error: --workspace requires a workspace manifest (no [workspace] section in this ferra.toml)`;
`error: 'ferra.toml' is a virtual workspace; pass -p <package> or cd into a member package`;
`error: unknown package 'x' in workspace; members are: a, b`;
`error: unknown package 'x'; this manifest defines package 'y'`;
`error: package 'x' at ... declares [workspace]; nested workspaces are not supported in v2.0`;
`error: workspace member at ... has no [package] section`;
`error: package 'x' has no library target and cannot be used as a dependency`;
`error: cannot find binary target 'app' (looked for src/main.fer) in package 'app'`;
`error: cannot find library target 'text_utils' (looked for src/lib.fer) in package 'text-utils'`;
`error: package 'app' has no binary targets to build; use 'ferra check' to check it`;
`error: package 'app' has multiple binary targets (tool-a, tool-b); pass --bin <name> to choose one`;
`error: package 'app' has no binary target 'x'`;
`error: 'ferra run --workspace' is not supported; pass -p <package> to run one member`;
`error: --manifest-path 'x' is a directory; pass a ferra.toml file`;
`error: directory 'hello' already exists and is not empty`;
`error: current directory is not empty; use 'ferra new <name>' instead`;
`error: dependency 'x' already exists in ferra.toml; edit the file directly to change it`;
`error: package at '../x' is named 'y', not 'x'`;
`warning: 'x' is version 0.1.0, which does not satisfy ^0.2.0; 'ferra build' will fail until this is fixed`;
`created package 'hello' at ./hello` (+ `  ferra.toml`, `  src/main.fer`);
`added dependency 'x' to ferra.toml`;
`ferra.lock updated` (stdout, on change only);
`built target/app` (stderr, per binary).
