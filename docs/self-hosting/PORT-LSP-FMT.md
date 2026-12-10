# Port LSP + formatter into the Ferra-written compiler

> Status: **gap assessment only — not implemented** (2026-12-10).
> Base lineage: `ferra-src-clean/` (v2.0 port, commit `034e036`).
> Rust compiler: v2.1.0, LSP + formatter feature-complete
> (`src/fmt.rs`, `src/lsp.rs`, `src/json.rs`, `src/analysis.rs`,
> `lex_with_comments` in `src/lexer.rs`; SPEC v2.1, docs/design/LSP-FMT.md).
> All docs in English. Nothing committed except this file, nothing
> pushed to GitHub. `src/` (Rust compiler — a macOS ARM64
> coordinator works there), `docs/releases/RELEASE-v2.1.0.md`, `release/`
> binaries, and `ferra-logo-final.png` were not touched, and no
> `ferra-src-clean/*.fer` file was modified.
>
> Ownership split (parallel work): the fmt agent owns the lexer
> comment-mode change (G03), the fmt files (G04), and the driver
> `fmt` dispatch (G05); the lsp agent owns the JSON/LSP/analysis
> files (G07–G18) and the driver `lsp` dispatch (G19). The two
> new `std` functions (G01–G02) are Rust-side work on this port's
> critical path — they must land in `src/` (by the coordinator)
> and a stage-1 must be rebuilt from them before any Ferra LSP
> code can even be compiled, exactly like docs/self-hosting/PORT-V2.0.md P0.

## 0. Baseline (measured in this run)

| Check | Result |
|---|---|
| `cargo test` | **338/338 pass** (329 lib/bin tests + 9 `lsp_sessions` tests, 0 failed — verified in this run with `PATH=$HOME/.cargo/bin`) |
| Local HEAD | `5355d70` (Ferra v2.1.0 release prep) |
| GitHub `main` | `cd46c8f` (per brief; not re-verified here) |
| `ferra-src-clean/port-stage2 --version` | `ferra 2.1.0` (verified in this run) |
| Rust reference, `src/fmt.rs` | **2503 lines**, 27 unit tests (`mod tests`, `:2205`) |
| Rust reference, `src/lsp.rs` | **1024 lines**, 0 unit tests (tested via sessions) |
| Rust reference, `src/json.rs` | **457 lines**, 6 unit tests (`mod tests`, `:386`) |
| Rust reference, `src/analysis.rs` | **1498 lines**, 4 unit tests (`mod tests`, `:1425`) |
| Golden pairs, `tests/fmt/` | **10 pairs** (`<name>.fer` → `<name>.expected.fer`) |
| Session tests, `tests/lsp_sessions.rs` | **9 tests** (names in Appendix B) |
| Snippet templates, `src/lsp.rs:25-38` | **12**, byte-identical to docs/design/LSP-FMT.md §2.6 |
| Ferra driver | `driver_version()` = `"ferra 2.1.0"` (`driver.fer:124`); help has no `fmt`/`lsp` sections; both are `error: unknown command: <cmd>`, exit 2 (`driver.fer:1811`) |
| `git status` | clean except this new file (no `src/` or `ferra-src-clean/` modifications) |

### 0.1 Method

For every feature below: (a) what the Rust compiler does, with
file + function + exact strings; (b) what the Ferra-written
compiler does today, verified by reading the Ferra source and,
where a claim was uncertain, by compiling/running a probe with
`port-stage2` (probes in `/tmp/ferra-lspf-probes/`, §0.4); (c)
the exact Ferra files/functions that must change. Gaps are
labelled `G01…` and indexed in Appendix A.

Headline result: **the Ferra-written compiler has zero
formatter or LSP support, and it cannot have LSP support at
all until the Rust compiler exposes stdin reading.** The
formatter is a large but self-contained port (one new lexer
mode + one new ~2500-line-equivalent module + CLI), because
the Ferra lexer, parser, and file IO already supply everything
it needs. The LSP is a full vertical slice through every
layer — two new `std` functions that must land in the Rust
compiler first, a JSON layer that **cannot** transliterate the
Rust `Json` enum (codegen rejects `Vec<Json>`), a loader
change (no document-text overrides exist), new symbol/use
recording in the type checker, and a new analysis module —
plus a test problem with no in-Ferra solution (Ferra has no
process spawning, so scripted stdio session tests cannot be
written in Ferra; they must live in a shell harness).

### 0.2 What is NOT needed (verified non-gaps)

- **N01 — No parser change for `fmt`'s validation gate.**
  `format_source` requires the file to parse (docs/design/LSP-FMT.md
  §1.1). The Ferra parser already validates (`parse_source` /
  `parser_parser.fer`); the formatter calls it and leaves the
  file untouched on `Err`. No parser work.
- **N02 — Item line/col already exist in the Ferra arena.**
  docs/design/LSP-FMT.md §6.2 required adding `line` fields to Rust
  `StructItem`/`EnumItem`/`ConstItem` before go-to-definition
  could point at them. The Ferra parser already records
  line/col on every item node (`parser_parser.fer:992`
  struct, `:1079` enum, `:1113` const — `ast_node_new(...,
  line, col)`); `FnItem` likewise. The Ferra port skips §6.2
  entirely.
- **N03 — Item→file data already exists in the loader.**
  docs/design/LSP-FMT.md §6.3 required a new `Program::item_files` map
  in Rust. The Ferra `Program` already carries the equivalent:
  `node_files` (parallel to `nodes`, `modules_loader.fer:105`),
  `vis_packages`, `display_keys`/`display_names`,
  `package_names`/`package_origs`, `pkg_dep_pkgs`/
  `pkg_dep_names` (`modules_loader.fer:104-130`), plus the
  project loader's `decl_*` tables with `decl_line`. Only
  accessors are needed, not a new map.
- **N04 — No new `std` functions for `fmt`'s file walk.**
  `ferra fmt` walks directories recursively (`collect_fmt_files`,
  `src/main.rs:1547`). The P0 functions from the v2.0 port
  already exist and are already used by the Ferra driver:
  `std::fs::read_dir` (`driver.fer:458,499,781`),
  `std::fs::create_dir_all` (`driver.fer:405`),
  `std::env::current_dir` (`driver.fer:322,485,792,818,967`).
  `std::fs::read_to_string` / `write` already exist.
- **N05 — No new stdout function for LSP framing.**
  `print!` exists in **both** compilers and writes with no
  trailing newline (probe-verified, §0.4: output is exactly
  `hi`, 2 bytes). `print!("{}", frame)` after `format!`
  writes an exact `Content-Length` frame. (`print!` /
  `eprint!` arms: `src/typecheck.rs:3360`,
  `ferra-src-clean/types_typecheck.fer:4887`,
  `ir_lower.fer:6464,6484`.) The earlier assumption that
  only `println!`/`eprintln!` exist was wrong — it came from
  grepping for `"print"` with a closing quote, which misses
  `"print!"`.
- **N06 — `as char` and the hex-digit idiom exist.**
  JSON `\uXXXX` handling needs int→char conversion and hex
  digits: `(48 + d) as char` / `(87 + d) as char` are already
  used in `ir_ir.fer:1224,1226` and `driver.fer:297`.
- **N07 — String methods needed by JSON + framing exist.**
  `len`, `push`/`push_str`, `starts_with`/`ends_with`/
  `contains`, `find`, `trim`/`trim_start`/`trim_end`,
  `split`, `lines` (`types_typecheck.fer:5637-6083`).
  JSON parsing iterates via byte indexing `s[i]` + `len()`.
- **N08 — No version sync work.** Both compilers already
  report `ferra 2.1.0` (`driver.fer:124`, `Cargo.toml`);
  `serverInfo.version` is `crate::VERSION`, so the Ferra
  server reports the same version with no sync step (contrast
  docs/self-hosting/PORT-V2.0.md G49).
- **N09 — The check pipeline exists as callable functions.**
  `loader_load_program` / `loader_load_project`,
  `expand_program`, `typecheck_check_with_info`,
  `borrowck_check` are all callable from the Ferra driver
  today; `check_document` (§4) reuses them in the same order
  as `ferra check`. Only the overrides input (G12) is missing.
- **N10 — Resolve is separable from the lockfile write.**
  The Rust LSP resolves read-only (`src/lsp.rs:703`
  comment); the Ferra resolver (`resolve_resolve.fer`)
  returns a graph and the lockfile write is driver-level
  (`driver_resolve_and_lock`), so the LSP can resolve without
  writing `ferra.lock`. No resolver change.

### 0.3 Discrepancy found in docs/design/LSP-FMT.md (not a gap, flag for the coordinator)

docs/design/LSP-FMT.md §2.6 says snippet items have `kind: Snippet (15)`
and §5.2 script 6 asserts `kind: 15`, but the §2.4
capabilities block and the `completionProvider` in
`src/lsp.rs:200-218` advertise no `completionItem` kinds —
that is fine, kinds are per-item. The real discrepancy is
smaller: docs/design/LSP-FMT.md §2.6's `while`/`if` snippets show
`while (${1:cond})` / `if (${1:cond})` with parens, while
Ferra `if`/`while` take bare conditions (§1.4 table: "`if`
takes a bare condition"). The Rust implementation
(`src/lsp.rs:25-38`) matches the doc, parens included, so the
port must reproduce the parens byte-for-byte even though they
are not valid Ferra — the snippet is a template the user
edits, not code the server checks. Do not "fix" the snippets
to drop the parens; match the Rust bytes (Appendix B).

### 0.4 Probes run in this assessment (all with `port-stage2`)

| Probe | Result | Conclusion |
|---|---|---|
| `std::io::read_stdin_all()` | `error: unknown function 'std::io::read_stdin_all' at probe_stdin.fer:2:13`, exit 1 | No stdin reading in the Ferra language — G01/G02. `grep` confirms: no `SYS_read`, no `std::io`, no `read_line` in `codegen_runtime.fer` or any `src/typecheck.rs` arm. |
| `print!("hi")` | `check` ok; built binary outputs exactly `hi` (2 bytes, `od -c`: `h i`, no `\n`) | `print!` exists and writes raw bytes to stdout — N05. No new stdout std function needed. |

## 1. New `std` functions — Rust-side prerequisite (P0)

The Ferra language exposes exactly eight path-callable `std`
functions (arms in `ferra-src-clean/types_typecheck.fer`,
each mirrored in the ELF runtime helpers): `std::fs::read_to_string`
/ `write` / `write_bytes` / `set_executable` /
`create_dir_all` / `read_dir`, `std::env::args` /
`current_dir` (plus `std::thread::spawn` /
`std::sync::mpsc::channel`). There is **no stdin read, no
`std::io` module at all** — verified by grep over
`ferra-src-clean/*.fer` and `src/*.rs`, and by the §0.4 probe.
The LSP reads every message from stdin, so this is the one
hard blocker: no Ferra LSP code can compile, let alone run,
until these two functions exist and a stage-1 is rebuilt from
a Rust compiler that knows them. Follow the docs/self-hosting/PORT-V2.0.md P0
pattern exactly (typecheck arm + ELF runtime helper + the
three hardcoded borrowck lists in **both** compilers +
`--emit-asm` mirror, since the `runtime_helpers_are_emitted`
test asserts every label).

### Gaps

- **G01** — New `std::io::read_stdin_line() -> (bool, String)`
  (or `Result<Option<String>, String>` — decide at
  implementation time and record it; the Ferra-idiomatic
  shape is the `(ok, ...)` tuple, docs/self-hosting/PORT-V2.0.md §2 P1 notes,
  because a struct cannot be a `Result` payload and a
  `Result<Option<String>, String>` payload needs a codegen
  probe first). Semantics: block on fd 0 until a `\n` is
  read; return `(true, line)` with the line **without** the
  trailing `\n` (and without a trailing `\r`, since LSP
  headers end `\r\n`); return `(false, "")` on EOF before
  any byte. The runtime helper is a `read(0, buf, 1)`-or-
  buffered loop on `SYS_read = 0` — it must loop internally
  until `\n` or EOF, because a single `read()` on a pipe
  returns a short read. Invalid UTF-8 in the line is `Err`
  (or `(false, ...)` with a logged message — decide; the
  Rust server logs `ferra-lsp: message is not valid UTF-8;
  skipping` and keeps running, `src/lsp.rs:923`). The
  borrowck lists (`borrowck_borrowck.fer:1189, 2057, 3624`
  — the same three lists P0 extended) must gain the entry:
  return type is owned, arguments are none. Error string
  (both emitters): decide and record, e.g. `"cannot read
  from stdin"`.
- **G02** — New `std::io::read_stdin_bytes(n: i32) ->
  (bool, String)` (same return-shape decision as G01).
  Semantics: loop `read(0, ...)` until exactly `n` bytes
  have arrived or EOF; `(true, s)` with `s.len() == n` on
  success, `(false, "")` on EOF (including EOF mid-frame —
  the server then exits 1, docs/design/LSP-FMT.md §4.2). `Content-Length`
  counts **bytes**: verify at implementation time that
  Ferra `String::len()` is a byte length (the runtime stores
  ptr+len and the lexer counts bytes — `lexer_lexer.fer`
  header, workaround 2 — but the claim that `len()` is bytes
  must be probe-verified, not assumed; if `len()` counts
  chars, the framing must count bytes separately). Invalid
  UTF-8 in the body is an error the server logs and skips,
  mirroring Rust (`src/lsp.rs:923`); the helper must validate
  UTF-8 rather than constructing a corrupt `String`.
  Windows/macOS: both helpers return `Err` with the same
  message (P0 precedent — no Win32/stdin API is imported;
  the Ferra-written compiler has no Windows target and its
  macOS target is Intel-structural only). Documented
  limitation.

## 2. The formatter

### Rust behaviour

- `src/fmt.rs`, `format_source(src, opts) ->
  Result<String, FormatError>` (`:235`): lex with comments,
  strip the comment tokens, `parse_tokens` to validate
  (§1.1), then `Formatter::new(src, tokens, max_width).run()`.
  `FormatOptions { max_width: usize }`, default 100.
  `FormatError::{Lex, Parse}`. The formatter never panics on
  any input.
- The `Formatter` (`:342-396`) holds the source, the tokens,
  `line_starts: Vec<usize>` (byte offset of each line start),
  and a group stack. Groups (`GroupKind`, `:259`): Paren,
  Bracket, Block, StructLit, StructDecl, EnumDecl, Trait,
  Impl, Match, Empty — each with a `broken` flag (multi-line
  by rule, not by width). Width breaking is decided at emit
  time from the single-line rendering (§1.5).
- Token spelling (`:1168-1189`): string and char literals are
  sliced from the source text via
  `line_starts[tok.line - 1] + (tok.col - 1)` — the lexer
  holds decoded values, so re-emitting from the token would
  change escapes (§1.9). Everything else re-emits the
  token's text.
- `unified_diff(path, old, new)` (`:69`): the `--diff`
  output, own line differ (3 lines of context,
  `--- <path>` / `+++ <path>` headers, `@@ -l,c +l,c @@`
  hunks).
- `src/main.rs`, `cmd_fmt` (`:1439`): `--check` / `--diff`
  flags, unknown flag → exit 2; no paths → format `.`
  recursively; a path must exist (else exit 2), be a `.fer`
  file (else exit 2) or a directory; `collect_fmt_files`
  (`:1547`) walks recursively, skipping hidden directories
  and any directory named `target`; files visited in
  deterministic order (argument order; sorted within a
  directory); in-place rewrite only when the text changed
  (mtime untouched otherwise); `--check` prints one changed
  path per line, exit 1 if any would change; `--diff`
  implies `--check` behaviour plus the diff. A file that
  fails to lex or parse is left untouched, error to stderr
  as `error: <message> at <file>:<line>:<col>`, other files
  still formatted, exit 2. Help text gains the two `fmt`
  sections (docs/design/LSP-FMT.md §4.4).

### Ferra compiler today — everything except the comment mode

- No comment-preserving lex mode: `lexer_lexer.fer:160-190`
  skips `//...` and `/* ... */` with `continue` and pushes
  no token. There is no `LineComment`/`BlockComment` kind.
  But the token stream shape already fits: `LexResult`
  carries parallel `Vec`s (`kinds: Vec<i32>`, `texts:
  Vec<String>`, `chars: Vec<i32>`, `lines`/`cols:
  Vec<i32>`) plus the first-error channel
  (`lexer_lexer.fer:40-60`), and the kind codes are a
  stable contract (`lexer_token.fer`: 0 Eof, 1 Ident, 2 Int,
  3 Float, 4 Str, 5 Char; keywords 10–33; symbols 40–79 —
  "do not renumber").
- String/char tokens hold **decoded** values
  (`lexer_lexer.fer:255-310`: `\n` → newline pushed into
  `texts`), exactly like Rust `TokenKind::Str` — so the
  Ferra formatter must slice literal spellings from the
  source via line/col, exactly like Rust `fmt.rs:1168-1189`.
  The Ferra lexer already records `lines`/`cols` per token.
  One divergence to carry: Ferra positions count **bytes**,
  Rust counts chars (`lexer_lexer.fer` header, workaround 2)
  — a non-ASCII character shifts later columns by its extra
  bytes, so source slicing by `(line, col)` is byte-exact in
  Ferra and the formatter must slice by bytes, not chars.
- The parser validates (`parse_source`); the driver already
  walks directories (`read_dir`, G04/N04) and writes files
  (`std::fs::write`); the driver already has flag parsing
  with `--flag value` and `--flag=value` forms.

### Gaps

- **G03** — `lexer_lexer.fer` + `lexer_token.fer`: the
  comment-preserving mode (owned by the fmt agent). Add
  `lex_with_comments` alongside `lex()` (same scan, the two
  comment branches push tokens instead of `continue`), plus
  two new kind codes **above 79** (e.g. 80 `LineComment`,
  81 `BlockComment` — do not renumber the existing table):
  `LineComment` text is the text after `//` without the
  `//` and without the newline; `BlockComment` text is
  between `/*` and `*/` without the delimiters, with the
  comment's start line/col — mirroring `src/lexer.rs:13,16`
  and `:169,202`. `lex()` itself is unchanged and keeps
  filtering comments out, so every existing pass is
  unaffected. The formatter consumes the comment tokens
  (§1.8); nothing else does. Unterminated block comment
  stays a lex error at the opening `/*` (already the
  behaviour). Record the exact codes in `lexer_token.fer`'s
  kind-code comment.
- **G04** — New file `fmt_fmt.fer`: the formatter core, a
  port of `src/fmt.rs` (2503 lines; the Ferra version will
  differ in shape, not in rules). Token walk with the group
  stack (Paren/Bracket/Block/StructLit/StructDecl/EnumDecl/
  Trait/Impl/Match/Empty), the §1.4 spacing table, §1.2
  4-space indent, §1.3 K&R braces, §1.5 100-column breaking
  (params + call args only, all-or-nothing per list,
  already-broken stays broken), §1.6 trailing commas, §1.7
  blank lines (one between top-level items, `mod` groups
  adjacent, runs collapse to one, none after `{`/before
  `}`), §1.8 comment preservation (line comments re-indented
  byte-for-byte, trailing comments stay trailing with one
  space, block comments byte-identical with only the first
  line re-indented, a comment-only block is not empty),
  §1.9 no-reformat list, §1.10 idempotency. State lives in
  a `Formatter` struct with `Vec` fields — but struct `Vec`
  fields cannot be pushed to (§P1 pitfall), so the walk
  keeps its working vecs as locals and assigns them into
  the struct whole, or keeps all state in locals threaded
  as `&mut` params (the `loader_*` style). The `<`/`>`
  disambiguation needs the in-type vs in-expression state
  flag (§1.4 note), tracked from the preceding `:` / `->` /
  `fn` header context, defaulting to binary-operator
  spacing when ambiguous. Literal spellings come from
  slicing the source by `(line, col)` (byte offsets — see
  §2, byte-vs-char note); the `line_starts` table is built
  once from the source. `format_source` returns a
  `(bool, String)`-style fallible result (or a `FmtResult`
  struct — decide; the P1 idiom is a plain tuple with `ok`
  first) and never panics on any input. Note the
  `match tok.kind` segfault pitfall (`lexer_token.fer`
  header): bind the kind to a local before matching.
- **G05** — `driver.fer`: the `ferra fmt` CLI (owned by the
  fmt agent). Dispatch `fmt` before the unknown-command arm;
  flags `--check` / `--diff` (unknown flag → exit 2);
  paths: no paths → current directory recursively; each
  path must exist (else exit 2), be a `.fer` file (else exit
  2) or a directory; directory walk via `std::fs::read_dir`
  (already in the driver), skipping hidden directories
  (name starts with `.`) and any directory named `target`,
  visiting in deterministic order (argument order; sorted
  within a directory — needs the hand-written insertion
  sort, docs/self-hosting/PORT-V2.0.md G14: there is no `Vec::sort`);
  in-place rewrite only when the formatted text differs
  (mtime untouched otherwise — compare strings before
  `std::fs::write`); `--check` prints one changed path per
  line to stdout, exit 1 if any would change; `--diff`
  prints the unified diff (own line differ, port of
  `fmt.rs:69` — 3 lines of context, `---`/`+++` headers,
  `@@ -l,c +l,c @@` hunks) and implies `--check`; a file
  that fails to lex or parse is left untouched, error
  printed, other files still formatted, exit 2. Help text
  gains the two `fmt` sections (docs/design/LSP-FMT.md §4.4 wording).
  Note the Ferra driver's existing stream convention:
  errors print with `println!` (stdout), while the Rust CLI
  prints errors to stderr and the `built` notice to stderr
  (`driver.fer` header — stale on that point; behaviour
  today is build notices to stderr, errors to stdout).
  Preserve whichever stream each message uses today, or
  record the change; do not silently mix them.
- **G06** — New test driver `ferra-src-clean/test_fmt.fer`:
  port the 10 golden pairs in `tests/fmt/` (exact byte
  equality with the `.expected.fer` file — the pairs are the
  oracle, written by hand from docs/design/LSP-FMT.md §1), the
  idempotency gate (`fmt(fmt(f)) == fmt(f)` over every
  `.fer` file in `examples/` + `tests/`, plus the fuzz-ish
  check over `ferra-src-clean/` — idempotency only, not
  canonical-form assertion, docs/design/LSP-FMT.md §8 Q7), the error
  tests (unterminated string / unbalanced brace → `Err`,
  file on disk byte-identical), and the CLI tests (in-place
  rewrite, `--check` exit 0/1 with exact path list,
  `--diff` headers/hunks, missing path / non-`.fer` →
  exit 2, mtime unchanged for an already-formatted file).
  The driver reads fixture files from disk (paths relative
  to the repo root, as the other Ferra test drivers do) and
  reports PASS/FAIL per case, exiting 0/1. Note the Rust
  gate also asserts the repo is self-formatted
  (`cargo test` fails if a checked-in file is not canonical)
  — the Ferra port must decide whether that assertion
  applies to `ferra-src-clean/` (recommendation: no, per
  §8 Q7 — reformatting ~33,500 lines of bootstrap source
  churns the bootstrap; idempotency only).

## 3. The JSON layer

### Rust behaviour

- `src/json.rs`: `Json` enum — `Null`, `Bool(bool)`,
  `Num(f64)`, `Str(String)`, `Arr(Vec<Json>)`,
  `Obj(Vec<(String, Json)>)` (insertion order preserved).
  `get` (first match wins), `as_str`, `as_i64` (finite,
  integral, fits `i64`), `as_usize`, `as_arr`. A
  recursive-descent parser for objects/arrays/strings (with
  `\uXXXX` escapes, including surrogate pairs) and numbers;
  rejects trailing garbage and duplicate keys (takes the
  first, logs a warning to stderr). A serializer that escapes
  strings per RFC 8259 and emits compact JSON. The server
  never builds JSON by string concatenation.
- Numbers are `f64` because the Rust author chose one
  numeric type; positions and versions are integers parsed
  as `f64` and converted with a range check.

### Ferra compiler today — the representation is the problem

- The Rust `Json` enum is **not representable** in Ferra
  v2.1 codegen. `Vec<Json>` (a `Vec` of an enum) and
  `Vec<(String, Json)>` (a `Vec` of tuples) are both
  rejected: `ast_ast.fer` header — "`Vec<Enum>` / `Vec<Struct>`
  are rejected by codegen … `Vec<E>` fails with 'type
  `Vec<E>` is not supported in codegen v0.1 (Phase 7 supports
  `Vec<i32>`, `Vec<bool>` and `Vec<String>` only)'".
  The Ferra codegen supports `Vec<i32>`, `Vec<bool>`,
  `Vec<String>`, `Vec<u8>`, `Vec<Vec<i32>>` (all attested in
  `ferra-src-clean/*.fer`). A recursive enum with `Vec`
  payloads is therefore impossible, and a transliteration
  of `src/json.rs` cannot compile.
- The compiler's own precedent for recursive data is the
  flat arena: the AST is one node table (`nodes: Vec<i32>`,
  `children: Vec<i32>`, `strs: Vec<String>`,
  `ast_ast.fer:31-49`), the lexer stream is parallel `Vec`s
  (`LexResult`), and `Program` is parallel `Vec`s. JSON
  must follow the same shape.

### Gaps

- **G07** — New file `json_json.fer`: the JSON value as a
  **flat arena**, not an enum. Design (record the exact
  layout at implementation time; this is the decision the
  whole LSP port depends on): parallel `Vec`s — e.g.
  `kinds: Vec<i32>` (0 null, 1 bool, 2 num, 3 str, 4 arr,
  5 obj), `nums: Vec<i64>` (see G08 on the number type),
  `bools: Vec<bool>`, `strs: Vec<String>`, `children:
  Vec<i32>` + `child_start`/`child_len` per node (the AST
  arena's layout), or one arena struct `JsonArena` with
  those fields plus `roots`. Accessors mirror the Rust API:
  `json_get(arena, obj_idx, key) -> i32` (node index, -1
  when absent; first match wins), `json_as_str`,
  `json_as_i64`, `json_as_arr` (child range). Object field
  order is the `children` order — insertion order is
  preserved by construction, never by a `HashMap`
  (docs/self-hosting/PORT-V2.0.md G14: `HashMap.keys()` is hash order, not
  insertion order — a response built through a `HashMap`
  would scramble field order run to run). A node is
  identified by its index; appending is safe (indices never
  shift). All builders return node indices (`i32`), never
  owned values — which also sidesteps the no-partial-tuple-
  moves and `&mut String` pitfalls (§5).
- **G08** — `json_json.fer`: the JSON parser, recursive
  descent over bytes (`s[i]` indexing + `len()`, N07).
  Strings with `\" \\ \/ \b \f \n \r \t` and `\uXXXX`
  including surrogate pairs (high + low → code point;
  needs the `as char` idiom, N06, and a hand-written hex
  parser — there is no `str::parse`, no `is_ascii_digit`,
  docs/self-hosting/PORT-V2.0.md §0.4). Numbers: **decision required** —
  Rust stores `f64`; the Ferra server only ever needs
  integers (positions, versions, `textDocumentSync: 1`).
  Recommend storing numbers as `i64` and rejecting
  non-integers as parse errors, with the deviation
  recorded: a client sending a float anywhere (e.g. a
  future capability value) gets a parse error instead of a
  value. If the implementer wants full fidelity, a
  hand-written decimal→`f64` parser is the alternative —
  the `__ferra_f64_to_string` prelude shows `f64` printing
  exists, but parsing does not. Reject trailing garbage;
  duplicate keys take the first and log a warning to
  stderr (via `eprintln!`). Malformed input is a parse
  error, never a panic — the server logs it and keeps
  running (`src/lsp.rs:827`).
- **G09** — `json_json.fer`: the serializer. Compact JSON
  (no pretty-printing), strings escaped per RFC 8259
  (`"` → `\"`, `\` → `\\`, control chars → `\b \f \n \r
  \t` or `\u00XX` with hand-written hex digits — the
  `(48+d) as char` / `(87+d) as char` pattern,
  `ir_ir.fer:1224,1226`). The server never builds JSON by
  string concatenation: every response is built as arena
  nodes and serialized once. Note the char-format pitfall
  (§5): formatting a `char` variable with `{}` prints its
  code point — build escaped output with `push`/`push_str`
  on a returned `String`, never through `&mut String`.
  New test driver `ferra-src-clean/test_json.fer`:
  round-trip, escape table, `\uXXXX` + surrogate pairs,
  malformed-input rejection (trailing garbage, unterminated
  string, bad escape, duplicate keys → first wins),
  integer range checks.

## 4. The LSP server

### Rust behaviour

- `src/lsp.rs`, `run_lsp(args)` (`:807`): no arguments
  (any argument → `error: 'ferra lsp' takes no arguments`,
  exit 2); reads stdin with `BufReader`, writes framed
  responses to locked stdout (`Content-Length: n\r\n\r\n` +
  body, `:78-81`), logs to stderr; stdout is exclusively
  protocol traffic. `read_message` (`:893`): reads headers
  case-insensitively, requires `Content-Length`, ignores
  `Content-Type`; malformed header or invalid UTF-8 → log
  to stderr, keep running. EOF on stdin → exit 1.
- `dispatch` (`:934`): `initialize` → capabilities
  (Appendix B); `initialized` → no-op; `shutdown` →
  `result: null`; `textDocument/didOpen` → register
  (URI + text + version), check, publish diagnostics;
  `didChange` → full sync only (a change carrying `range`
  is logged and ignored, document keeps previous text,
  `:981`); `didClose` → drop, publish empty diagnostics;
  `hover` / `definition` / `completion` → handlers;
  unknown method → `-32601`; request before `initialize`
  → `-32002`; `exit` → exit 0 after `shutdown`, 1
  otherwise. Handlers return `Result`; a handler panic is
  caught and converted to `-32603` with the message
  (`:877`). One message at a time, single thread, no
  concurrency.
- `check_document` (`:657`): `find_manifest` walk-up
  (`:687` — walk up from the trigger's directory looking
  for `ferra.toml`); project → `check_project` (resolve
  read-only + `load_project_with_overrides`, `:703`);
  standalone → `load_program_with_overrides` with the open
  documents substituted for their on-disk files; then
  `expand`, `typecheck::check_with_info`, `borrowck::check`
  — first error stops the pipeline. `ProgramInfo` carries
  the checker's `CheckInfo` (locals + method calls,
  `src/typecheck.rs:81`).
- `src/analysis.rs`, `build_analysis(prog, info,
  files_text)` (`:637`): symbols from `Program::items` +
  `prog.item_files` + `prog.display_names` + visibility;
  `info.fns` for signatures; `info.locals` for locals;
  re-parses each file's text for token positions
  (`name_token`, `local_def_token`, `const_value_text`);
  `word_at` (`:1230`), `in_string_or_comment` (`:1265`),
  `builtin_methods` (`:1331`) / `builtin_method_detail`
  (`:1411`) tables. `Symbol` (`:56`): name, qualified,
  kind, file, line, col, detail, package, is_pub, module,
  receiver, trait_name, target_file, variants, fields.
  `Analysis` (`:147`): `symbols: Vec<Symbol>`,
  `references: HashMap<(PathBuf, usize, usize), usize>`
  (reference site → symbol index), `locals: Vec<LocalSym>`.
- `uri_to_path` / `path_to_uri` (`:762-802`):
  `file://` URIs, percent-decoding. `didOpen` canonicalizes
  the path (`std::fs::canonicalize`, `:960`).
- Hover detail strings and the 12 snippets: Appendix B.
  Completion: snippets first (alphabetical), then symbols
  (alphabetical); method completion after `.` only when the
  receiver type is known from the last good check
  (`receiver_type_of`, `:617`); no method items at all when
  unknown — never guess. Snippets only at statement/item
  positions, never mid-expression, never inside strings or
  comments.

### Ferra compiler today — pipeline yes, recording no, overrides no

- **Check pipeline: reusable (N09).** Load → expand →
  typecheck → borrowck exist as callable Ferra functions
  with the same order and the same fail-fast shape. The
  driver already does manifest walk-up
  (`driver_discover_manifest`, `driver.fer:792`) and
  project resolution (`driver_resolve_and_lock`).
- **Overrides: absent (G12).** The Rust loader takes an
  `overrides: HashMap<PathBuf, String>` in
  `load_program_with_overrides` / `load_project_with_overrides`
  (`src/modules.rs:96,408` — "canonical path is in
  `overrides` is taken from the map instead"). A grep for
  `override` in `ferra-src-clean/modules_loader.fer` and
  `driver.fer` returns **nothing**: the Ferra loader always
  reads from disk (`std::fs::read_to_string`). The editor's
  unsaved buffer is the truth for LSP (§3.3 step 2), so this
  must be threaded through.
- **Symbol recording: absent (G15).** The Ferra checker
  records far less than Rust's `CheckInfo`. Rust
  `LocalInfo` (`src/typecheck.rs:46`): fn_name, fn_line,
  name, ty, **line**, mutable, is_param, depth, file.
  Rust `MethodCallInfo`: fn_name, method, receiver_ty,
  **line**, file. The Ferra `ProgramInfo.vartypes` is a
  flat `Vec<i32>` with stride 4 —
  `[fn_name_idx, var_name_idx, depth, ty_idx]`
  (`types_typecheck.fer:112,340-365`): it records the
  variable's name, scope depth, and resolved type — but
  **no definition line/col, no mutable flag, no is_param
  flag, no file, no use sites, and no method-call receiver
  types**. There is no `CheckInfo` equivalent anywhere in
  `ferra-src-clean/`. Hover on a local's use site and
  go-to-definition for locals are therefore unimplementable
  without new checker recording, and method completion after
  `.` has no data source at all.
- **Diagnostics: the error channels exist.** `Program` and
  `ProgramInfo` carry `err_file`/`err_line`/`err_col`
  (`modules_loader.fer:129`, `types_typecheck.fer:127-132`);
  `CompileError` carries file/line/col
  (`common_diag.fer:19`). The Ferra convention is real
  columns (docs/self-hosting/PORT-V2.0.md P5 notes), while Rust reports the
  current item's start — the LSP diagnostic range will
  inherit Ferra's real columns, a documented deviation from
  the Rust server's ranges.
- **URIs: nothing exists.** No `file://` parsing, no
  percent-decoding, no canonicalize (docs/self-hosting/PORT-V2.0.md G04 —
  lexical normalization only, `resolve_normalize_path` in
  `resolve_resolve.fer`, reusable here).

### Gaps

- **G10** — New file `lsp_lsp.fer` (framing part): the
  stdio loop. `read_message` — read header lines with
  G01 until the blank line; parse headers case-
  insensitively; `Content-Length` is required (missing →
  log `ferra-lsp: malformed header; skipping` to stderr,
  keep running); `Content-Type` ignored; then read exactly
  `n` bytes with G02; invalid UTF-8 → log and skip
  (mirroring `src/lsp.rs:923`). Write with `print!` (N05):
  `print!("Content-Length: {}\r\n\r\n{}", len, body)` —
  `format!` the frame first, then one `print!` call, so
  stdout carries exactly the frame bytes and nothing else.
  EOF on stdin → exit 1. Never exit on a malformed message,
  an unknown method, or a handler error.
- **G11** — `lsp_lsp.fer` (server part): the document store
  + lifecycle. Server state as flat parallel `Vec`s
  (documents: path / uri / text / version — order is the
  `Vec` order, never a `HashMap`); `initialize` records the
  first workspace root (`rootUri` / `workspaceFolders`,
  `initializationOptions` accepted and ignored) and returns
  the capabilities JSON (Appendix B, built as arena nodes,
  serialized once); `initialized` → no-op; `shutdown` →
  `result: null`, stops accepting requests; `exit` → exit 0
  after `shutdown`, 1 otherwise. Requests before
  `initialize` (other than `initialize` itself) → error
  `-32002`; unknown method → `-32601`; missing
  `textDocument`/`position` → `-32602`; handler failure →
  `-32603` (handlers return `Result`-shaped values; the
  loop converts `Err` — Ferra has no panic catching, so
  handlers must be written to return errors, not panic:
  every indexing site needs its bounds guard, §5).
  `didOpen` registers + checks + publishes; `didChange`
  full-sync only (a change carrying `range` is logged and
  ignored, text unchanged); `didClose` drops the document
  and publishes an empty diagnostics array. Single-threaded,
  one message at a time, in order.
- **G12** — `modules_loader.fer`: document-text overrides.
  Thread an overrides table (parallel `Vec<String>`:
  normalized-path / content — linear scan is fine at LSP
  document counts, or a `HashMap<String, String>`; decide
  and record) through `loader_load_file`,
  `loader_collect_file`, and `loader_load_project`, so a
  file whose normalized path is in the table is parsed from
  the table content instead of `std::fs::read_to_string`.
  The table is consulted at exactly the read sites the
  Rust loader consults (`src/modules.rs:178`). Single-file
  mode keeps passing an empty table (no behaviour change —
  the byte-identity boundary, docs/self-hosting/PORT-V2.0.md §5.2). The
  overrides keys must be **normalized** paths
  (`resolve_normalize_path`, G04 of docs/self-hosting/PORT-V2.0.md) because
  the loader constructs paths by string joining and two
  spellings of one file would otherwise miss the table.
  Dependency files are always read from disk (never
  overridden — only open documents are in the table).
- **G13** — `lsp_lsp.fer` (check part): the check pipeline
  with overrides. Find the context by walking up from the
  document's directory looking for `ferra.toml` (reuse
  `driver_discover_manifest`); project → resolve the graph
  (read-only, N10 — no lockfile write) + `loader_load_project`
  with overrides; standalone → `loader_load_program` with
  overrides; then `expand_program` →
  `typecheck_check_with_info` → `borrowck_check`. First
  error stops the pipeline. On a successful check, rebuild
  the symbol index (G16) from the checked program and the
  open documents' current text. On a failed check, keep the
  previous index (hover/definition keep working on the last
  good state). No codegen, ever. **Performance risk:** the
  Rust budget is well under 100 ms per check and the
  session tests assert < 500 ms from `didChange` to
  `publishDiagnostics` for a small file; the Ferra-written
  compiler checks the 1162-item test driver in ~3.3 s
  (stage-1) vs ~1.5 s for the Rust compiler, so a
  Ferra-built server will be several times slower per
  keystroke. Small files will still fit the 500 ms bound;
  large files may not — record the measured number at
  implementation time and, if it exceeds the bound, record
  it as a documented divergence rather than weakening the
  test silently.
- **G14** — `lsp_lsp.fer` (diagnostics part): error →
  diagnostic mapping. Severity always `Error` (1); `source`
  `"ferra"`; range `(line-1, col-1)` → `(line-1, col)`,
  single character wide, from the error's `err_file` /
  `err_line` / `err_col` (Ferra's real columns — see §4
  above). At most one diagnostic per file per check. On
  error, publish the diagnostic on the file it belongs to
  and an empty array for every *other* open document; on
  success, publish empty arrays for all open documents.
  The diagnostic's file must be matched to an open
  document by normalized path — an error in a dependency
  file publishes for that file's URI (the project
  attribution test, session script 3).
- **G15** — `types_typecheck.fer`: checker symbol/use
  recording (the docs/design/LSP-FMT.md §6.4 equivalent — the largest
  checker change in this port). Extend `ProgramInfo` with
  new parallel `Vec`s (or widen the `vartypes` stride —
  decide; widening changes every `vartypes` reader
  including the borrowcker's `tc_info_var_ty_by_ordinal`,
  so additive parallel vecs are safer): for every `let` /
  `let mut` / `let (a, b)` binding and every parameter —
  name, type index, **definition line/col**, mutable flag,
  is_param flag, scope depth, file index; for every *use*
  of a local binding — use line/col + the binding it
  resolves to; for every *use* of a top-level item — use
  line/col + internal name; for every method call
  (`recv.method(...)`) — receiver line/col + receiver
  resolved type (nothing recorded when unknown, so
  completion offers no methods there). The checker already
  walks every expression and resolves every name; this is
  bookkeeping at the sites that already exist, not a new
  traversal — but every new recording site must respect §5
  (no `&` of a `&str` binding, no tuple destructuring in
  the recording helpers). If a use cannot be resolved (error
  path), it is simply not recorded — the check fails anyway
  and the server keeps the previous index (G13).
- **G16** — New file `analysis_analysis.fer`: the symbol
  index, a port of `src/analysis.rs` (1498 lines). Sources,
  in order: top-level items from `Program.roots` + the
  loader's item→file data (N03) — every `Fn`, `Struct`,
  `Enum`, `Trait`, `Const`, and every method inside an
  `Impl` (recorded after `expand`, so trait methods resolve
  to their `impl Trait for Type` site); locals + uses from
  G15; modules from `mod foo;` declarations (resolved file
  from the loader). Each symbol records name, qualified
  name (from `display_names`), kind, file, line, col, and
  the hover detail string (§2.5 formats, Appendix B).
  Function signatures render from the AST arena's param /
  return type nodes via `ty_to_string` (there is no
  Rust-style `info.fns` map in Ferra `ProgramInfo` —
  verify at implementation time that the arena + `tys`
  render the same strings as `fn_detail` in
  `src/analysis.rs:1049`, including generic type params).
  The index is rebuilt from scratch on every successful
  check, keyed by document version (a hover for a stale
  position returns `null`, never a mismatched answer).
  Helpers to port: `word_at` (maximal `[A-Za-z0-9_]` run
  + `::` segments to the left), `in_string_or_comment`
  (scan the line — needs the lexer only in the weak sense
  of quote/comment detection; do not reuse the full lexer
  per keystroke without measuring), `builtin_methods` /
  `builtin_method_detail` (the method tables for known
  receiver types — `src/analysis.rs:1331,1411` — hand-port
  the table; it must be updated when a builtin changes,
  the same drift risk docs/design/LSP-FMT.md §8 Q3 notes for hover).
  References map: `(file, line, col)` → symbol index, as
  parallel `Vec`s (file idx / line / col / symbol idx),
  linear scan — hover/definition are single lookups, not
  hot paths.
- **G17** — `lsp_lsp.fer` (request handlers): hover,
  definition, completion. Hover: the symbol under the
  cursor from `word_at` on the **current** document text;
  `null` when not on a known symbol (builtins / `std::`
  items → `null`, docs/design/LSP-FMT.md §2.5). Definition: the same
  lookup, returning file URI + line/col range; locals
  resolve to their `let`/parameter site, methods to the
  `impl` method, qualified paths to the dependency file.
  Completion: snippets (the 12 templates, Appendix B,
  `kind: 15`, `insertTextFormat: 2`) + symbols from the
  index (`detail` = hover string, `insertTextFormat: 1`),
  snippets first then symbols, alphabetical within each
  group; method completion after `.` only when the receiver
  type is known (G15's method-call table), otherwise no
  method items at all; snippets only at statement/item
  positions (start of a line, or after `{` / `;`), never
  mid-expression, never inside strings or comments
  (`in_string_or_comment`, G16). No `resolve`
  (`resolveProvider: false`), no ranking beyond the LSP
  default, no auto-import (cross-package items insert the
  qualified path).
- **G18** — `lsp_lsp.fer` (URI part): `uri_to_path` /
  `path_to_uri`. `file://` URIs → filesystem paths, with
  hand-written percent-decoding (`%XX` hex → byte → char,
  N06 idiom; `+` is **not** a space in a `file:` URI).
  Path canonicalization: the Rust server canonicalizes
  document paths (`src/lsp.rs:960`); Ferra has no
  canonicalize (docs/self-hosting/PORT-V2.0.md G04), so use the lexical
  normalizer (`resolve_normalize_path`) and record the
  symlink blind spot (two spellings of one file via a
  symlink will register as two documents — the same
  limitation the v2.0 port documents for modules).
- **G19** — `driver.fer`: the `ferra lsp` CLI (owned by
  the lsp agent). Dispatch `lsp` before the unknown-command
  arm; any argument → `error: 'ferra lsp' takes no
  arguments`, exit 2; no flags in v2.0 (a future `--log
  <file>` is docs/design/LSP-FMT.md §8 Q5, not this port). Help text
  gains the `ferra lsp` section (docs/design/LSP-FMT.md §4.4 wording).
  The driver must not print anything else to stdout in
  `lsp` mode — stdout is exclusively protocol traffic.

## 5. Ferra-compiler pitfalls — how they constrain this port

The §P1 findings from docs/self-hosting/PORT-V2.0.md (silent miscompiles, all
load-bearing) apply directly to the new fmt/json/lsp code,
which is the most string- and table-heavy Ferra code yet
written. Each rule below names where it will bite:

- **Never take `&` of a struct field** (`&s.name`, owned or
  behind `&S`): garbage pointer AND length. Bites the JSON
  arena builders (a `JsonArena` struct's `strs` field), the
  analysis symbol table, and the document store. Copy the
  field to a local `String` first (`format!("{}", s.name)`)
  and take `&` of that. (`&` of a local `String`, a `Vec`
  element, or a temporary is fine.)
- **Never take `&` of a variable bound by a match pattern**
  (`Ok(text) => { ... &text ... }`): copy to a `let` first.
  Bites the framing loop (matching on the read result) and
  every JSON parser branch.
- **Never take `&` of a `&str`-typed binding**: pass the
  binding directly. Bites `tc_disp`-style helpers and every
  `format!` call site that forwards a `&str` parameter
  (confirmed with a segfault in P5, `test_typecheck.fer`
  exit 139).
- **Never destructure a tuple under `mod`** (`let (a, b) =
  call()`): bind the result and use field access
  (`r.0`, `r.1`). Bites the JSON parser (which naturally
  wants to return `(value, rest)`), the framing loop, and
  the formatter's group handling. Prefer small structs
  (`JsonParse { ok, node, next }`) or arena indices — a
  struct return lets callers read all fields (structs allow
  partial moves, tuples do not).
- **Tuples have NO partial moves**: read all `Copy` fields
  before moving a `String`/struct field out. Another reason
  to return arena indices (`i32`) rather than values from
  the JSON layer.
- **`String` methods do NOT work through `&mut String`**:
  string results must be RETURNED by value, never passed
  out through `&mut`. Bites the JSON serializer and the
  formatter's output accumulator — both must build a local
  `String` and return it. (`Vec::push` DOES work through
  `&mut Vec`.)
- **A value-position `match` whose `Err` arm diverges**
  (`return ...`) is rejected by the Ferra-written
  typechecker ("match arms have different types"). Use the
  statement form. Bites the framing loop and the check
  pipeline's error propagation.
- **Formatting a `char` VARIABLE with `{}` prints its code
  point**; only a char literal prints the character.
  Convert with `push` first. Bites the JSON serializer's
  escape handling and the URI percent-decoder.
- **Indexing a `Vec` out of bounds segfaults** (no message).
  Guard every arena index behind a length check — the JSON
  parser, the formatter's group stack, and the analysis
  reference map all index arenas in loops.
- **A local shadowing a `&mut Vec` parameter name** makes
  `&mut *name` dereference the local instead of reborrowing
  the parameter (P2 finding). Never let a local shadow a
  `&mut` parameter that is reborrowed later in the same
  function. Bites every `&mut Vec` threaded through the
  formatter and the loader-overrides code.
- **Passing a `&mut Vec` where `&Vec` is expected is a type
  error**; the shared reborrow is `&*param`, the mutable
  reborrow `&mut *param` — and `&mut *local_vec` (a `let
  mut` local) is a deref error, use `&mut local`. Bites
  every forwarding call site in the new modules.
- **An inline `Vec::new()` in a struct literal defaults to
  `Vec<i32>`** and fails codegen for `Vec<String>` fields.
  Give every empty vec a typed local first.
- **The borrow checker is flow-insensitive about moves**:
  returning a struct that moves a `Vec` from two branches
  fails. Single-exit style (`ok`/`err` locals, one final
  `return`). Bites the JSON value constructors and the
  formatter's group handling.
- **`match tok.kind` segfaults** (`lexer_token.fer` header):
  bind the kind to a local first. Bites the formatter's
  token walk directly.
- **The compiler's error location is unreliable for errors
  in `mod` files** (reports the root file with a fixed
  line). When a new module fails to compile, bisect in a
  scratch copy in `/tmp` — stub the suspect call, restore
  against a same-signature stub.

## 6. What is explicitly NOT in scope

Same as docs/design/LSP-FMT.md §2.3, plus the Ferra-specific items:

| Capability | Why not in this port |
|---|---|
| Find references / rename | Needs the reverse of the definition map + workspace-wide indexing; deferred in Rust v2.0 too (§2.3). |
| Formatting via LSP (`textDocument/formatting`, `rangeFormatting`) | Thin wrapper over `ferra fmt`, but format-on-save races with `didChange`; Rust v2.0 ships the CLI first (§2.3). Not in this port. |
| Workspace / document symbols, code actions, signature help, semantic tokens, inlay hints | Deferred in Rust v2.0 (§2.3); semantic tokens also need AST spans (§6.2), which do not exist. |
| Incremental sync (`textDocumentSync: 2`) | Full sync only, in both compilers (§2.2). |
| Multiple workspaces / `didChangeWatchedFiles` | First root only; the loader re-reads from disk per check (§2.3). |
| `ferra fmt --stdin` | Not in Rust v2.0 either (docs/design/LSP-FMT.md §8 Q4); editors write to a temp file and call `ferra fmt` on it. |
| `ferra lsp --log <file>` | Not in Rust v2.0 (§8 Q5); stderr logging only. |
| Reformatting `ferra-src-clean/` to canonical form | Idempotency only (§8 Q7, G06); reformatting ~33,500 lines of bootstrap source churns the bootstrap. |
| Formatting `ferra.toml` | Never (§1.9, §8 Q8); `ferra add` owns manifest formatting. |
| Windows / macOS targets for the new `std` functions | G01–G02 return `Err` there (P0 precedent); the Ferra-written compiler has no Windows target and its macOS target is Intel-structural only. |
| AST spans (§6.2) | Not in this port; diagnostic ranges stay single-character (§2.2). |
| `--target` / `--emit-asm` in the Ferra driver | Out of scope (docs/self-hosting/PORT-V2.0.md §0.2, G51); the `--emit-asm` mirror for G01–G02 follows the P0 pattern only because the `runtime_helpers_are_emitted` test asserts every label. |

## 7. Test coverage

### Rust reference tests (the oracle)

- Formatter: 27 unit tests in `src/fmt.rs` + CLI tests in
  `src/main.rs` (`cli_fmt_check`, `cli_fmt_diff`,
  `cli_fmt_errors`, …) + 10 golden pairs in `tests/fmt/`.
- JSON: 6 unit tests in `src/json.rs`.
- Analysis: 4 unit tests in `src/analysis.rs`.
- LSP: 9 scripted session tests in `tests/lsp_sessions.rs`
  (Appendix B) driving the real server over stdio, plus the
  < 500 ms timing assertion in session script 2.

### Gaps

- **G20** — New test driver `ferra-src-clean/test_json.fer`
  (G09) and `ferra-src-clean/test_fmt.fer` (G06): the JSON
  round-trip/escape/malformed cases and the fmt golden +
  idempotency + error + CLI cases, following the
  `test_manifest.fer` / `test_resolve.fer` pattern (PASS/FAIL
  per case, exits 0/1, runnable under both the Rust compiler
  and a fresh stage-1). The fmt CLI cases need temp
  directories — the Ferra test drivers create fixtures with
  `std::fs::write` + `create_dir_all` (docs/self-hosting/PORT-V2.0.md G52
  pattern) under a fixed `./tmp-…` dir, cleaned up
  afterwards (no `std::env::temp_dir()` equivalent exists).
- **G21** — LSP session tests **cannot** be written in
  Ferra: Ferra has no process spawning (`driver.fer`
  header; `ferra run` only prints the shell command), so no
  Ferra program can spawn `ferra lsp` and drive it over
  pipes. The 9 session scripts must live **outside** Ferra
  as a shell harness (new `ferra-src-clean/check_lsp_e2e.sh`,
  in the style of `check_port_e2e.sh`): drive the built
  port-stage2 binary with scripted `Content-Length` frames
  (via `printf` or a small Python driver), assert on the
  parsed JSON responses, and compare against the Rust
  server's responses on the same scripts. The harness
  covers lifecycle, diagnostics (single-file + project
  attribution), hover, definition, completion, robustness
  (unknown method → `-32601`, pre-`initialize` → `-32002`,
  malformed frame → server stays alive, incremental
  `didChange` ignored), no-arguments, and the exit codes.
  This is a structural gap, not a test-writing gap — do not
  attempt an in-Ferra LSP test double.
- **G22** — Re-bootstrap + gates (after the port): rebuild
  stage-1 (Rust) → stage-2 → stage-3 from
  `ferra-src-clean/main.fer`; gate is stage-2 vs stage-3
  byte-identical (`cmp` exit 0, keep the stage-3 file),
  fib 55 from both stage-2/3-built binaries, wc `4 13 75`,
  threads spawn 5050 / mutex 4000, channels mpsc 1000 /
  pipeline 110, and the full Ferra driver suite green under
  port-stage2 (current baseline: `test_driver.fer` 94/94,
  `test_loader_project.fer` 26/26, `test_typecheck.fer`
  63/63, `test_manifest.fer` 43/43, `test_resolve.fer`
  26/26 — plus the new `test_fmt.fer` / `test_json.fer`
  counts). Expect stage binaries to grow; record the sizes.
  Watch build RSS/time against the 1 GB gate (the LSP
  server holds a document store + a rebuilt index per
  check; the driver `check` on the compiler's own sources
  is the large-file case — re-measure RSS against the
  213 MB v1.3 figure, do not assume). Also re-run `cargo
  test` (338 + new Rust-side tests for G01–G02) and the
  LSP shell harness (G21) under port-stage2.

## 8. Phased implementation order

Phases are ordered by dependency; do not start a later phase
until the earlier one's gates are green. Each phase ends with
`cargo test` + the Ferra driver suite under a fresh stage-1
built from `ferra-src-clean/main.fer`. The P0 Rust-side std
work is a prerequisite for everything LSP-side — it must land
and be verified before any Ferra LSP code is written.

| Phase | Work | Gaps | Depends on | Gate |
|---|---|---|---|---|
| **P0** | Rust baseline + new `std` functions. Add `std::io::read_stdin_line` / `read_stdin_bytes` to the Rust compiler (typecheck arms + ELF runtime helpers + `--emit-asm` mirrors + the three borrowck lists in both compilers). Rebuild stage-1; verify both functions from a Ferra probe program (line read, exact-byte read, EOF behaviour, invalid UTF-8). | G01–G02 | — (Rust-side, by the coordinator) | `cargo test` green (338+new); probe program reads a framed message from stdin under stage-1 |
| **P1** | Formatter. Lexer comment mode, `fmt_fmt.fer` core, `ferra fmt` CLI + unified differ, golden + idempotency tests. | G03–G06 | — (independent of P0) | 10 golden pairs byte-exact; idempotency over `examples/` + `tests/` + `ferra-src-clean/`; CLI exit codes 0/1/2 |
| **P2** | JSON layer. Flat-arena value, parser, serializer, `test_json.fer`. | G07–G09 | — (independent of P0/P1) | Round-trip + escape + malformed cases green under Rust compiler AND stage-1 |
| **P3** | Checker recording + loader overrides. `ProgramInfo` extensions (G15), overrides threading (G12). No LSP server yet. | G12, G15 | P0 (only for compiling LSP callers — the recording itself needs no std fn) | Existing checker tests green (`test_typecheck.fer` 63/63); a probe program shows locals/uses/method-calls recorded with line/col |
| **P4** | Analysis + LSP server + driver dispatch. `analysis_analysis.fer`, `lsp_lsp.fer` (framing, lifecycle, check pipeline, diagnostics, hover/definition/completion, URIs), `ferra lsp` dispatch + help. | G10–G11, G13–G14, G16–G19 | P0, P2, P3 | Shell harness (G21) green against a stage-1-built server; 9 session scripts match the Rust server's responses |
| **P5** | Tests + e2e + re-bootstrap + docs. Shell harness under port-stage2, full gates, docs. | G20–G22 | P1–P4 | Stage-2 vs stage-3 byte-identical; drivers green; harness green under port-stage2; `.agents/plan.md`, `docs/INDEX.md`, docs/SPEC.md updated |

Notes on the order:

- **P0 before P3/P4** because no Ferra LSP code can compile
  until the Rust compiler exposes the stdin functions — and
  stage-1 is rebuilt from the Rust compiler, so the Rust
  change must land first. This is the one phase that touches
  `src/*.rs`.
- **P1 and P2 are independent** of P0 and of each other:
  the formatter needs no std function and no JSON, and the
  JSON layer needs no std function. Either can start now;
  both can land before the LSP.
- **P3 before P4** because the analysis index is built from
  the checker's recordings — writing the server first means
  compiling against tables that do not exist.
- **P4's check pipeline depends on P3's overrides** (G12):
  without overrides the server can only check on-disk text,
  which makes `didChange` diagnostics wrong for unsaved
  buffers — the core editor loop.
- **P5's re-bootstrap is last** so the stage binaries are
  built once, from the finished tree, not re-built per phase.

## 9. Risks (ranked)

1. **Stdin/stdout are the critical path (G01–G02).** The
   entire LSP depends on two Rust-side functions that do not
   exist yet, in a part of the compiler (`src/`, both
   emitters, both borrowckers) this task may not touch. A
   short read, a missing `\r` strip, or a byte-vs-char
   length error in the helpers corrupts every frame the
   server ever reads. Mitigation: P0 is a separate, small,
   independently verifiable phase with a probe program; do
   not start P4 until the probe passes under a fresh stage-1.
2. **The JSON representation cannot transliterate Rust
   (G07).** The flat-arena redesign is the biggest
   judgement call in the port: every `Json`-shaped helper in
   `src/lsp.rs` and `src/analysis.rs` (object building,
   field lookup, array iteration) becomes index arithmetic
   over parallel `Vec`s. A wrong child range corrupts a
   response silently — the failure is a malformed frame the
   editor rejects, not a compiler error. Mitigation: port
   `src/json.rs` unit tests as Ferra driver cases in P2,
   before anything depends on the arena; assert field order
   explicitly (insertion order is a wire-visible property).
3. **Checker recording touches the hot path (G15).** The
   new `ProgramInfo` tables are written at every `let`,
   parameter, use, and method call the checker visits. A
   recording bug that changes checker behaviour (rather than
   just adding data) breaks every existing typecheck test;
   a recording site that takes `&` of a `&str` binding
   segfaults (P5 precedent). Mitigation: additive parallel
   vecs (do not widen the `vartypes` stride — the
   borrowcker reads it); `test_typecheck.fer` 63/63 must
   stay green throughout P3.
4. **Formatter rule fidelity (G04).** 2503 lines of Rust
   become Ferra code written against the §1 rules, with the
   group stack, the `<`/`>` state flag, and width-measured
   breaking all needing exact reproduction — a wrong spacing
   rule fails a golden pair, but a subtly wrong break rule
   only fails idempotency on a large file. Mitigation:
   golden pairs first (they are the oracle), then the
   idempotency gate over `examples/` + `tests/` +
   `ferra-src-clean/` (33,500 lines of real Ferra code).
5. **No in-Ferra LSP tests (G21).** The session tests that
   prove the server works cannot be written in the language
   they test. A shell harness is the only option, and shell
   harnesses rot faster than in-language tests. Mitigation:
   mirror the 9 Rust session scripts 1:1 in the harness and
   run it under port-stage2 in P5; keep the harness next to
   the other Ferra harnesses (`check_port_e2e.sh` style).
6. **Performance: the Ferra-built server will be slower
   (G13).** Full re-check per keystroke on a compiler that
   checks the test driver in ~3.3 s (stage-1) vs ~1.5 s
   (Rust). The 500 ms timing assertion may not hold for
   large files under the Ferra-built server. Mitigation:
   measure at implementation time; record a divergence
   rather than weakening the test silently.
7. **Loader overrides threading (G12).** The overrides
   table must be consulted at exactly the read sites and
   keyed by normalized path; a missed site means the server
   checks stale disk text after an edit (wrong diagnostics,
   the exact failure the LSP exists to prevent). Mitigation:
   a dedicated test — open a file, `didChange` it to
   broken text without saving, assert the diagnostic
   reflects the buffer, not the disk.
8. **Determinism: `HashMap` iteration order (G07, G16).**
   Response field order and symbol order must come from
   `Vec`s only. Any ordering that accidentally flows through
   a `HashMap` is nondeterministic run to run. Mitigation:
   order lives only in `Vec`s; the harness diffs repeated
   responses.
9. **Scope creep: LSP-via-formatting, references, rename
   (§6).** All three are visible "missing" capabilities once
   the server exists, and all three are large separate
   pieces of work. Mitigation: keep them explicitly out of
   scope; do not add a stub formatting endpoint or a partial
   references implementation to make the server look
   complete.

## Appendix A — Gap index (22 gaps)

| Gap | Area | Ferra file(s) | Change |
|---|---|---|---|
| G01 | `read_stdin_line` std fn | `src/typecheck.rs`, `src/elf.rs`, `src/codegen.rs`, `src/borrowck.rs` (Rust-side) + `borrowck_borrowck.fer` | New `std::io::read_stdin_line`, P0 prerequisite |
| G02 | `read_stdin_bytes` std fn | same as G01 (Rust-side) | New `std::io::read_stdin_bytes`, P0 prerequisite |
| G03 | Comment-preserving lex mode | `lexer_lexer.fer`, `lexer_token.fer` | `lex_with_comments`, kind codes 80/81 |
| G04 | Formatter core | `fmt_fmt.fer` (new) | Token walk, groups, rules §1.2–§1.10 |
| G05 | `ferra fmt` CLI | `driver.fer` | Walk, `--check`/`--diff` + unified differ, exit codes, help |
| G06 | Formatter tests | `ferra-src-clean/test_fmt.fer` (new) | 10 golden pairs, idempotency, error + CLI cases |
| G07 | JSON value representation | `json_json.fer` (new) | Flat arena (not `Vec<Json>` — unrepresentable) |
| G08 | JSON parser | `json_json.fer` | Recursive descent, escapes + surrogates, numbers as `i64` |
| G09 | JSON serializer | `json_json.fer` | RFC 8259 escaping, compact, insertion order |
| G10 | stdio framing loop | `lsp_lsp.fer` (new) | Headers, `Content-Length`, UTF-8, EOF → exit 1 |
| G11 | Document store + lifecycle | `lsp_lsp.fer` | `initialize`/`shutdown`/`exit`, `-32002`, full sync only |
| G12 | Loader overrides | `modules_loader.fer` | Overrides table through load/collect/load_project |
| G13 | Check pipeline | `lsp_lsp.fer` | Manifest walk-up, resolve read-only, expand/check/borrowck, keep-previous-index |
| G14 | Diagnostics mapping | `lsp_lsp.fer` | Single diagnostic, file attribution, empty arrays |
| G15 | Checker symbol/use recording | `types_typecheck.fer` | `ProgramInfo` extensions: def line/col, mutable, is_param, uses, method calls |
| G16 | Symbol index | `analysis_analysis.fer` (new) | Symbols, references map, hover strings, `word_at`, builtin method tables |
| G17 | Hover/definition/completion | `lsp_lsp.fer` | 12 snippets byte-exact, method gating, trigger chars |
| G18 | URI handling | `lsp_lsp.fer` | `file://`, percent-decode, lexical normalize (no canonicalize) |
| G19 | `ferra lsp` CLI | `driver.fer` | No-args dispatch, exit codes, help |
| G20 | JSON + fmt test drivers | `ferra-src-clean/test_json.fer`, `test_fmt.fer` | Ferra-side driver cases (see also G06) |
| G21 | LSP session tests | `ferra-src-clean/check_lsp_e2e.sh` (new) | Shell harness — no in-Ferra session tests possible |
| G22 | Re-bootstrap + docs | (verification only) | Stage-1→2→3 byte-identity + drivers; plan/INDEX/SPEC |

## Appendix B — Exact Rust reference behaviour to match

### B.1 Snippet templates (12, `src/lsp.rs:25-38`, byte-exact)

| Trigger label | `insertText` |
|---|---|
| `fn` | `fn ${1:name}(${2:args}) -> ${3:Ret} {\n\t$0\n}` |
| `struct` | `struct ${1:Name} {\n\t${2:field}: ${3:Type},\n}` |
| `enum` | `enum ${1:Name} {\n\t${2:Variant},\n}` |
| `impl` | `impl ${1:Type} {\n\t$0\n}` |
| `trait` | `trait ${1:Name} {\n\tfn ${2:method}(&self) -> ${3:Ret};\n}` |
| `match` | `match ${1:expr} {\n\t${2:pattern} => ${3:expr},\n\t_ => ${4:expr},\n}` |
| `println!` | `println!(${1:"{}"}${2:, args});` |
| `eprintln!` | `eprintln!(${1:"{}"}${2:, args});` |
| `let` | `let ${1:mut }${2:name} = ${3:expr};` |
| `for` | `for ${1:item} in ${2:iter} {\n\t$0\n}` |
| `while` | `while (${1:cond}) {\n\t$0\n}` |
| `if` | `if (${1:cond}) {\n\t$0\n}` |

Note the `while`/`if` parens (§0.3): reproduce them, do not fix them.

### B.2 `initialize` result (`src/lsp.rs:200-218`)

```json
{
  "capabilities": {
    "textDocumentSync": 1,
    "hoverProvider": true,
    "definitionProvider": true,
    "completionProvider": {
      "triggerCharacters": [".", ":"],
      "resolveProvider": false
    }
  },
  "serverInfo": { "name": "ferra-lsp", "version": "2.1.0" }
}
```

### B.3 Hover detail strings (docs/design/LSP-FMT.md §2.5, exact formats)

| Symbol kind | Hover contents |
|---|---|
| Function | `fn name(param: Type, ...) -> Ret`, then `function` — plus ` — package 'text-utils'` when cross-package. Generic functions show type parameters: `fn id<T>(x: T) -> T`. |
| Method | `fn Type::method(&self, ...) -> Ret` |
| Struct / enum / trait | the declaration line as written, e.g. `struct Point { x: i32, y: i32 }` (fields on one line in the hover) or `trait Show { fn show(&self) -> String; }` (signatures joined with `; `). |
| Const | `const NAME: Type = <value>` — the value as written in source. |
| Local / parameter | `let name: Type` or `param name: Type` — annotation if present, else inferred type. A `mut` binding shows `let mut name: Type`. |
| Module (`mod foo;`) | `mod foo` — plus the resolved file path on a second line, e.g. `src/cli.fer`. |
| Builtin / `std::` item | No hover (`null`). |

### B.4 Golden pairs (`tests/fmt/`, docs/design/LSP-FMT.md §5.1)

| File | Covers |
|---|---|
| `indent.fer` | 4-space indent, nested blocks, match arms, continuation indent |
| `spacing.fer` | every row of the §1.4 table, incl. generics vs comparison `<` |
| `blank_lines.fer` | item separation, `mod` groups, run collapse, no blank after `{` |
| `trailing_commas.fer` | multi-line vs single-line lists, match arms, struct/enum lists |
| `line_length.fer` | 100-col break of params and call args; long binary expr left alone; long string left alone |
| `comments.fer` | trailing comments stay trailing, own-line comments re-indent, block comments byte-identical, header comment attached |
| `macros.fer` | `println!` / `format!` spacing; format string untouched |
| `structs_enums.fer` | struct literals, enum declarations, `impl` blocks, trait declarations |
| `no_reformat.fer` | string escapes, char escapes, numeric suffixes byte-identical |
| `already_formatted.fer` | a canonical file formats to itself (the fixed point) |

### B.5 Session tests (`tests/lsp_sessions.rs`, 9 tests)

`lsp_lifecycle`, `lsp_exit_without_shutdown_is_1`,
`lsp_diagnostics_single_file`,
`lsp_diagnostics_project_file_attribution`, `lsp_hover`,
`lsp_definition`, `lsp_completion`, `lsp_robustness`,
`lsp_takes_no_arguments`. Script 2 asserts < 500 ms from
`didChange` to `publishDiagnostics` for a small file.

### B.6 JSON-RPC error codes used (`src/lsp.rs`)

`-32700` parse error, `-32600` invalid request, `-32601`
method not found, `-32602` invalid params, `-32603` internal
error, `-32002` server not initialized.

### B.7 Exit codes (docs/design/LSP-FMT.md §4.3)

`ferra fmt`: 0 formatted / already formatted; `--check` /
`--diff`: 0 no change, 1 would change; 2 usage / lex-parse /
I/O error. `ferra lsp`: 0 after `shutdown` + `exit`; 1 on
`exit` without `shutdown` or EOF on stdin; 2 on any argument.
