# Ferra v2.0 — LSP + formatter

> Status: implemented and verified, 2026-12-09 — `cargo test` 326/326.
> Design: §1–§5 are the contract (formatter rules, LSP scope,
> architecture, CLI, test plan). §6 lists the small upstream
> changes the compiler needed before this work landed.
> §7 is the implementation order; §8 lists the open questions the
> implementer must resolve, in priority order.
>
> Scope: one thing — a **formatter** (`ferra fmt`) and a **minimal
> language server** (`ferra lsp`) for Ferra v2.0. Both reuse the
> existing Rust compiler (lexer, parser, module loader, type
> checker) and add no Rust crates (`Cargo.toml` stays
> dependency-free, `.agents/AGENTS.md` §5). The Ferra-written
> compiler is NOT ported to this work: it does not format code and
> does not serve LSP requests, and the bootstrap gate only verifies
> that it still builds and runs after the Rust-compiler changes.
>
> How to read this file: §1 states the formatter rules exactly —
> a formatter must be deterministic, so every rule is written to
> be implementable without judgement calls. §2 states the LSP
> subset and, just as importantly, what is NOT in it. §3 is the
> architecture (why a token-stream formatter, why a hand-rolled
> JSON layer). §4 is the CLI surface, including exit codes. §5 is
> the test plan. §6 is the list of prerequisite changes to the
> existing compiler passes.

## 1. The formatter — rules

### 1.1 Decision: a token-stream formatter, not an AST pretty-printer

The formatter works on the **token stream plus the original
source text**, not on the AST. It normalizes whitespace,
indentation, and blank lines between tokens, and re-emits every
token's original spelling. It never parses expressions into a
tree and never re-prints one.

Rationale — all three are properties of the current compiler
that an AST printer would have to fight:

1. **The lexer drops comments.** `lex()` in `src/lexer.rs`
   discards `//` and `/* ... */` comments entirely; they never
   reach the AST. An AST printer would silently delete every
   comment in the file. A token-stream formatter can preserve
   them (§1.7), once the lexer gains a comment-preserving mode
   (§6.1).
2. **The AST drops source spellings.** A string token's decoded
   value is stored (`TokenKind::Str` holds the unescaped text),
   so re-printing a string from the AST would change its
   escapes (`"a\nb"` could come back as a literal newline, which
   is a lex error). Integer/float suffixes, char escapes, and
   the exact text of every literal survive only in the source.
   The formatter re-emits source text, so literals are
   byte-identical by construction.
3. **The AST drops most columns.** The type checker header
   (`src/typecheck.rs`) notes that error locations carry an
   accurate line but column 1, because the AST stores no
   per-expression columns. A pretty-printer needs exact spans
   for every construct it lays out; the AST does not have them.
   A token stream does (every `Token` carries `line`/`col`).

Consequences of this choice, accepted deliberately:

- The formatter understands **layout, not semantics**. It knows
  nesting depth (braces, brackets, parens), statement boundaries
  (`;`), and a small amount of keyword context (`fn`, `if`,
  `match`, `struct`, `impl`, `mod`, ...). It does not know types,
  does not resolve names, and cannot re-order or re-associate
  anything. That is a feature: formatting can never change what
  the program means, because it never touches token order or
  token text.
- The formatter **requires the file to parse**. Before formatting
  a file it runs `parser::parse` on it; a file that does not
  parse is left untouched and reported as an error (§4.3). This
  is the safety net that keeps a layout-only tool from mangling
  broken code: if the token stream is not a valid program, no
  layout decision is trustworthy.
- The formatter does **not** typecheck. A file with type errors
  formats fine, as long as it parses. Formatting must work in
  an editor while the user is mid-edit and the program does not
  yet check — that is the whole point of `ferra fmt` existing
  separately from `ferra check`.

### 1.2 Indentation

- **4 spaces per level.** No tabs anywhere in formatted output.
  A tab in the input is treated as whitespace and re-emitted as
  the spaces the indent level requires.
- Indent increases by one level after `{`, `[`, `(` when the
  matching closer is on a later line, and after a `=>` arm whose
  body is a block. It decreases before the matching closer.
- **Continuation indent is +1 level** (4 spaces) relative to the
  statement's indent, for broken argument/parameter lists
  (§1.5). There is no "align to the opening paren" style:
  continuation lines always indent by exactly one level, never
  to a column derived from the line above. This keeps the rule
  implementable from the token stream alone.
- Labels do not exist in Ferra; nothing else needs a special
  indent rule.

### 1.3 Braces — K&R, always

- The opening `{` of a function body, `if`/`else` branch,
  `loop`/`while`/`for` body, `match` scrutinee block, `struct`
  / `enum` / `impl` / `trait` / `unsafe` block goes on the **same
  line** as the header, preceded by exactly one space:
  `fn main() {`, `if x > 0 {`, `} else {`, `match n {`,
  `struct Point {`, `impl i32 {`.
- `else` goes on the same line as the closing `}` of the `if`
  branch: `} else {`, never `}\nelse {`.
- A closing `}` goes on its own line at the indent of the line
  that opened the block — except for the empty-block rule below
  and the `} else {` / `},` cases.
- **Empty blocks stay on one line:** `fn f() {}`, `Ok(()) => {}`,
  an empty `impl` block `impl Foo {}`. No space is inserted or
  removed inside: `{}` exactly. A block that contains only a
  comment is NOT empty: the comment forces multi-line layout
  (§1.7).
- A block used as a match-arm body or an `if` expression value
  follows the same rules; the formatter does not distinguish
  "statement block" from "expression block" — both are brace
  pairs at a nesting level.

### 1.4 Spacing

Spaces are normalized per token pair. The complete table (the
implementer must implement exactly this; anything not listed
here keeps zero spaces unless §1.2/§1.5 says otherwise):

| Context | Rule | Example |
|---|---|---|
| Binary operators `+ - * / % == != < <= > >= && \|\| & \| ^ << >>` | one space each side | `a + b`, `x == 1` |
| Assignment `= += -= *= /= %=` | one space each side | `x += 1` |
| `->` (return type) | one space each side | `fn f() -> i32` |
| `=>` (match arm) | one space each side | `Ok(v) => v + 1,` |
| `:` in a type annotation or struct field | no space before, one after | `let x: i32`, `Point { x: 1 }` |
| `:` in a struct literal field | same as above | `Point { x: 1, y: 2 }` |
| `,` | no space before, one after | `f(a, b)`, `[1, 2, 3]` |
| `;` | no space before; newline (or end of line) after | `let x = 5;` |
| `::` | no spaces either side | `std::fs::read_to_string` |
| `.` (field access / method call) | no spaces either side | `s.len()`, `p.x` |
| `..` (range) | no spaces either side | `0..10`, `a..b` |
| `!` in a macro call `name!(...)` | no space before `!`, none after | `println!("{}", x)` |
| `!` as unary not | no space after | `!in_word` |
| Unary `-`, `*` (deref), `&` / `&mut` | no space after | `-x`, `*y`, `&x`, `&mut x` |
| `(` after a function/macro name | no space | `f(x)`, `vec![1, 2]` |
| `(` after a keyword (`if`, `while`, `for`, `match`, `return`) | Ferra keywords take no parens except `match` scrutinee and `for` — none apply: `if` takes a bare condition, `for i in 0..10` has no parens | `if x > 0 {`, `for i in 0..10 {` |
| `[` (index / array literal) | no space after `[`, none before `]`; no space before `[` in an index | `v[0]`, `[1, 2]` |
| `?` (try operator) | no space before | `read_num("42")?` |
| `as` (cast) | one space each side | `x as i64` |
| `in` (for loop) | one space each side | `for i in 0..10` |
| Keywords before `{` or an identifier | one space | `fn main`, `let mut x`, `pub fn f` |
| `{` / `}` of a struct literal or empty block | one space inside each side when on one line | `Point { x: 1 }`, `Ok(()) => {}` |
| `{` / `}` of a multi-line block | newline after `{`, newline before `}` (§1.3) | — |
| `<` / `>` in generic arguments / type parameters | no spaces inside | `Vec<i32>`, `fn id<T>(x: T)` |
| `<` / `>` as comparison | binary-operator rule (spaces) | `a < b` |
| `(` / `)` in a tuple type or pattern | no space after `(`, none before `)` | `(i32, String)`, `let (a, b) = t;` |

Disambiguation note: `<` after an identifier in type position
(`Vec<i32>`, `fn f<T: Show>`) is generic punctuation; `<` in
expression position is comparison. The formatter decides by
context: inside a type (after `:`, `->`, `as`, inside `<...>` or
a generic parameter list) `<`/`>` are punctuation; elsewhere
they are binary operators. The parser's `parse_type` already
makes this distinction; the formatter mirrors it with a small
state flag (in-type vs in-expression), tracked from the
preceding `:` / `->` / `fn` header context. If the context is
ever ambiguous, the formatter defaults to the binary-operator
spacing (spaces) — a wrong guess there only costs a space, and
the file still parses.

### 1.5 Line length and breaking — max 100 columns, soft limit

- **Maximum line width is 100 columns.** A line longer than
  100 columns after formatting is allowed only when no rule in
  this section can shorten it (§1.5, last paragraph). The
  formatter never produces a line longer than the input line it
  replaces, except by adding a trailing comma (§1.6) or a space
  required by §1.4.
- **What the formatter breaks.** Only two constructs are ever
  broken across lines:
  1. **Function parameter lists** (declarations, including
     `impl` methods and `trait` signatures): if the one-line
     form exceeds 100 columns, put one parameter per line,
     each indented one level, with a trailing comma (§1.6),
     and the closing `)` on its own line at the `fn` indent:
     ```rust
     fn very_long_function_name(
         first_param: VeryLongTypeName,
         second_param: AnotherType,
     ) -> i32 {
     ```
  2. **Call argument lists** (function calls, method calls,
     macro invocations, struct literals, array literals, enum
     variant payloads): if the one-line form exceeds 100
     columns, put one argument per line with the same layout
     (trailing comma, closer on its own line).
- **What the formatter never breaks.** Binary expressions
  (`a + b + c + ...`), long `if` conditions, long `let`
  right-hand sides, long string literals, and long type
  annotations are left on one line however long they are. A
  token-stream formatter cannot re-associate an expression
  safely, and guessing a break point inside an expression
  risks changing readability without any guarantee of
  correctness. This is the single biggest deliberate limitation
  of the v2.0 formatter; breaking expressions is future work
  (§8, Q1) and needs an AST with spans (§6.2).
- **String literals are never split.** A string that makes a
  line exceed 100 columns stays whole on its line. Ferra has no
  string continuation syntax, so splitting one would change
  the program.
- **Breaking is all-or-nothing per list.** A parameter or
  argument list is either entirely on one line or one item per
  line. There is no "pack as many as fit" layout: it is harder
  to implement from tokens, harder to read in diffs, and
  non-idempotent in edge cases.
- **Already-broken lists stay broken.** If the input already
  has a parameter/argument list across multiple lines, the
  formatter keeps it multi-line (one item per line) even if
  the one-line form would fit in 100 columns. Rationale: the
  author broke it deliberately (usually to put one long item
  per line for readability), and collapsing it would fight the
  author on every run. Idempotency is preserved either way.

### 1.6 Trailing commas

- A multi-line parameter list, argument list, struct literal,
  array literal, enum variant list, or struct field list **ends
  with a trailing comma** after its last item. The formatter
  adds one if missing.
- A single-line list **never** has a trailing comma. The
  formatter removes one if present (e.g. `f(a, b,)` becomes
  `f(a, b)`).
- Match arms always end with a comma, on one line or many:
  `Ok(v) => v + 1,` — the parser requires the comma after a
  non-block arm body, and the formatter keeps it. A block arm
  body (`Ok(()) => {},`) also keeps its comma; the comma
  belongs to the arm, not to the block.
- Enum variant lists and struct field lists: one variant/field
  per line, trailing comma on the last one. A struct or enum
  with a single field/variant stays multi-line (one per line)
  — unlike parameter lists, item declarations are never
  collapsed to one line, because `struct Point { x: i32, y: i32 }`
  on one line reads worse than the two-line form and the
  declaration is the unit of documentation.

### 1.7 Blank lines

- **Exactly one blank line between top-level items** (`fn`,
  `struct`, `enum`, `const`, `impl`, `trait`, `mod`). No blank
  line before the first item, none after the last.
- **Consecutive `mod` declarations are not separated by blank
  lines.** `mod a;` followed by `mod b;` stays adjacent:
  ```rust
  mod a;
  mod b;

  fn main() {
  ```
  A `mod` group is followed by one blank line before the next
  item, like any other item boundary.
- **At most one consecutive blank line anywhere.** A run of two
  or more blank lines collapses to one. This applies inside
  function bodies too: the formatter never deletes a single
  blank line the author wrote inside a body (it separates
  logical steps), but it never allows two.
- **No blank line immediately after `{` or immediately before
  `}`**, at any nesting level.
- **No blank line between a `//` file-header comment block and
  the first item.** A comment block at the top of the file
  (e.g. the `// wc — ...` header in `examples/wc.fer`) stays
  attached to the file, not separated from the code by a blank
  line it did not have. In general, blank lines around comments
  follow the same rules as blank lines around code: the
  formatter normalizes runs, it does not invent or delete
  single blank lines next to a comment.

### 1.8 Comments — preserved, never reformatted, never moved

- **Line comments (`// ...`).** The comment text is re-emitted
  byte-for-byte, including its leading `//` and every character
  after it. The formatter never rewrites comment contents, never
  re-wraps them, never changes `//foo` to `// foo`.
  - A comment on its own line is re-indented to the current
    indent level and stays on its own line.
  - A trailing comment (code followed by `//` on the same line)
    stays trailing on the same line, preceded by exactly one
    space: `let x = 5; // note`. If the line would then exceed
    100 columns, the comment still stays trailing — the
    formatter never moves a trailing comment to its own line,
    because it cannot know whether the comment documents that
    line or the next one.
- **Block comments (`/* ... */`).** The comment text is
  re-emitted byte-for-byte, including internal newlines.
  - A block comment that starts a line is re-indented: only
    its first line moves to the current indent; the inner
    lines keep their original relative indentation (the
    formatter does not know the comment's internal layout).
  - An inline block comment (between two tokens on one line,
    e.g. `let x = /* default */ 5;`) stays inline, with
    exactly one space on each side.
  - An unterminated block comment is a lex error; the file is
    not formatted (§1.1).
- **Comments are never deleted, never merged, never split.**
  A comment attached to a token by line adjacency stays
  attached to that token: the formatter emits tokens in
  original order, so a comment can never migrate to a different
  statement. This is the property an AST printer cannot offer
  (§1.1) and the reason the formatter is token-based.

### 1.9 What is NOT reformatted, and why

| Thing | Formatter behaviour | Why |
|---|---|---|
| String literal contents | byte-identical, including escapes as written | The lexer decodes escapes; re-printing from a decoded value would change the source and could produce an invalid literal (§1.1). Only the whitespace *around* the literal is normalized. |
| Char literal contents | byte-identical | Same reason as strings. |
| Comment contents | byte-identical (§1.8) | Comments are prose, not code; the formatter has no model of their layout, and rewriting them destroys intent. |
| Macro invocation arguments other than spacing | spacing/commas normalized like a call (§1.4, §1.5); the format string itself untouched | `println!` / `format!` / `panic!` take a format string whose `{}` placeholders are positional — re-ordering or re-wrapping them would change output. There are no user-defined macros in Ferra, so there is no macro *definition* body to format. |
| `unsafe` block contents | formatted like any other block | `unsafe` is an ordinary block in Ferra (SPEC §6); nothing special applies. Listed here only to say so explicitly. |
| Numeric literal spellings | byte-identical (`1_000`, `0x` forms if any, suffixes `5u64`, `2.0f32`) | A literal's spelling is the author's; normalizing it adds no readability and risks changing the value's type. |
| Identifier names | untouched | Renaming is not formatting. |
| Item order, statement order | untouched | Re-ordering is a refactoring, not formatting. |
| `ferra.toml` / `ferra.lock` | never touched by `ferra fmt` | They are TOML, not Ferra source; `ferra add` already owns the manifest's formatting (§2.4 of docs/design/V2.0.md). |

### 1.10 Idempotency — the formatter's core invariant

Formatting is **idempotent**: for every parseable file `F`,
`fmt(fmt(F)) == fmt(F)` byte-for-byte. Every rule above is
written so that a second run finds nothing left to change:
spacing rules are total (every token pair has a defined
spacing), blank-line rules collapse runs to a fixed point, and
the break rules are stable (a list broken once stays broken,
§1.5; a list that fits stays on one line). Idempotency is the
first property the test suite checks (§5.1), on every file in
`examples/` and `tests/`, because a non-idempotent formatter
fights the editor on every save.

### 1.11 Worked example

Input (deliberately messy, valid Ferra):

```rust
fn fib(n:i32)->i32{
    if n<=1{return n;}
    return fib(n-1)+fib(n-2);
}


fn main(){
    println!("{}",fib(10));
    let xs = vec![1,2,3,];
    let p = Point{x:1,y:2};
    match fib(3){ 2=>println!("two"), _=>println!("other"), }
}
```

Formatted output:

```rust
fn fib(n: i32) -> i32 {
    if n <= 1 {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}

fn main() {
    println!("{}", fib(10));
    let xs = vec![1, 2, 3];
    let p = Point { x: 1, y: 2 };
    match fib(3) {
        2 => println!("two"),
        _ => println!("other"),
    }
}
```

Notes: `n:i32` gains spaces (§1.4); the one-line `if` body is
expanded to a block (§1.3 — the formatter never keeps a
single-statement body on the header line, because `if c { stmt; }`
on one line hides the statement); the double blank line between
items collapses to one (§1.7); the trailing comma in the
single-line `vec![...]` is removed (§1.6); the struct literal
gains inner spaces (§1.4); match arms go one per line with
trailing commas (§1.6).

## 2. LSP scope for v2.0

### 2.1 What the server is

`ferra lsp` is a **stdio JSON-RPC server** speaking the Language
Server Protocol (LSP 3.17 subset). It reads `Content-Length`-
framed JSON-RPC messages on stdin and writes framed responses
and notifications on stdout. It has no network port, no
`--port` flag, and no HTTP transport in v2.0: editors launch it
as a subprocess (`ferra lsp`) and talk to it over pipes, which
is the standard LSP launch model and needs no new dependency.

### 2.2 In scope — the realistic subset

| Capability | Method | Behaviour |
|---|---|---|
| Lifecycle | `initialize` | Returns server capabilities (§2.4). The client sends `rootUri` / `workspaceFolders`; the server records the first workspace root for manifest discovery (§3.3). `initializationOptions` are accepted and ignored. |
| Lifecycle | `initialized` | Notification; no-op. |
| Document sync | `textDocument/didOpen` | Registers the document (URI + full text + version). Runs a check and publishes diagnostics. |
| Document sync | `textDocument/didChange` | Full-sync only: the client sends the whole new text. Replaces the stored text, re-runs the check, publishes diagnostics. |
| Document sync | `textDocument/didClose` | Drops the document. Publishes an empty diagnostics array for it (clearing the editor's markers). |
| Diagnostics | `textDocument/publishDiagnostics` (server → client) | Parse + type errors (and borrow-check errors, §3.3) for each open document, from the pipeline in §3.3. |
| Hover | `textDocument/hover` | Type and signature of the symbol under the cursor (§2.5). |
| Go to definition | `textDocument/definition` | Location of the definition of the symbol under the cursor (§2.5). |
| Completion | `textDocument/completion` | Snippet templates + visible symbols at the cursor (§2.6). |
| Lifecycle | `shutdown` | Returns `null`. The server stops accepting requests but stays alive until `exit`. |
| Lifecycle | `exit` | Notification; the server process exits with code 0 if `shutdown` was received, 1 otherwise (per the LSP specification). |

**Document-sync model: full sync, always.** The server
advertises `textDocumentSync: 1` (`Full`). Every `didChange`
carries the complete document text (`range` is absent). Full
sync is the right choice for v2.0 because Ferra files are
small (the whole compiler is ~33,500 lines of Ferra; a single
file is rarely over a few hundred lines), re-checking from
scratch on every keystroke is already fast (§3.3), and
incremental sync would require the server to apply text edits
itself — a second source of truth for document contents that
v2.0 does not need.

**Diagnostics: parse + type errors, as `publishDiagnostics`.**
On every open/change the server runs the same pipeline as
`ferra check` (§3.3) and publishes the resulting error, if
any, as a diagnostic on the file it belongs to. Severity is
always `Error` in v2.0; there are no warnings yet (the compiler
emits none). `source` is `"ferra"`. The diagnostic range is
the reported position: start `(line - 1, col - 1)`, end
`(line - 1, col)` in LSP's 0-based coordinates — a single
character wide. This is honest about what the compiler knows:
the type checker records an accurate line but usually column 1
(`src/typecheck.rs` header), so a wider range would be fake
precision. Widening ranges to the offending token/expression
is future work tied to §6.2 (AST spans).

**One diagnostic per file, at most.** The compiler pipeline is
fail-fast: `parse` returns the first `ParseError`, `check`
returns the first `TypeError`, the borrow checker the first
violation. The server publishes at most one diagnostic per
document per check. Fixing the first error reveals the next,
exactly like running `ferra check` repeatedly. Collecting
multiple errors per file needs the checker to accumulate
instead of returning early, which is a larger change to every
pass; it is explicitly deferred (§2.3).

**Hover: type + signature.** Hovering an identifier returns a
Markdown block with the symbol's signature and kind (§2.5):
for a function, its full signature (`fn double(x: i32) -> i32`)
plus `function` (and its package, when cross-package);
for a local variable, its inferred or annotated type
(`let x: i32` → `i32`); for a struct/enum/trait/const, its
declaration line. Hover returns `null` (no information) when
the cursor is not on a known symbol — it never guesses.

**Go-to-definition: jump to the definition.** For a reference
to a top-level item (function, struct, enum, trait, const,
method) or a local variable, the server returns the definition
location (file URI + line/col range). Cross-file definitions
work: a reference in `src/main.fer` to an item in `src/cli.fer`
or in a dependency package jumps to that file, using the
loader's item→file map (§6.3). Go-to-definition on a symbol
with no recorded definition (e.g. a builtin like `println!` or
a `std::` item, which have no Ferra source) returns `null`.

### 2.3 Explicitly NOT in scope, and why

| Capability | Why not in v2.0 |
|---|---|
| Find references (`textDocument/references`) | Needs the reverse of the definition map: every use site of a symbol. The symbol index built for hover/definition (§3.4) records definitions and can record references cheaply, but reference search across a workspace also needs cross-file indexing and a workspace-wide file scan, which the server does not do in v2.0. Deferred until the index records references. |
| Rename (`textDocument/rename`, `prepareRename`) | Rename is references + edits. Without references, there is no safe rename. Also, renaming across packages touches mangled names and `ferra.toml`-visible paths; it needs the reference index first. Deferred. |
| Formatting via LSP (`textDocument/formatting`, `rangeFormatting`, `onTypeFormatting`) | The formatter exists as `ferra fmt` (§1, §4). Exposing it over LSP is a thin wrapper — but a thin wrapper that must get the interaction right: format-on-save races with `didChange`, and a formatting edit that the client applies to stale text corrupts the buffer. v2.0 ships the CLI first and lets editors call it as an external formatter; the LSP endpoint is added once the server's document versioning is proven by the diagnostics path. |
| Workspace symbols (`workspace/symbol`) | Needs a workspace-wide index built by scanning every `.fer` file under the root. The v2.0 server only ever looks at open documents and their package graph. Deferred. |
| Document symbols / outline (`textDocument/documentSymbol`) | Small and useful, but it is a second consumer of the same symbol index; it ships with the index once hover/definition prove it, not in the first cut. |
| Code actions / quick fixes (`textDocument/codeAction`) | There is nothing to fix automatically yet: the compiler emits errors, not suggestions with edits. Quick fixes need a fix catalogue per error kind. Deferred. |
| Signature help (`textDocument/signatureHelp`) | Needs call-site argument tracking (which argument the cursor is in, the callee's parameter list). The hover machinery provides the signature; the call-site tracking does not exist yet. Deferred. |
| Semantic tokens / inlay hints | Both need per-token type information with spans. The AST has no spans (§6.2); without them these features would be approximate. Deferred until spans exist. |
| Incremental sync (`textDocumentSync: 2`) | Full sync is sufficient at Ferra file sizes (§2.2). Incremental sync saves nothing measurable and adds an edit-application layer. Deferred indefinitely unless profiling shows otherwise. |
| Multiple workspaces / workspace folders | The server records the first workspace root only. Multi-root workspaces are an editor edge case; a second root is ignored, not an error. |
| `workspace/didChangeWatchedFiles` | The server does not watch the filesystem. A dependency file edited on disk is re-read on the next check of an open document (the loader reads from disk every time, §3.3), so watched-file notifications add nothing in v2.0. |

Any other method the client sends (including the deferred ones
above) gets the standard JSON-RPC error `Method not found`
(code `-32601`), and any unknown notification is ignored.
The server never crashes on an unknown method: an editor that
probes for capabilities it does not have must get a clean error,
not a dead server.

### 2.4 Server capabilities (the `initialize` result)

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

`version` is the compiler version (`CARGO_PKG_VERSION`,
`ferra 2.1.0`). No other capabilities are advertised — the
client must not assume formatting, references, rename, or
anything else exists, because it does not.

### 2.5 Hover and definition — what is shown, exactly

The server builds a **symbol index** for the checked program
(§3.4). Each symbol records: name, kind (`function`,
`struct`, `enum`, `trait`, `const`, `method`, `local`,
`parameter`, `module`), definition location (file, line, col),
and a detail string. Hover renders the detail string as a
Markdown code block; definition returns the location.

Hover detail strings (exact formats):

| Symbol kind | Hover contents |
|---|---|
| Function | `fn name(param: Type, ...) -> Ret` (one line), then a second line `function` — plus ` — package 'text-utils'` when the item is from another package. No return type shown means `-> ()` is omitted (the signature is shown exactly as declared). Generic functions show their type parameters: `fn id<T>(x: T) -> T`. |
| Method | `fn Type::method(&self, ...) -> Ret` — the receiver type is part of the display, because method names are unique across `impl` blocks but the receiver is what the reader needs. |
| Struct / enum / trait | the declaration line as written, e.g. `struct Point { x: i32, y: i32 }` (fields on one line in the hover, however the source lays them out) or `trait Show { fn show(&self) -> String; }` (signatures joined with `; `). |
| Const | `const NAME: Type = <value>` — the value as written in source. |
| Local variable / parameter | `let name: Type` or `param name: Type` — the type is the annotation if present, else the checker's inferred type. A `mut` binding shows `let mut name: Type`. |
| Module (`mod foo;`) | `mod foo` — plus the resolved file path on a second line, e.g. `src/cli.fer`. |
| Builtin / `std::` item | No hover in v2.0 (`null`). Builtins have no Ferra source and no recorded signature in the index; inventing one from memory would drift from the compiler. A builtin signature table is future work (§8, Q3). |

Go-to-definition targets: the definition location of the same
symbols. For a local variable, the target is its `let` (or
parameter) site in the same function. For a method call, the
target is the `impl` method definition. For a qualified path
(`text_utils::double`), the target is the item in the dependency
package's file. For a trait method call, the target is the
`impl Trait for Type` method, resolved by receiver type — the
same resolution the type checker already performs.

### 2.6 Completion — snippets + visible symbols

Completion is in scope for v2.0, because it is the feature
users ask for first. It has two sources, in this priority
order:

1. **Snippet completions — always available.** A static table
   of code templates, triggered by typing the keyword prefix
   (e.g. `fn`, `struct`, `match`, `println`). Snippets need no
   analysis, so they work even in a file that does not parse.
   Each item has `kind: Snippet` (15), `insertTextFormat: 2`
   (Snippet), and tabstops the editor jumps through with Tab.
2. **Symbol completions — from the symbol index (§3.4).**
   Top-level items visible at the cursor: items from the
   current file, items from other files of the same package,
   and `pub` items from dependency packages (with the qualified
   path as the label, e.g. `text_utils::double`), plus locals
   and parameters of the enclosing function, recorded by the
   checker (§6.4). Symbol items have `kind` by symbol kind
   (`Function`, `Struct`, `Variable`, …), `detail` equal to the
   hover detail string (§2.5), and plain-text `insertText`
   (`insertTextFormat: 1`).

**Snippet templates (exact `insertText`, `$n` = tabstop,
`$0` = final cursor):**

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

Trigger characters are `.` and `:` (see §2.4): typing `.`
after an expression offers that receiver's methods, typing
`::` offers the package's `pub` items. **Method completion
after `.` is only offered when the receiver's type is known
from the last good check** — the index records the receiver
type of each method-call site, and completion looks up the
methods of that type. When the receiver type is unknown (file
does not check, or the expression is not a recorded call
site), no method items are offered at all: the server never
guesses a method list. Likewise, snippet items are only
offered at statement/item positions (start of a line, or after
`{` / `;`), never in the middle of an expression — offering a
`fn` snippet inside an expression would be noise.

**What completion does NOT do in v2.0:** no ranking or
sorting beyond the LSP default (snippets first, then symbols,
both alphabetical within their group); no `resolve`
(`completionItem/resolve` is not advertised — every item
carries its `detail` and `documentation` inline); no
signature help while filling in call arguments (deferred,
§2.3); no auto-import (accepting a cross-package item inserts
the qualified path, it does not add an `import`); no
completion inside string literals or comments.

**Word at cursor.** The server finds the identifier at the
requested position by scanning the document text at that line:
the maximal `[A-Za-z0-9_]` run containing the cursor, plus any
`::`-separated segments to its left on the same line (so a
cursor on `double` in `text_utils::double` resolves the
qualified path, not the bare name). If the cursor is on
whitespace, a string, a comment, or a number, hover and
definition return `null`. Position lookup is by (line, col) in
the *current* document text — the server always uses the latest
`didChange` text, never a stale check result.

## 3. Architecture

### 3.1 Layout — new modules, no new crates

```
src/
  lexer.rs      (extended: comment-preserving mode, §6.1)
  parser.rs     (extended: line fields on items, §6.2)
  ast.rs        (extended: line fields, §6.2)
  modules.rs    (extended: item→file map, §6.3)
  typecheck.rs  (extended: symbol recording, §6.4; error file field, §6.5)
  fmt.rs        (NEW: the formatter — token stream → formatted text)
  json.rs       (NEW: minimal JSON value, parser, serializer — std only)
  lsp.rs        (NEW: stdio JSON-RPC loop, document store, request handlers)
  analysis.rs   (NEW: the symbol index shared by hover and definition)
  main.rs       (extended: `fmt` and `lsp` subcommands, help text)
```

No new crate, no new dependency: `Cargo.toml` keeps empty
`[dependencies]`. The JSON layer (§3.2) and the LSP loop are
hand-written against `std::io` only. This is a deliberate
consequence of `.agents/AGENTS.md` §5, and it bounds the work:
a minimal JSON value type (~250 lines) is far cheaper than
vendoring a JSON library or breaking the no-crates rule.

The formatter is a library-style module (`fmt.rs`) with a pure
function interface so the CLI and the tests (and later the LSP
formatting endpoint) all call the same code:

```rust
// src/fmt.rs (interface sketch — the implementer owns the details)
pub struct FormatOptions { pub max_width: usize }  // default 100
pub fn format_source(src: &str, opts: &FormatOptions) -> Result<String, FormatError>;
pub enum FormatError { Lex(lexer::LexError), Parse(parser::ParseError) }
```

`format_source` returns `Err` without producing output when the
file does not lex or parse (§1.1). It never panics on any input:
a formatter that panics on odd-but-valid code destroys the
file it was asked to tidy.

### 3.2 JSON-RPC over stdio — hand-rolled, minimal, strict

The LSP transport is the standard LSP base protocol: each
message is `Content-Length: <n>\r\n\r\n` followed by `n` bytes
of UTF-8 JSON. The server reads headers case-insensitively,
requires `Content-Length`, and ignores `Content-Type` if
present. A message with a malformed header or invalid UTF-8 is
a protocol error: the server logs it to stderr and keeps
running (it never exits on bad input from the client).

`src/json.rs` provides exactly what the server needs and no
more:

- `Json` enum: `Null`, `Bool(bool)`, `Num(f64)` — note: LSP
  positions and versions are integers; they are parsed as
  `f64` and converted with a range check, which is sufficient
  for values that fit in a `u32` — `Str(String)`,
  `Arr(Vec<Json>)`, `Obj(Vec<(String, Json)>)` (insertion
  order preserved, because response field order is part of
  what editors log and diff).
- A recursive-descent parser for JSON objects/arrays/strings
  (with `\uXXXX` escapes, including surrogate pairs) and
  numbers. It rejects trailing garbage and duplicate keys
  (duplicate keys are a client bug; the server takes the first
  and logs a warning to stderr).
- A serializer that escapes strings per RFC 8259 and emits
  compact JSON (no pretty-printing — the wire format is not
  for humans).

The server never builds JSON by string concatenation. Every
response is built as a `Json` value and serialized once. This
is the rule that prevents the classic quoting bugs in
hand-rolled protocol code.

Request handling rules (per JSON-RPC 2.0 and LSP 3.17):

- A message with an `id` is a request: it always gets a
  response, with either `result` or `error` (`{ "code": int,
  "message": string }`). Error codes used: `-32700` (parse
  error), `-32600` (invalid request), `-32601` (method not
  found), `-32602` (invalid params, e.g. a hover request with
  no `textDocument` or no `position`), `-32603` (internal
  error — only when a handler panics, which must not happen;
  handlers return `Result` and the loop converts `Err` to
  `-32603` with the message).
- A message without an `id` is a notification: no response.
  Unknown notifications are ignored silently.
- Requests that arrive before `initialize` (other than
  `initialize` itself) get error `-32002` (`Server not
  initialized`), per LSP. `exit` before `initialize` exits
  with code 1.
- The server processes messages **one at a time, in order**,
  on a single thread. There is no concurrency in v2.0: one
  document check at a time, no background threads, no locking.
  A check is fast enough (§3.3) that serial handling never
  blocks the editor noticeably.

### 3.3 The check pipeline — shared with `ferra check`

The server reuses the compiler pipeline verbatim; it does not
reimplement lexing, parsing, or checking. For a document at
URI `U` with current text `T`:

1. **Find the context.** Walk up from `U`'s directory looking
   for `ferra.toml`, exactly like project-mode `ferra check`
   (`src/main.rs` manifest discovery). If a manifest is found,
   the document belongs to a project; otherwise it is a
   standalone file.
2. **Load.** Standalone: `parser::parse(T)` for the open file,
   then `modules::load_program` semantics for its `mod`
   declarations (reading sibling files from disk). Project:
   `resolve` + `load_project` for the whole package graph
   (dependencies included), with the open document's text
   substituted for its on-disk file — the editor's unsaved
   buffer is the truth, not the file on disk. Dependency files
   are always read from disk.
3. **Check.** Run `expand` (impl/trait expansion), then
   `typecheck::check`, then the borrow checker — the same
   sequence as `ferra check`. The first error stops the
   pipeline (§2.2).
4. **Publish.** If step 2 or 3 produced an error, map it to a
   diagnostic on the file it belongs to (§6.5) and publish it
   for that URI; publish an empty diagnostic array for every
   *other* open document (their previous markers are stale
   once the program re-checks). If there is no error, publish
   empty arrays for all open documents.
5. **Index.** On a successful check, rebuild the symbol index
   (§3.4) from the checked program and the open documents'
   current text. On a failed check, keep the previous index:
   hover and definition keep working on the last good state
   rather than going dark on every typo. The index is keyed by
   document version, so a hover request that arrives with a
   stale position (computed against older text) is answered
   from the matching index or returns `null` — never from a
   mismatched one.

**Performance budget.** A check must complete in well under
100 ms for a typical file, so typing never feels laggy. The
reference numbers: `ferra check` on the 1162-item test driver
takes 3.3 s, but that file is ~10× a normal source file, and
most of that time is the borrow checker over a huge program;
a single package of a few files checks in tens of milliseconds
(the Rust compiler itself checks the same driver in 1.5 s for
the whole program). The server does no caching in v2.0 — every
`didChange` re-runs the full pipeline from source. If profiling
shows a large project exceeding the budget, the fix is
incremental checking (a later version), not a cache bolted
onto v2.0.

**No codegen, ever.** The server never runs IR lowering or
codegen. Diagnostics stop at the borrow checker, exactly like
`ferra check`. A codegen-stage rejection (e.g. a struct literal
that typechecks but has no codegen) is therefore invisible to
the editor in v2.0; the user discovers it at build time. That
matches `ferra check`'s contract and is documented, not hidden.

### 3.4 The symbol index — `src/analysis.rs`

The index is the shared data structure behind hover and
definition. It is built from a successfully checked program
plus the loader's item→file map (§6.3):

```rust
// src/analysis.rs (interface sketch)
pub struct Symbol {
    pub name: String,            // bare name, e.g. "double"
    pub qualified: String,       // "text_utils::double" ("" in single-file mode)
    pub kind: SymbolKind,        // Function | Struct | Enum | Trait | Const | Method | Local | Param | Module
    pub file: PathBuf,           // defining file
    pub line: usize,             // 1-based
    pub col: usize,              // 1-based
    pub detail: String,          // hover text (§2.5)
}
pub struct Analysis {
    pub symbols: Vec<Symbol>,
    // definition lookup: (file, line, col of a reference) -> symbol index.
    // Filled by the checker recording identifier occurrences (§6.4).
    pub references: HashMap<(PathBuf, usize, usize), usize>,
}
pub fn build_analysis(prog: &Program, files: &HashMap<String, PathBuf>) -> Analysis;
```

Sources of symbols, in order:

1. **Top-level items**, from `Program::items` + the loader's
   item→file map: every `Fn`, `Struct`, `Enum`, `Trait`,
   `Const`, and every method inside an `Impl` (recorded after
   `expand`, so trait methods resolve to their `impl Trait for
   Type` site). Display names come from
   `Program::display_names` in project mode (§5.2 of docs/design/V2.0.md).
2. **Local bindings**, recorded by the type checker while it
   walks each function body (§6.4): every `let` / `let mut` /
   `let (a, b)` binding and every parameter, with its type
   (annotation or inferred) and its definition span, plus the
   span of each *use* of that binding (for go-to-definition
   from a use site). Recording uses is what makes definition
   work for locals; without it, only top-level items would
   resolve.
3. **Modules**, from `mod foo;` declarations: the loader knows
   the resolved file, so a symbol of kind `Module` points at
   it.

The index is rebuilt from scratch on every successful check.
It is not persisted to disk and not shared between server runs.
Its size is proportional to the program (one entry per item
plus one per local binding plus one per recorded use) — small
enough that rebuilding it per keystroke is unremarkable.

### 3.5 What the formatter reuses, and what it does not

The formatter reuses `lexer::lex` only indirectly: it calls
the new comment-preserving lex mode (§6.1) and the parser for
validation (§1.1). It does **not** reuse the parser's AST, the
type checker, or the module loader — formatting is per-file
and layout-only, so loading `mod` files or resolving packages
would be wasted work. In particular, `ferra fmt` formats each
file independently: a file's formatting never depends on
another file's contents. (Whether a file *belongs* to a package
is irrelevant to its layout.)

## 4. CLI surface

### 4.1 `ferra fmt`

```
ferra fmt [path ...] [--check] [--diff]
```

- **Paths.** Each path is a `.fer` file or a directory. A
  directory is formatted recursively: every `*.fer` file under
  it, skipping hidden directories (names starting with `.`)
  and any directory named `target` (build output never contains
  source). A path that is neither a `.fer` file nor a directory
  is an error (exit 2, §4.3). A `.fer` file that does not exist
  is an error, not silently skipped.
- **No paths.** `ferra fmt` with no path formats every `*.fer`
  file under the current directory, recursively, with the same
  skips. Rationale: the common case is "format my project",
  and the current directory is where the user is. In a package
  this formats `src/` (and any other `.fer` files the package
  owns); `target/` is skipped by the rule above. There is no
  `--manifest-path` / `-p` / `--workspace` on `fmt` in v2.0:
  formatting is a file operation, not a build operation, and
  project flags would only decide *which* files to format —
  which the path arguments already do.
- **`--check`.** Do not modify any file. For each file, print
  its path to stdout if formatting would change it (one path
  per line, in the order visited). Exit 0 if no file would
  change, 1 if any would. This is the CI mode:
  `ferra fmt --check` in CI fails the build on unformatted
  code, exactly like `cargo fmt --check`.
- **`--diff`.** Do not modify any file. Print a unified diff
  (like `diff -u`) of each file that would change, to stdout:
  `--- <path>` / `+++ <path>` headers, `@@ -l,c +l,c @@`
  hunks with 3 lines of context, `-`/`+` lines for the change.
  The diff format is stable and minimal — it is produced by
  the formatter's own line differ (std only), not by shelling
  out to `diff`, because the compiler spawns no external tools
  (SPEC §2). Exit 0 if no file would change, 1 if any would.
  `--check` and `--diff` may be combined: `--diff` implies the
  `--check` behaviour (no writes) and adds the diff output.
- **In place, by default.** Without `--check` / `--diff`, each
  file is rewritten in place with its formatted text. The file's
  permissions and ownership are preserved (the write truncates
  and rewrites the existing file; it does not replace it). A
  file that is already formatted is left untouched — its mtime
  does not change, so downstream tooling (e.g. `make`, editors
  watching for changes) does not see a spurious modification.
- **Ordering.** Files are visited in deterministic order:
  paths in argument order; within a directory, sorted by path.
  Output (the `--check` list, the `--diff` hunks) follows
  visit order, so repeated runs produce identical output.
- **`--stdin` is NOT in v2.0.** Editors that want to format an
  unsaved buffer can write it to a temp file and call
  `ferra fmt` on it, or wait for the LSP formatting endpoint
  (§2.3). A `--stdin` flag (read source on stdin, write
  formatted source on stdout, with an optional `--stdin-filepath`
  for error messages) is the obvious next addition and is
  listed in §8, Q4 — but it is not in the first cut, because
  the file-based flow covers CI and the command line, which is
  what v2.0 ships.

### 4.2 `ferra lsp`

```
ferra lsp
```

- Takes **no arguments and no flags** in v2.0. Any argument is
  an error: `error: 'ferra lsp' takes no arguments` (exit 2).
  (A future `--log <file>` for server diagnostics is plausible
  and listed in §8, Q5; the server currently logs protocol
  errors to stderr only.)
- Reads JSON-RPC on stdin, writes JSON-RPC on stdout, logs to
  stderr. Stdout is **exclusively** protocol traffic: the server
  never prints anything else to stdout, because any stray byte
  there corrupts the `Content-Length` framing the client is
  reading. This is a hard rule for the implementation, not a
  style preference.
- Exits on the `exit` notification (§2.2): code 0 after a
  `shutdown` request, 1 otherwise. EOF on stdin (client died)
  exits with code 1. The server never exits on a malformed
  message, an unknown method, or a handler error — it logs to
  stderr and continues.

### 4.3 Exit codes

| Situation | Exit code |
|---|---|
| `ferra fmt`: all files formatted (or already formatted) | 0 |
| `ferra fmt --check` / `--diff`: no file would change | 0 |
| `ferra fmt --check` / `--diff`: at least one file would change | 1 |
| `ferra fmt`: a file fails to lex or parse | 2 (file left untouched; error printed to stderr as `error: <message> at <file>:<line>:<col>`; other files are still formatted — one bad file does not abort the run, but the exit code records the failure) |
| `ferra fmt`: usage error (unknown flag, `--check` with no... — no: `--check` takes no value; unknown flag, a path that does not exist, a non-`.fer` file argument, `--diff` combined with nothing to format) | 2 |
| `ferra fmt`: an I/O error (unreadable file, unwritable file) | 2 (error to stderr; other files still attempted) |
| `ferra lsp`: normal exit after `shutdown` + `exit` | 0 |
| `ferra lsp`: `exit` without `shutdown`, or EOF on stdin | 1 |
| `ferra lsp`: usage error (any argument) | 2 |
| `ferra --help` / `--version` | 0 (unchanged) |

Exit code 2 is the compiler's existing usage-error code
(`src/main.rs` returns `ExitCode::from(2)` for bad flags), and
exit code 1 is its existing failure code. `fmt` follows the
same convention so scripts can treat Ferra subcommands
uniformly. Note the deliberate asymmetry: `--check` returning 1
means "files would change", which is a *successful check with a
negative result*, not an error — CI distinguishes it from 2
("something is wrong") exactly this way.

### 4.4 Help text

`ferra --help` gains two sections (following the existing
layout in `print_help`):

```
    ferra fmt [path ...] [--check] [--diff]
        Format .fer files in place (4-space indent, K&R braces,
        max 100 columns). A path is a .fer file or a directory
        (formatted recursively, skipping target/ and hidden
        directories); with no path, formats the current
        directory. --check lists files that would change and
        exits 1 if any would; --diff also prints the diff.
        Files that do not parse are left untouched.
    ferra lsp
        Run the language server on stdio (JSON-RPC). No
        arguments. Provides diagnostics, hover, and
        go-to-definition for editors.
```

## 5. Test plan

### 5.1 Formatter tests

**Idempotency tests (the gate).** A Rust test that runs
`format_source` over **every** `.fer` file in `examples/` and
`tests/` (including `tests/packages/` fixtures), formats each
one twice, and asserts `fmt(fmt(f)) == fmt(f)` byte-for-byte,
and asserts the *first* format of every file in the repo
already equals the file on disk (i.e. the repo is
self-formatted — `cargo test` fails if a checked-in file is
not in canonical form). This is the same discipline as
`cargo fmt --check` in CI, and it is what makes the formatter
trustworthy: the repo's own sources are the first corpus.

**Golden tests.** `tests/fmt/` holds pairs
`<name>.fer` (messy input) → `<name>.expected.fer` (exact
formatted output). One pair per rule area, at minimum:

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

Each golden test asserts exact byte equality with the
`.expected.fer` file. A golden file that the formatter cannot
yet produce is a failing test, not a TODO comment — the
implementer writes the expected output by hand from §1 and
makes the formatter match it.

**Error tests.** A file that does not parse (unterminated
string, unbalanced brace, bad token) is passed to
`format_source` and must return `Err` (never a partial
formatting, never a panic). The CLI test asserts exit code 2
and that the file on disk is byte-identical afterwards.

**CLI tests.** A Rust integration test (or a shell-driven test
in the existing e2e harness style) that runs the built `ferra`
binary on a temp directory: `ferra fmt` rewrites a messy file
in place and leaves an already-formatted file's mtime
unchanged; `ferra fmt --check` exits 0 on a formatted tree
and 1 on a messy one, printing exactly the changed paths;
`ferra fmt --diff` prints a unified diff with the expected
headers and hunks; `ferra fmt missing.fer` exits 2.

**Fuzz-ish check (cheap).** A test that formats every file in
`ferra-src-clean/` (the Ferra-written compiler sources — real,
large Ferra code, ~33,500 lines) twice and asserts idempotency.
It does not assert the output equals the input (those files
were not written to the §1 rules), only the fixed point. This
catches rule interactions that small golden files miss.

### 5.2 LSP tests

Tests drive the real server over stdio with scripted JSON-RPC.
No test double, no in-process harness: the test spawns
`target/debug/ferra lsp` (or the release binary), writes
framed messages to its stdin, reads framed responses from its
stdout, and asserts on the parsed JSON. A small test helper
(`tests/lsp_harness.rs`, std only) does the framing and offers
`send(msg)`, `expect_response(id)`, `expect_notification(method)`.

**Session script 1 — lifecycle.** `initialize` (with a
`rootUri` pointing at a temp project) → expect capabilities
exactly as §2.4. `initialized` → no response. `shutdown` →
`result: null`. `exit` → process exits 0. A second script:
`exit` without `shutdown` → process exits 1.

**Session script 2 — diagnostics, single file.** Create a
temp dir with `bad.fer` containing a type error (e.g.
`fn main() { let x: i32 = "s"; }`). `didOpen` the file →
expect one `publishDiagnostics` notification for that URI with
exactly one diagnostic, severity 1 (`Error`), source
`"ferra"`, and the message naming the type mismatch. Edit the
file via `didChange` (full text) to fix the error → expect an
empty diagnostics array for the URI. `didClose` → expect an
empty diagnostics array (markers cleared).

**Session script 3 — diagnostics, project.** Temp workspace
with a root package depending on a library package; the library
has a type error. `didOpen` the root `src/main.fer` → expect a
diagnostic published for the *library's* URI (the error's file,
§6.5), not for the open file. This is the test that proves
file attribution works in project mode.

**Session script 4 — hover.** Open a file with a function,
a struct, a local variable, and a cross-package call.
`hover` on the function name → expect the signature string
from §2.5. `hover` on the local's use site → expect its type.
`hover` on the qualified call (`text_utils::double`) → expect
the signature plus the package line. `hover` on whitespace →
expect `null`.

**Session script 5 — definition.** `definition` on a call to a
function defined in another file of the same package → expect
that file's URI and the definition line. `definition` on a
local variable's use → expect its `let` line in the same file.
`definition` on a cross-package qualified path → expect the
dependency file's URI and line. `definition` on `println!` →
expect `null`.

**Session script 6 — completion.** Open a file with a
function, a struct, and a local variable. Request
`completion` at the start of an empty line inside a function
after typing `fn` → expect a `fn` snippet item with
`insertTextFormat: 2` and tabstops. Request `completion` after
typing `println` → expect the `println!` snippet. Request
`completion` at an empty expression position → expect symbol
items from the index (the file's own functions, the struct
name, the local variable) with `detail` equal to their hover
strings. Request `completion` after `.` on a variable whose
type is known → expect that type's methods; after `.` on an
unknown receiver → expect no method items. Request
`completion` inside a string literal → expect no snippet
items. Snippet items must carry `kind: 15` and symbol items
the kind matching their symbol kind.

**Session script 7 — robustness.** Send an unknown method
(`textDocument/references`) → expect error `-32601`. Send a
request before `initialize` → expect `-32002`. Send a malformed
JSON frame → expect the server to stay alive and answer the
next well-formed request. Send `didChange` with a `range`
(incremental edit) → the server must reject it cleanly (full
sync only): respond to nothing (it is a notification) but log
to stderr; the document keeps its previous text. These are the
tests that prove the server is editor-proof.

**Timing assertion.** Session script 2 records the time from
sending `didChange` to receiving `publishDiagnostics` and
asserts it is under 500 ms on the test machine for a small
file. This is a smoke bound, not a benchmark — it catches a
pathological re-check (e.g. accidentally re-resolving the
whole workspace graph per keystroke), not a 10 ms regression.

### 5.3 Regression gates

After implementation, the existing gates still pass unchanged
(`.agents/AGENTS.md` §1): `cargo test`, `fib` = 55,
`wc` = 4 13 75, traits, floats, threads_spawn = 5050,
threads_mutex = 4000, channels. In addition:

- `cargo test` includes the new formatter + LSP tests (§5.1,
  §5.2) — the count grows from 274; the new number is recorded
  in `.agents/plan.md` when the work lands.
- `ferra fmt --check` passes on the whole repo (every
  checked-in `.fer` file is in canonical form). If formatting
  the repo's own files produces diffs, either the formatter is
  wrong or the files were never canonical — the implementer
  fixes the formatter, and separately (in a different commit,
  so the diff is reviewable) runs `ferra fmt` over the repo.
- The Ferra-written compiler still bootstraps (stage-2 vs
  stage-3 byte-identical) — this work touches only the Rust
  compiler, so the bootstrap is a no-change gate, not a
  re-verification of formatting.

## 6. Prerequisite changes to the existing compiler

These are small, named changes the implementer must make to the
current passes before or alongside §7. None of them changes
language semantics; all of them are additive (new fields, new
functions, new enum variants) so existing tests keep passing.

### 6.1 Lexer — comment-preserving mode

Add `pub fn lex_with_comments(src: &str) -> Result<Vec<Token>, LexError>`
alongside `lex()`, plus two token kinds:

```rust
// in TokenKind:
LineComment(String),   // text after `//`, without the `//`, without the newline
BlockComment(String),  // text between `/*` and `*/`, without the delimiters
```

`lex_with_comments` is `lex()` with the comment-skipping
branches replaced by branches that push these tokens (with the
comment's start `line`/`col`). `lex()` itself is unchanged and
keeps filtering comments out, so every existing pass is
unaffected. The formatter consumes the comment tokens (§1.8);
nothing else does. The `Str`/`Char` token spellings are still
the decoded values — the formatter reads the *original source
text* for literal spellings, using each token's `line`/`col`
to slice the source, so no lexer change is needed there.

### 6.2 AST — line numbers on every item

`FnItem` already has `line`/`col`. `StructItem`, `EnumItem`,
and `ConstItem` have none. Add `pub line: usize` (and `col`
where the parser already knows it) to all three, and fill them
in `parse_struct` / `parse_enum` / `parse_const`. Without this,
go-to-definition cannot point at a struct, enum, or const
definition (§2.5). This is a mechanical parser change; no
pass reads these fields until the analysis module does.

**Spans are NOT in v2.0.** Recording a start/end span for
every expression and statement (needed for accurate diagnostic
ranges and semantic tokens) is a large, invasive AST change —
every constructor gains two fields and every parser site fills
them. It is deferred (§8, Q6). The LSP's single-character
diagnostic ranges (§2.2) are the honest consequence.

### 6.3 Loader — item → file map

`modules::load_program` and `load_project` already know which
file each item came from (they read the files). Record it:
add `Program::item_files: HashMap<String, PathBuf>` (internal
name → defining file), filled at insertion time, alongside the
existing `display_names` map. In single-file mode the map has
one file for every item; in project mode it spans the package
graph. The analysis module (§3.4) and the diagnostic file
attribution (§6.5) both read this map. The `mod`-cycle and
duplicate-item errors already name files; this map adds the
same knowledge in structured form.

### 6.4 Type checker — record symbols and uses

While checking each function body, record into a per-check
`CheckInfo` (a new struct returned alongside the `()` of
`check`, or stored on the `Checker` and taken out after):

- every `let` / `let mut` / `let (a, b)` binding: name, type
  (annotation or inferred), definition line/col;
- every parameter: name, type, definition line/col;
- every *use* of a local binding (identifier expression that
  resolves to a local): the use's line/col and which binding
  it resolves to;
- every *use* of a top-level item (call, path, type reference):
  the use's line/col and the item's internal name;
- every method call (`recv.method(...)`): the receiver
  expression's line/col and the receiver's resolved type, so
  completion after `.` (§2.6) can offer that type's methods.
  If the receiver type is unknown, nothing is recorded for
  that call site and completion offers no methods there.

The checker already walks every expression and resolves every
name; recording these is bookkeeping at the sites that already
exist, not a new traversal. `build_analysis` (§3.4) turns the
recorded uses into the `references` map that hover and
definition query. If a use cannot be resolved (error path),
it is simply not recorded — the check fails anyway and the
server keeps the previous index (§3.3, step 5).

### 6.5 Errors — which file they belong to

`LexError`, `ParseError`, and `TypeError` carry `line`/`col`
but no file. Add `pub file: Option<PathBuf>` to all three
(`None` means "not yet attributed"). Fill it where the file is
known:

- The lexer/parser run per file in the loader, so the loader
  sets `file` when it calls them (or the CLI does for the root
  file).
- The type checker runs on the merged program; it sets `file`
  from the item→file map (§6.3) for the function/item it is
  currently checking (the checker knows which item it is in).
  Errors that cannot be attributed to an item (e.g. a
  duplicate-item error spanning two files) keep `file: None`,
  and the LSP attributes them to the root file of the program.

The borrow checker's errors need the same treatment: the
implementer must grep `borrowck.rs` for its error type and
confirm it carries (or can carry) a file + line/col; if its
errors are currently plain `String`s, give them the same
`{ message, file, line, col }` shape. The `Display` impls keep
printing `error: <message> at <file>:<line>:<col>` (or without
a file when `None`), so CLI output is unchanged.

## 7. Implementation order

1. **Lexer + AST prerequisites (§6.1, §6.2).** Comment tokens,
   item line numbers. No behaviour change; `cargo test` green.
2. **Formatter core (§1, §3.1, §3.5).** `src/fmt.rs`: token
   walk, indent/spacing/blank-line rules, breaking (§1.5),
   trailing commas (§1.6), comment preservation (§1.8).
   Golden tests first (§5.1 table), then idempotency over
   `examples/` + `tests/`.
3. **`ferra fmt` CLI (§4.1, §4.3).** Path handling, `--check`,
   `--diff` (own line differ), exit codes, help text.
   Self-format the repo's `.fer` files in a separate commit.
4. **Loader + checker prerequisites (§6.3, §6.4, §6.5).**
   Item→file map, symbol/use recording, error file field.
   No behaviour change; `cargo test` green.
5. **JSON layer (§3.2).** `src/json.rs` with unit tests
   (round-trip, escapes, malformed input rejection).
6. **Analysis (§3.4).** `src/analysis.rs`, built from a checked
   program + recorded uses. Unit tests on small programs:
   hover strings (§2.5 table), definition locations.
7. **LSP server (§2, §3.2, §3.3, §4.2).** `src/lsp.rs`: stdio
   loop, document store, the nine messages in §2.2, the check
   pipeline. Scripted session tests (§5.2).
8. **Docs + gates.** Update docs/SPEC.md (§1 non-goals: LSP and
   formatter are no longer future work), README.md (add `ferra
   fmt` / `ferra lsp` to the command list), `.agents/plan.md`
   (verified state, new test count), `docs/INDEX.md` (this
   file). Re-run all gates (§5.3). Commit locally; do not push
   (push is Dat's call, `.agents/AGENTS.md` §4).

## 8. Open questions for the implementer, in priority order

1. **Q1 — Breaking long expressions.** §1.5 leaves long binary
   expressions and long conditions unbroken. Is that acceptable
   to ship, or does the first version need at least one
   expression-breaking rule (e.g. break after `&&`/`||` in a
   condition)? Decide with a concrete example from the repo:
   find the longest line in `examples/` + `tests/` after the
   formatter runs; if it is a binary expression over 100
   columns, that is the case for adding the rule. Do not add
   expression breaking speculatively — measure first.
2. **Q2 — Completion after `.` on an unknown receiver.**
   §2.6 offers method items only when the receiver type is
   known. Should the server fall back to offering every
   method of every type in scope when the type is unknown, so
   the user at least gets something? Recommendation: no —
   a wrong method list is worse than none, and it trains
   users to distrust completion. Revisit when the checker
   records receiver types at every `.` site (spans, §8 Q6),
   not before.
3. **Q3 — Builtin hover.** `println!`, `format!`, `std::fs::*`,
   `std::thread::*`, `std::sync::mpsc::*` have no Ferra source,
   so §2.5 returns `null` for them. Is a hand-written builtin
   signature table (in `src/prelude.rs`, next to the existing
   prelude) worth adding in v2.0 so hovering `println!` shows
   its signature? It is small and self-contained; the risk is
   drift (the table must be updated when a builtin changes).
   Decide: table with a test that asserts every builtin in the
   table exists in the prelude, or `null` until a later version.
4. **Q4 — `ferra fmt --stdin`.** Editors format unsaved buffers
   most easily via stdin/stdout. Should v2.0 add
   `ferra fmt --stdin [--stdin-filepath <path>]` (read source,
   write formatted source, exit codes as §4.3)? It is ~30 lines
   on top of `format_source`. If it is added, the LSP
   formatting endpoint (§2.3) should use the same code path.
5. **Q5 — LSP logging.** The server logs protocol errors to
   stderr, which most editors discard. Should `ferra lsp`
   accept `--log <file>` so a user can debug a misbehaving
   editor integration? Cheap to add, but it is a flag on a
   command §4.2 defines as flag-less. Decide when the first
   real editor integration is tested.
6. **Q6 — AST spans.** §6.2 defers full spans. The diagnostic
   ranges (§2.2) and the absence of semantic tokens (§2.3)
   both trace back to this. When spans are eventually added,
   every parser constructor changes — is it better to do spans
   as part of this work (bigger diff, better LSP) or as its
   own version (smaller, safer v2.0)? The recommendation in
   this doc is its own version: v2.0 ships with point ranges,
   and spans get a design doc of their own once hover and
   definition have proven the index.
7. **Q7 — `ferra fmt` on the Ferra-written compiler sources.**
   §5.1 formats `ferra-src-clean/` only as an idempotency
   check, not as a canonical-form assertion. Should the
   Ferra-written compiler's sources also be kept canonical
   (i.e. `ferra fmt --check` over `ferra-src-clean/` in CI)?
   That would reformat ~33,500 lines of Ferra written before
   the formatter existed, and would churn the bootstrap
   sources. Recommendation: no — idempotency only, until the
   bootstrap is re-verified after a formatting pass.
8. **Q8 — Formatting `ferra.toml`.** `ferra fmt` explicitly
   does not touch manifests (§1.9). Should there be a
   `ferra fmt --manifest` (or a `ferra fmt` that also
   normalizes `ferra.toml` when run in a project)? The manifest
   parser is strict and positional; re-emitting it would drop
   comments. Recommendation: no — manifests stay hand-edited,
   `ferra add` stays the only tool that writes them.
