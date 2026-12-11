# Port v4.3.1 — `[features]` in the Ferra-written compiler

> Status: **ported and verified 2026-12-11.** Design:
> `docs/design/V4.3.1.md` (semantics frozen before implementation).
> Rust implementation first, then this port to exactly the same
> semantics (roadmap port rule). Not yet pushed, tagged, or
> released; that is Dat's manual step.

## What was ported

- **Lexer:** `#` token (kind code 82, appended so existing codes
  are stable).
- **Parser/AST:** `#[cfg(...)]` attributes before top-level items
  (`fn` incl. `pub`/`unsafe`/`async`, `struct`, `enum`, `const`,
  `mod`, `impl`, `trait`), predicates `feature = "..."`,
  `not(...)`, `all(...)`, `any(...)`. The AST proper is unchanged:
  the predicate is encoded canonically in a side table parallel to
  the item roots (`ParseResult.cfgs`, entry
  `<pub-flag><attr-line>:<predicate>`, `""` when ungated), exactly
  like the Rust compiler's `Program::item_cfgs`. Unknown attributes
  and unknown cfg predicates are parse errors with the Rust
  messages, never ignored.
- **Manifest:** `[features]` section, dependency keys
  `optional` / `features` / `default-features`, inline-table
  boolean and string-array values, and the full manifest-local
  validation (plain feature names, `dep:<name>` targets, strong
  `dep/feature` and weak `dep?/feature` legality). No implicit
  features for optional dependencies.
- **Resolver:** the plain DFS became the same fixpoint resolver as
  Rust: optional dependencies are discovered only when enabled
  (a disabled optional dependency's manifest is not read and its
  path need not exist), feature requests unify by union across the
  graph, weak references fire only if the dependency is included
  some other way, unknown requested features are resolution errors,
  and the final order is topological over included edges.
- **Loader:** cfg filtering per owning package before module
  loading / name resolution / typecheck / borrowck / codegen;
  a gated-off `mod foo;` does not load `foo.fer`; in project mode
  every cfg feature name must be declared by the owning package
  (including short-circuit branches); single-file mode uses the
  CLI `--features` set as the enabled set with no declared-set
  validation (documented asymmetry). Referencing a disabled
  optional dependency gives the dedicated diagnostic.
- **Lockfile/fingerprint:** `ferra.lock` stays format version 1 and
  records `features = "a,b,c"` (sorted) when the enabled set is
  non-empty; `--locked` compares feature sets exactly. The
  incremental fingerprint mixes the enabled set in and the `.fp`
  line gains a fourth field (sorted features or `-`).
- **CLI:** `--features <list>` (repeatable, comma/space separated,
  also `--features=<list>`), `--no-default-features`,
  `--all-features` for project `build`/`run`/`check`;
  `--features` in single-file mode; `ferra add --features`,
  `--no-default-features`, `--optional` with pre-edit validation
  for path and registry dependencies (git validated at build).
  Workspace `--workspace` applies the CLI selection to every
  member and unifies shared packages across members.
- **Formatter:** cfg attributes are preserved, never evaluated,
  printed on their own line directly above the item
  (`#[cfg(feature = "tls")]`), no blank line between attribute and
  item, idempotent.
- **LSP:** no crash on `#`/cfg; diagnostics use the real project
  check with the default selection. One wording deviation from the
  design doc: document symbols use the same cfg-filtered program
  as diagnostics in **both** compilers (verified side by side on a
  gated item), rather than an unfiltered parse.

Flat representations follow the clean-compiler conventions:
feature definitions and enabled sets are comma-joined sorted
strings in parallel vectors. The compiler implements features but
does not use them in its own sources.

## Measured verification (2026-12-11)

| Gate | Result |
|---|---|
| `cargo test` (Rust, chunked, low parallelism) | **607 passed** = 528 unit + 79 integration (dns 2, http 9, json 2, regex 2, registry 7, lsp_sessions 17, tls 23, ui 9, crypto 8) |
| Ferra test drivers | test_manifest 47/47, test_parser 34/34, test_resolve 33/33, test_fmt 286/286 (incl. tree idempotence) |
| e2e harness (`check_port_e2e.sh`, Rust vs Ferra) | **150/150** under port-stage1 and again under port-stage3 (incl. the new v4.3.1 section: default/secure/locked/unknown/no-default/all-features, single-file cfg, `ferra add` feature keys) |
| LSP harness (`check_lsp.sh`) | **137/137** under port-stage3 |
| fib / wc / threads spawn / mutex / channels mpsc / pipeline / threads_alloc | `55` / `4 13 75` / `5050` / `4000` / `1000` / `110` / `22000 22000` (threads_alloc also `--emit-asm`: `22000 22000`) |
| Package wc (project mode) | `4 13 75` |
| Same gates under port-stage3 | fib `55`, wc `4 13 75`, spawn `5050`, mutex `4000`, mpsc `1000`, pipeline `110`, alloc `22000 22000` |
| `ferra fmt --check` | cfg fixture expected file clean (exit 0); `ferra-src-clean` idempotence covered by test_fmt trees. Pre-existing non-canonical files under `examples/`/`packages/` are unchanged by this work |
| Re-bootstrap | stage-2 == stage-3 byte-identical (`cmp` exit 0), **5,401,152 bytes**, SHA-256 `eb8b50206cca24684b7d5ba6930532791ab853132fe3592a51a4b22a213bb55e` (after the 4.3.1 version bump; pre-bump bootstrap was also byte-identical at the same size) |

Checked-in lockfiles under `packages/` (wc, diamond,
hello-server, hello-server-v2, tls-server) were regenerated:
they gain `features = "default"` lines.

## Not in v4.3.1 (by design)

cfg on statements/expressions/fields/variants/match arms/methods
inside `impl`/`trait`; non-feature cfg predicates; `cfg!()`;
`cfg_attr`; build scripts; target-specific dependency tables;
renamed dependencies; dev/build dependencies. See
`docs/design/V4.3.1.md` for the full list and rationale.
