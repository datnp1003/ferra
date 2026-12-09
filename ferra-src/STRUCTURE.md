# Ferra in Ferra — Canonical Structure

> Design only. No compiler code is written here, and no code in
> `src/` (the Rust compiler) is changed by this document.
>
> **Scope:** the FINAL clean rebuild of the full Ferra v1.0 compiler
> in Ferra itself (`ferra-src/`), following the most standard /
> canonical compiler structure — not a rushed minimal port.
> **Sources read:** `SPEC.md` (v1.0), `PLAN.md`, `README.md`,
> `src/*.rs` (`ast`, `lexer`, `parser`, `typecheck`, `borrowck`,
> `ir`, `codegen`, `elf`, `modules`, `expand`, `main`).
> **Out of scope for this document:** the bootstrap sequence itself
> (which compiler builds which, staging, verification) — that is
> `BOOTSTRAP.md`, written separately. Where this document depends on
> a Ferra feature whose v1.0 support is uncertain, it is flagged
> **`needs gap-fill`** in §4; those flags are assumptions to check
> against `BOOTSTRAP.md` later. Nothing in §4 was verified by running
> tests.
>
> **Status of this design:** target structure. It is deliberately
> *not* a 1:1 transliteration of the Rust files: the Rust code grew
> phase by phase (PLAN.md Phases 0–8) and carries the scars of that
> growth (two codegen backends, lowering that re-derives types, error
> types that differ per stage, `col: 1` almost everywhere). The
> rebuild keeps the proven pipeline and semantics, but fixes the
> structure once, before any Ferra code is written.

## 0. Ground rules inherited from Ferra v1.0

These rules constrain the layout below. They are not style choices;
violating any of them makes the rebuild uncompilable under v1.0.

1. **One file = one module; `mod foo;` loads `foo.fer` from the
   same directory as the file that declares it** (SPEC §8,
   `src/modules.rs`). A `mod` name is a single identifier — there
   is no `mod lexer::token;`, no `mod lexer/token;`, no inline
   module body, and no directory module. A file in a subdirectory
   can only be reached if the file that declares it lives in that
   same subdirectory. See §1.1 for what this forces on the layout.
2. **All modules merge into one flat namespace.** Item names must
   be unique across the whole program, across all files. There is
   no `lexer::Token` path qualification in user code. Module
   boundaries are therefore a *file-organisation* device, not a
   namespacing device. Every top-level name in `ferra-src/` must be
   globally unique; the naming convention in §1.3 exists for this.
3. **`pub` is load-bearing.** A non-`pub` item is visible only
   inside its own module (its own file). Every type or function
   used by another file **must** be declared `pub`. Anything not
   listed as an export in §1 is private to its file by default.
4. **No methods on user-defined types.** `impl` works in v1.0 only
   on `i32` / `bool` / `String` / `Vec<i32|bool|String>` /
   `Box<i32|bool>` (SPEC §6, `src/expand.rs`). `impl` on a struct
   or enum is a compile error. The compiler's own types (`Token`,
   `Ty`, `IrInstr`, …) therefore have **no methods**; all behaviour
   is free functions, named `<Type>_<verb>` (e.g.
   `ty_to_string`, `ir_print_instr`). This is a convention, not a
   limitation to work around per type.
5. **No generic structs, no traits with behaviour.** Generic
   *free functions* monomorphize per call site (SPEC §6); generic
   structs parse but cannot be used as a type, and `trait`
   declarations parse but have no effect. The design therefore uses
   **concrete, monomorphic types** everywhere (e.g. `StrMap`,
   `StrSet`, not `Map<String, T>`). See §4, G2.
6. **The compiler never panics on user input.** Every stage
   returns `Result<…, CompileError>` (or the stage-specific
   equivalent in §2.7) and the driver prints exactly one located
   error and exits non-zero. `panic!` inside the compiler source
   is reserved for internal invariants that indicate a compiler
   bug, never for a malformed input program. (A compiler `panic!`
   would exit 101, colliding with a compiled program's runtime
   panic — see §5, B9.)
7. **First error wins; no error recovery.** Like the Rust compiler,
   the rebuild stops at the first stage that reports an error and
   prints that one error. Multi-error reporting is explicitly out
   of scope for the rebuild.
8. **Target is fixed:** Linux x86-64, ELF64, System V ABI, one
   `PT_LOAD` segment, `_start` calls `main`, exit code = `main`'s
   return value, runtime panic exits 101 (SPEC §9). Nothing in the
   structure is target-parameterised; a second target would be a
   new backend, not a flag.

## 1. Module layout under `ferra-src/`

### 1.1 The directory problem, decided up front

A standard compiler is usually laid out as a tree
(`lexer/`, `parser/`, `typecheck/`, …). Ferra v1.0's `mod` system
cannot load such a tree from a single root file: `main.fer` at
`ferra-src/main.fer` declaring `mod lexer;` loads
`ferra-src/lexer.fer`, not `ferra-src/lexer/lexer.fer`, and a
`lexer.fer` shim cannot forward into `lexer/` either, because its
own `mod token;` would resolve to `ferra-src/token.fer`.

**Decision.** The *canonical* layout is the tree in §1.2. The
*buildable under v1.0* layout is that same tree **flattened**:
every file lives directly in `ferra-src/`, named
`<stage>_<module>.fer` (e.g. `lexer/token.fer` →
`lexer_token.fer`, `codegen/x86.fer` → `codegen_x86.fer`).
`main.fer` declares one `mod <flat-name>;` per file. The tree in
§1.2 is the layout to restore the moment directory modules land
(see §4, G10 — **`needs gap-fill`** if the rebuild wants real
subdirectories; until then the flat names are the real files and
the tree is documentation). No build step, concatenation script,
or code generator is needed for the flat layout: it is what the
v1.0 loader already accepts. Do not invent a custom loader.

Each subdirectory in §1.2 therefore denotes a *stage*, and each
file in it denotes one *module*. A module is one Ferra file, one
responsibility, with the exports listed in its row of §1.4.

### 1.2 Tree

```
ferra-src/
  main.fer                  # entry point only: mod decls + fn main
  driver.fer                # CLI parsing, pipeline orchestration, exit codes
  common/
    span.fer                # Span, SourceId — position of every node
    diag.fer                # CompileError, Diagnostic, rendering, exit codes
    collections.fer         # concrete maps/sets (no generics): StrMap, StrSet, ...
    strbuf.fer              # StrBuf — string building (format/mangle/dump)
  lexer/
    token.fer               # TokenKind, Token
    lexer.fer               # lex(): source text -> Vec<Token>
  ast/
    ast.fer                 # Program, Item, FnItem, Type, Stmt, Expr, Pattern, ...
    print.fer               # --dump-ast pretty-printer (AST -> String)
  parser/
    parser.fer              # Parser: Vec<Token> -> Program
  expand/
    expand.fer              # impl/trait desugaring (AST -> AST, before typecheck)
  modules/
    loader.fer              # load_program(): root file -> merged Program
  types/
    ty.fer                  # Ty, IntTy, FloatTy; is_copy, subst, type_to_string, mangle
    typecheck.fer           # Checker, ProgramInfo, check_with_info()
    exhaust.fer             # match exhaustiveness (missing-case computation)
  borrowck/
    liveness.fer            # per-function use analysis: last-use of every borrow holder
    borrowck.fer            # Loan/Place model, check(): (Program, ProgramInfo) -> ()
  ir/
    ir.fer                  # IrTy, IrInstr, IrFn, IrProgram, StrLit; --dump-ir printer
    lower.fer               # lower(): (Program, ProgramInfo) -> IrProgram (+ generics)
    opt.fer                 # optimise(): IrProgram -> IrProgram (const folding, v1.0)
  codegen/
    x86.fer                 # Encoder: registers, REX/ModR/M, fixups, instruction encoders
    elf.fer                 # ElfWriter: ELF64 header + PT_LOAD + file image (Vec<u8>)
    runtime.fer             # runtime helpers emitted as machine code (ferra_* helpers)
    codegen.fer             # emit(): IrProgram -> Vec<u8> (drives x86 + elf + runtime)
  tests/                    # .fer test programs + expected outputs (see §5)
    unit/                   # one small program per module behaviour
    fixtures/               # fib, fizzbuzz, wc, ownership/type error cases (copied
                            #   from tests/ + examples/ in the Rust repo, not moved)
```

File count: 1 entry + 1 driver + 4 common + 2 lexer + 2 ast +
1 parser + 1 expand + 1 loader + 3 types + 2 borrowck + 3 ir +
4 codegen = **25 Ferra source files**.

### 1.3 Naming conventions (forced by the flat namespace, §0 rule 2)

- **Types** are short and stage-prefixed where a clash is
  possible: `Token`, `TokenKind`, `Span`, `CompileError`, `Ty`,
  `ProgramInfo`, `IrInstr`, `IrProgram`, `Loan`, `Place`.
  A name that already exists in another stage gets the stage
  prefix instead of being renamed silently: the lexer's
  `Token` vs the IR's `Temp` never clash, but `Program`
  (AST, `ast.fer`) vs `IrProgram` (IR, `ir.fer`) are kept
  distinct on purpose — never have both a `Program` and a
  `ProgramInfo`-style near-duplicate without the prefix.
- **Functions** are `<noun>_<verb>` or `<stage>_<verb>`:
  `lex`, `parse_tokens`, `typecheck_program`,
  `borrowck_check`, `ir_lower`, `ir_optimise`, `codegen_emit`,
  `elf_write`, `loader_load_program`, `expand_program`,
  `diag_render`, `span_new`. The Rust names are kept wherever
  they already follow this shape (`lex`, `expand_program`,
  `load_program`, `check_with_info`, `lower`, `emit`) so the
  mapping in §3 stays mechanical.
- **Generated internal names** keep the Rust scheme exactly:
  method desugaring produces `__method_<mangled-type>_<name>`
  (`ast::method_fn_name`); generic instantiation produces
  `__mono_<name>_<mangled-type>` (`type_mangle`). These names
  must never collide with user identifiers (they start with
  `__`, which user code can also write — the typechecker must
  keep rejecting a user `fn` whose name collides with a
  generated one, as the Rust compiler does implicitly by
  inserting into the same function table).
- **Constants** for the target are `UPPER_SNAKE` in
  `codegen/x86.fer` and `codegen/elf.fer` (`BASE = 0x400000`,
  `TEXT_OFF = 0x80`, register numbers, condition codes),
  mirroring `src/elf.rs`.

### 1.4 Every file: purpose, exports, consumes

`pub` marks an item usable from another file (§0 rule 3).
Private helpers are not listed; each file may have as many as it
needs, but nothing outside the file may depend on them.

| File | Purpose | Exports (`pub`) | Consumes |
|---|---|---|---|
| `main.fer` | Entry point only. Declares every `mod …;`, then `fn main() -> i32` that calls `driver::run(std::env::args())` and returns its exit code. Contains no pipeline logic, no flag parsing, no file I/O. | `fn main() -> i32` | `driver.fer` (`driver_run`) |
| `driver.fer` | CLI + orchestration. Parses `args: Vec<String>` into `Command` + `Flags`; implements the stage pipeline in order (§2.1); maps every stage error to `diag_render` + exit code; writes the output binary and sets it executable; implements `run` (build + execute, forwarding stdout/stderr/exit code). Owns `--help` / `--version` text. | `pub struct Command` (`Build`, `Run`, `Check`, `Help`, `Version`); `pub struct Flags` (`emit_asm: bool` — see §3.3, removed; `dump_ast`, `dump_ir`, `dump_tokens`, `output: Option<String>`); `pub fn driver_run(args: Vec<String>) -> i32`; `pub fn driver_help() -> String` | `common/diag.fer`, `modules/loader.fer`, `expand/expand.fer`, `types/typecheck.fer`, `borrowck/borrowck.fer`, `ir/lower.fer`, `ir/opt.fer`, `codegen/codegen.fer`, `ast/print.fer`, `ir/ir.fer` |
| `common/span.fer` | The position type every later stage uses. A span identifies a source file, a line, and a column, so an error can always name all three. This is a deliberate fix of the Rust AST, which stores a line on most nodes, a column only on `FnItem`, and no file at all (errors get the file from the driver, columns are usually 1). | `pub struct Span { file: String, line: i32, col: i32 }`; `pub struct Spanned` — not a type; instead every AST/IR node carries a `span: Span` field (see `ast/ast.fer`); `pub fn span_new(file: String, line: i32, col: i32) -> Span`; `pub fn span_unknown(file: String) -> Span` (for compiler-synthesised nodes, e.g. desugared methods) | — (nothing; this is the bottom of the dependency graph) |
| `common/diag.fer` | The one error/diagnostic type for the whole compiler, and its rendering. Replaces the Rust per-stage error types (`LexError`, `ParseError`, `TypeError`, `BorrowError`, `ExpandError`, plus bare `String` from `modules`/`ir`/`elf`) with a single type, so the driver has one error path. | `pub struct CompileError { message: String, span: Span, stage: String }`; `pub enum DiagKind` — not needed; one struct suffices; `pub fn diag_new(message: String, span: Span, stage: String) -> CompileError`; `pub fn diag_render(e: CompileError) -> String` — renders exactly `error: <message> at <file>:<line>:<col>`; `pub fn diag_at(message: String, file: String, line: i32, col: i32, stage: String) -> CompileError` | `common/span.fer` (`Span`) |
| `common/collections.fer` | Concrete (monomorphic) maps and sets. The Rust compiler uses `HashMap`/`HashSet` in `typecheck`, `borrowck`, `ir`, `elf`, and `modules` for symbol tables, signatures, `var_types`, label fixups, string interning, and the loaded-file set. Ferra v1.0 has no `HashMap`/`HashSet` and no generic structs (§0 rule 5), so this file provides one concrete type per key/value shape the compiler actually needs, each backed by a `Vec` of pairs (linear scan; the compiler's tables are small — hundreds of entries, not millions — so linear scan is acceptable and keeps this file trivially correct). Sorted-vec + binary search is a later optimisation, not a v1 rebuild requirement. | `pub struct StrMap` (key `String`, value `String`); `pub struct StrSet` (set of `String`); `pub struct IntMap` (key `i32`, value `i32`); `pub fn strmap_new() -> StrMap`; `pub fn strmap_get(m: StrMap, key: String) -> Option<String>`; `pub fn strmap_put(m: StrMap, key: String, value: String) -> StrMap`; `pub fn strmap_has(m: StrMap, key: String) -> bool`; `pub fn strset_add(s: StrSet, key: String) -> StrSet`; `pub fn strset_has(s: StrSet, key: String) -> bool` — plus the same `get`/`put`/`has` triple for every further concrete map the later stages need, each added here and nowhere else (no ad-hoc `Vec<(String, …)>` scans scattered through other files) | `String`, `Vec<T>`, `Option<T>` (builtins) |
| `common/strbuf.fer` | String building. Ferra v1.0 has no `format!`, no `push_str`, no `String +=` (see §4, G7). Every place the Rust compiler formats a string — error messages, `type_to_string`, `type_mangle`, `--dump-ast` / `--dump-ir` output, assembly/dump text — goes through this one builder so the gap-fill (or a workaround) lives in exactly one file. | `pub struct StrBuf { parts: Vec<String> }`; `pub fn strbuf_new() -> StrBuf`; `pub fn strbuf_push(b: StrBuf, s: String) -> StrBuf`; `pub fn strbuf_push_int(b: StrBuf, n: i32) -> StrBuf`; `pub fn strbuf_to_string(b: StrBuf) -> String` | `String`, `Vec<String>` |
| `lexer/token.fer` | The token vocabulary. One enum for every token kind, one struct for a token with its position. This file has no logic; it is the contract between lexer and parser (§2.2). | `pub enum TokenKind` — `Ident(String)`, `Int(String)`, `Float(String)`, `Str(String)`, `Char(char)`, one variant per keyword (`KwFn`, `KwLet`, `KwMut`, `KwConst`, `KwStruct`, `KwEnum`, `KwIf`, `KwElse`, `KwMatch`, `KwLoop`, `KwWhile`, `KwFor`, `KwIn`, `KwBreak`, `KwContinue`, `KwReturn`, `KwTrue`, `KwFalse`, `KwAs`, `KwUnsafe`, `KwPub`, `KwMod`, `KwImpl`, `KwTrait`), one variant per symbol/operator (`Plus`, `Minus`, `Star`, `Slash`, `Percent`, `Eq`, `PlusEq`, `MinusEq`, `StarEq`, `SlashEq`, `PercentEq`, `EqEq`, `NotEq`, `Lt`, `LtEq`, `Gt`, `GtEq`, `AndAnd`, `OrOr`, `Not`, `Amp`, `Pipe`, `Caret`, `Shl`, `Shr`, `Arrow`, `FatArrow`, `Dot`, `DotDot`, `Comma`, `Colon`, `ColonColon`, `Semi`, `LParen`, `RParen`, `LBrace`, `RBrace`, `LBracket`, `RBracket`, `Question`, `Eof`); `pub struct Token { kind: TokenKind, span: Span }` | `common/span.fer` (`Span`) |
| `lexer/lexer.fer` | The lexer. Scans source text into tokens, tracking line/column on every token. Keywords, identifiers, numbers (including suffixes: `5u64`, `2.0f32` are one token), strings (escapes `\n \t \r \\ \" \0`, unterminated-string error), chars, `//` and `/* … */` comments, two-character operators first (`==`, `+=`, `&&`, `->`, `=>`, `::`, `..`, `<<`, `>>`, …). No other stage reads source text. | `pub fn lex(src: String, file: String) -> Result<Vec<Token>, CompileError>` | `lexer/token.fer` (`Token`, `TokenKind`), `common/span.fer`, `common/diag.fer` |
| `ast/ast.fer` | The AST. Every node type of the language, each carrying a `Span`. This is the largest data-definition file and the only place AST shapes live. It also owns the two pure helpers the Rust compiler puts in `ast.rs`: rendering a type and mangling a type for generated names (moved here from `types/ty.fer` only if they need no resolved type — see the row for `types/ty.fer`; the split is: syntactic rendering here, resolved-type rendering there). | `pub struct Program { items: Vec<Item>, visibility: Vec<ItemVis> }` — `visibility` is a `Vec`, not a `HashMap`, because there is no `HashMap` in Ferra (§4, G4); lookup is a linear scan in `loader.fer`/`typecheck.fer`; `pub struct ItemVis { module: String, public: bool }`; `pub enum Item` (`Fn(FnItem)`, `Struct(StructItem)`, `Enum(EnumItem)`, `Const(ConstItem)`, `Mod { name: String, span: Span }`, `Impl { target: Type, trait_name: Option<String>, methods: Vec<FnItem>, span: Span }`, `Trait { name: String, methods: Vec<TraitMethod>, span: Span }`); `pub struct FnItem { name: String, type_params: Vec<String>, params: Vec<Param>, ret: Option<Type>, body: Vec<Stmt>, span: Span }`; `pub struct Param { name: String, ty: Type }`; `pub struct StructItem { name: String, type_params: Vec<String>, fields: Vec<(String, Type)> }` — see §4, G1/G18: a `Vec` of tuples as a struct field is itself a gap-fill question; if tuples in codegen stay unsupported, fields become two parallel `Vec`s (`field_names: Vec<String>`, `field_types: Vec<Type>`); `pub struct EnumItem`, `pub struct EnumVariant { name: String, fields: Vec<Type> }`, `pub struct ConstItem { name: String, ty: Option<Type>, value: Expr }`; `pub enum Type` (`Unit`, `Named(String, Vec<Type>)`, `Ref { mutable: bool, inner: Type }`, `Array { inner: Type, size: Option<i32> }`, `Slice(Type)`, `Tuple(Vec<Type>)`); `pub enum Stmt` (`Let { name, mutable, ty: Option<Type>, value: Option<Expr>, span }`, `Return(Option<Expr>, Span)`, `Break`, `Continue`, `Expr(Expr, bool, Span)`, `Assign { target: Expr, op: AssignOp, value: Expr, span }`); `pub enum AssignOp` (`Assign`, `AddAssign`, `SubAssign`, `MulAssign`, `DivAssign`, `ModAssign`); `pub enum Expr` (`Int(String)`, `Float(String)`, `Str(String)`, `Char(char)`, `Bool(bool)`, `Ident(String)`, `Binary { op: BinOp, left: Expr, right: Expr }`, `Unary { op: UnOp, expr: Expr }`, `Call { callee: Expr, args: Vec<Expr> }`, `Index { base: Expr, index: Expr }`, `Struct { name: String, fields: Vec<(String, Expr)> }`, `Field { base: Expr, name: String }`, `If { cond: Expr, then_branch: Vec<Stmt>, else_branch: Option<Expr> }`, `Block(Vec<Stmt>)`, `Loop(Vec<Stmt>)`, `While { cond: Expr, body: Vec<Stmt> }`, `For { var: String, iter: Expr, body: Vec<Stmt> }`, `Match { scrutinee: Expr, arms: Vec<MatchArm> }`, `Array(Vec<Expr>)`, `Tuple(Vec<Expr>)`, `Cast { expr: Expr, ty: Type }`, `Try(Expr)`, `Range { start: Expr, end: Expr, inclusive: bool }`); `pub struct MatchArm { pattern: Pattern, body: Expr }`; `pub enum Pattern` (`Wildcard`, `Ident(String)`, `Int(String)`, `Bool(bool)`, `Tuple(Vec<Pattern>)`, `EnumVariant { name: String, args: Vec<Pattern> }`); `pub enum BinOp` (`Add`, `Sub`, `Mul`, `Div`, `Mod`, `Eq`, `NotEq`, `Lt`, `LtEq`, `Gt`, `GtEq`, `And`, `Or`, `BitAnd`, `BitOr`, `BitXor`, `Shl`, `Shr`); `pub enum UnOp` (`Neg`, `Not`, `Deref`, `Ref`, `RefMut`); `pub fn ast_type_to_string(t: Type) -> String`; `pub fn ast_type_mangle(t: Type) -> String`; `pub fn ast_method_fn_name(target: Type, method: String) -> String` | `lexer/token.fer` (only conceptually — the AST does not import tokens), `common/span.fer` |
| `ast/print.fer` | `--dump-ast` output. A pure pretty-printer: `Program -> String`. Used by `driver.fer` for `--dump-ast` and by parser tests. It must print spans (file:line:col) so a dumped AST is debuggable; the Rust `--dump-ast` prints `{prog:#?}` (Rust `Debug`), which has no Ferra equivalent — this file replaces it with a hand-written printer, it does not transliterate `Debug`. | `pub fn ast_print(prog: Program) -> String`; `pub fn ast_print_item(item: Item) -> String`; `pub fn ast_print_expr(e: Expr) -> String` | `ast/ast.fer`, `common/strbuf.fer` |
| `parser/parser.fer` | The parser. Recursive descent over `Vec<Token>`, precedence-climbing for binary expressions, exactly as in `src/parser.rs`. Parses items (`fn`/`struct`/`enum`/`const`/`mod`/`impl`/`trait`, with `pub`), types (including `&T`, `&mut T`, `[T]`, `[T; N]`, tuples, generics), statements, and all expression forms in `ast/ast.fer`. Every node it builds carries the `Span` of its first token. It never reads a file and never lexes: it consumes tokens only. | `pub fn parse_tokens(tokens: Vec<Token>, file: String) -> Result<Program, CompileError>`; `pub fn parse_source(src: String, file: String) -> Result<Program, CompileError>` — convenience wrapper that calls `lex` then `parse_tokens`, used by `loader.fer` (one file at a time) and by tests | `lexer/token.fer`, `lexer/lexer.fer`, `ast/ast.fer`, `common/span.fer`, `common/diag.fer` |
| `expand/expand.fer` | Desugaring, run on the parsed program before typechecking, idempotent. (1) Inherent `impl` blocks on supported types become free functions named `__method_<mangled-type>_<name>` taking the receiver as first parameter; every method call `x.m(args)` is rewritten to `__method_…(x, args)`; method names must be unique across all `impl` blocks (a duplicate is a `CompileError`). (2) `impl Trait for Type` is rejected. (3) `trait` declarations are dropped (no effect in v1.0). (4) `impl` on structs/enums/unsupported types is rejected. This is `src/expand.rs` unchanged in behaviour, moved earlier in the pipeline so no later stage ever sees `Item::Impl` or `Item::Trait`. | `pub fn expand_program(prog: Program) -> Result<Program, CompileError>` | `ast/ast.fer`, `common/diag.fer` |
| `modules/loader.fer` | The module loader. `load_program(root)` reads the root file, lexes + parses it (via `parser::parse_source`), merges its items into one flat `Program`, then recursively loads every `mod foo;` from the same directory as the declaring file, each file at most once, and reports a circular chain naming the files. Records `Program.visibility` (`module`, `pub`) per item. A missing module file is an error naming the path looked for. The loader is the *only* stage that touches the filesystem for input (plus the driver, for the output binary). | `pub fn loader_load_program(root: String) -> Result<Program, CompileError>` | `parser/parser.fer`, `ast/ast.fer`, `common/diag.fer`; `std::fs::read_to_string` (builtin) |
| `types/ty.fer` | The *resolved* type system. `Ty` is distinct from the AST's syntactic `Type`: `Ty` is what the checker computes (integer widths resolved, `Option`/`Result` recognised, `Range`/`Never`/`Error` as internal types). This file owns type vocabulary and pure predicates, and nothing else — no scopes, no checking. | `pub enum IntTy` (`I8`, `I16`, `I32`, `I64`, `U8`, `U16`, `U32`, `U64`, `Isize`, `Usize`); `pub enum FloatTy` (`F32`, `F64`); `pub enum Ty` (`Int(IntTy)`, `Float(FloatTy)`, `Bool`, `Char`, `Unit`, `Str`, `String`, `Array(Ty, Option<i32>)`, `Slice(Ty)`, `Vec(Ty)`, `Box(Ty)`, `Ref { mutable: bool, inner: Ty }`, `Tuple(Vec<Ty>)`, `Named(String, Vec<Ty>)`, `Range(Ty)`, `Never`, `Error`); `pub fn ty_is_copy(t: Ty) -> bool`; `pub fn ty_to_string(t: Ty) -> String`; `pub fn ty_contains_ref(t: Ty) -> bool`; `pub fn ty_strip_refs(t: Ty) -> Ty`; `pub fn ty_subst(t: Ty, subst: Vec<(String, Ty)>) -> Ty` (generic substitution; the substitution is a `Vec` of pairs, not a map — see `common/collections.fer`) | `ast/ast.fer` (only to resolve `Type` → `Ty`; the resolver itself lives in `typecheck.fer`), `common/strbuf.fer` |
| `types/typecheck.fer` | The type checker. Symbol tables with scopes, function signatures, struct/enum definitions, `let` inference (default `i32`), no implicit int/float conversion, explicit `as`, `Option`/`Result` constructors, `println!`/`vec!`/string macros, `?` compatibility (enclosing function must return a compatible `Result`/`Option`; `?` in a `()` function is a located error), `main` must return `()` or `i32`, no struct holding `&`, visibility enforcement (`pub` vs same-module), generic-function definition checking (body may only use operations valid for every type parameter; every type parameter inferable from a parameter type — no turbofish). Emits `ProgramInfo` for the borrow checker and IR lowering (§2.6). Exhaustiveness itself is delegated to `types/exhaust.fer`. | `pub struct FnSigInfo { params: Vec<(String, Ty)>, ret: Ty }`; `pub struct ProgramInfo { fns: Vec<(String, FnSigInfo)>, structs: Vec<(String, Vec<(String, Ty)>)>, enums: Vec<(String, Vec<(String, Vec<Ty>)>)>, consts: Vec<(String, Ty)>, var_types: Vec<(String, String, i32, Ty)> }` — all `Vec`s of pairs/triples, not `HashMap`s (see §4, G4; `var_types` key is `(function, name, scope depth)`); `pub fn typecheck_check(prog: Program) -> Result<(), CompileError>`; `pub fn typecheck_check_with_info(prog: Program) -> Result<ProgramInfo, CompileError>` | `ast/ast.fer`, `types/ty.fer`, `types/exhaust.fer`, `common/collections.fer`, `common/diag.fer` |
| `types/exhaust.fer` | Match exhaustiveness. Pure function over a scrutinee `Ty`, the enum definitions from `ProgramInfo`, and the arm patterns: returns the list of missing cases (variant names, `None`, `true`/`false`, or `_` for integers) or nothing when exhaustive. Rules (SPEC §6): every variant of an enum, both booleans, or a `_` arm; an `i32` (or any other) match always requires `_`; a variant counts as covered only if its pattern arguments are all irrefutable (binding, `_`, `()`); a literal payload such as `Some(0)` does not cover `Some`. | `pub fn exhaust_missing(scrutinee: Ty, arms: Vec<MatchArm>, enums: Vec<(String, Vec<(String, Vec<Ty>)>)>) -> Vec<String>`; `pub fn exhaust_check(scrutinee: Ty, arms: Vec<MatchArm>, enums: Vec<(String, Vec<(String, Vec<Ty>)>)>, span: Span) -> Result<(), CompileError>` | `ast/ast.fer`, `types/ty.fer`, `common/diag.fer` |
| `borrowck/liveness.fer` | Use analysis. For one function at a time, computes the last use of every variable holding a borrow, at statement granularity: a use inside an `if`/`match` branch is attributed to the enclosing statement; a use inside a loop body is live until the end of the loop. A borrow whose holder is never used ends immediately after its creation statement. This is the first half of `src/borrowck.rs`, split out so the checking half can be read and tested without the analysis half. | `pub struct UseInfo { var: String, last_stmt: i32 }` (per function, one entry per borrow holder; the concrete representation is a `Vec<UseInfo>`); `pub fn liveness_compute(body: Vec<Stmt>) -> Vec<UseInfo>` | `ast/ast.fer` |
| `borrowck/borrowck.fer` | The borrow checker. Runs after typechecking, on the AST, using `ProgramInfo` — it never re-derives types. Model (SPEC §5, simplified v1): one owner; assignment/argument-passing/return move except `Copy` types (integers, floats, `bool`, `char`, `&T`, tuples/arrays of `Copy`; `&mut T` is *not* `Copy`); `&T` many may coexist, `&mut T` exactly one and exclusive; a borrow must not outlive its owner (returning a reference to a local is an error; returning a reference to a parameter is allowed); moving out of borrowed content (`*r`, `a[i]`) is an error; moving a field out of an owned struct is approximated as moving the whole struct; deref assignment through `&mut` is allowed and does not move; reborrowing through `&mut` freezes the original; a reference returned by a call is assumed to borrow from the call's reference-typed arguments. Places are `(root variable, path of field/index/deref steps)`; two borrows conflict when their paths overlap (array indices are not distinguished; different struct fields do not conflict). Catches use-after-move, dangling references, double mutable borrow, `&mut` while `&` is live. Returns `()` on success — it produces no data for later stages (§2.6). | `pub struct Loan { place: Place, mutable: bool, span: Span }`; `pub struct Place { root: String, steps: Vec<PlaceStep> }`; `pub enum PlaceStep` (`Field(String)`, `Index`, `Deref`); `pub fn borrowck_check(prog: Program, info: ProgramInfo) -> Result<(), CompileError>` | `ast/ast.fer`, `types/ty.fer`, `types/typecheck.fer` (`ProgramInfo`), `borrowck/liveness.fer`, `common/diag.fer` |
| `ir/ir.fer` | The IR vocabulary + printer. A simple 3-address IR, close to Rust's MIR in spirit but deliberately small: every value lives in a 64-bit temp (a stack slot in codegen), control flow is explicit jumps and labels. The IR has no types on instructions themselves — lowering decides, from the typechecked AST, which variant to emit. Also owns the string-literal table. | `pub type Temp` — Ferra has no type aliases; `Temp` is `i32` by convention, documented here and used as `i32` everywhere (temp numbers are small non-negative integers); `pub type LabelId` — likewise `i32`; `pub enum IrTy` (`Int`, `Bool`, `Str`, `String`, `Ptr(IrTy)`, `Box(IrTy)`, `Array(IrTy, i32)`, `Vec(IrTy)`, `Slice(IrTy)`, `Unit`, `Option(IrTy)`, `Result(IrTy, IrTy)`); `pub enum IrBinOp` (`Add`, `Sub`, `Mul`, `Div`, `Mod`, `Eq`, `Ne`, `Lt`, `Le`, `Gt`, `Ge`, `BitAnd`, `BitOr`, `BitXor`, `Shl`, `Shr`, `StrEq`, `StrNe`); `pub enum IrUnOp` (negation, boolean not, … — mirror `src/ir.rs`); `pub enum DropKind` (`String`, `Box`, `Vec`, `Slice`, `Enum`, `VecStr`); `pub enum PrintKind` (`Int`, `Bool`, `Str`); `pub enum IrInstr` — the full list in §2.8 (`Const`, `StrConst`, `Copy`, `Bin`, `Un`, `Load`, `Store`, `AddrOf`, `StrFrom`, `BoxNew`, `IndexAddr`, `StrLen`, `VecNew`, `VecPush`, `VecLen`, `VecData`, `VecIndexAddr`, `SliceNew`, `SliceLen`, `SliceData`, `SliceIndexAddr`, `EnumNew`, `EnumTag`, `EnumPayload`, `StrIndex`, `SliceOfArray`, `Drop`, `Call`, `Print`, `PrintLit`, `PrintNewline`, `Jump`, `JumpIf`, `JumpIfNot`, `Label`, `Return`, `Exit`); `pub struct StrLit { label: String, bytes: Vec<i32> }` — bytes are `i32` 0–255, see §4, G6; `pub struct IrFn { name: String, params: Vec<(String, IrTy)>, param_temps: Vec<i32>, ret: IrTy, instrs: Vec<IrInstr>, ntemps: i32 }`; `pub struct IrProgram { fns: Vec<IrFn>, strings: Vec<StrLit> }`; `pub fn ir_print(prog: IrProgram) -> String` (`--dump-ir`); `pub fn ir_str_len(prog: IrProgram, label: String) -> Option<i32>` | `common/strbuf.fer` |
| `ir/lower.fer` | AST → IR lowering. Walks the checked AST function by function, allocates temps, emits drops on scope exit / reassignment / statement values, lowers builtins (`println!`/`print!`/`panic!`, `String::from`, `Vec::new`/`vec![…]`/`push`, `std::env::args()`, `std::fs::read_to_string`), `?` (early return of the `Err`/`None` box), exhaustive `match` on `Option`/`Result`/integers/bools, `for` over ranges/`Vec`/slices/arrays, and generic-function instantiation: each call site of a generic `fn` produces one concrete monomorphized copy (`__mono_<name>_<mangled-type>`), exactly as `src/ir.rs::lower_generic_call` does. **Change from Rust:** lowering takes `ProgramInfo` as an input (§2.7) and uses its signatures and struct/enum definitions instead of re-deriving them from the AST — the Rust `lower()` rebuilds `sigs`/`generic_fns` itself, duplicating typechecker's work. Rejected here with a clear error (never a miscompile): floats, tuples, struct/enum values, `Vec<Vec<_>>`, `&mut` slices, open-ended/inclusive ranges, `&mut v[i]`, equality on `Option`/`Result` — the same list as the Rust compiler. | `pub fn ir_lower(prog: Program, info: ProgramInfo) -> Result<IrProgram, CompileError>` | `ast/ast.fer`, `types/ty.fer`, `types/typecheck.fer` (`ProgramInfo`), `ir/ir.fer`, `expand/expand.fer` (re-run idempotently, as the Rust `lower()` does), `common/diag.fer` |
| `ir/opt.fer` | IR optimisation. One pass, `IrProgram -> IrProgram`, run between lowering and codegen. v1.0 scope is exactly the Rust behaviour: constant folding of integer literals (`1 + 2 * 3` folds to `7`); division/modulo by zero is never folded, so the runtime panic still fires. Dead-code elimination and register allocation are explicitly *not* in v1.0 (PLAN.md Phase 8) and are not added here; this file is where they would go later, as further `IrProgram -> IrProgram` passes, without touching lowering or codegen. | `pub fn ir_optimise(prog: IrProgram) -> IrProgram` | `ir/ir.fer` |
| `codegen/x86.fer` | The machine-code encoder. The only file that knows x86-64 opcode bytes. Registers as small integers (`RAX = 0` …), REX prefixes, ModR/M and SIB encoding, immediates, RIP-relative addressing, `rel32` fixups for calls/jumps/RIP-relative references (recorded, then patched once the final layout is known — the `Fixup { pos, target }` / `Target` (`Code(String)`, `Data(String)`, `Label(i32, i32)`, `Local(String)`) model from `src/elf.rs`). It encodes exactly the instruction set the compiler emits — it is deliberately *not* a general assembler. | `pub struct Encoder { code: Vec<i32>, fixups: Vec<Fixup>, syms: Vec<(String, i32)>, labels: Vec<((i32, i32), i32)>, locals: Vec<(String, i32)> }` — byte buffers are `Vec<i32>` (0–255), see §4, G6; `pub struct Fixup { pos: i32, target: FixupTarget }`; `pub enum FixupTarget` (`Code(String)`, `Data(String)`, `Label(i32, i32)`, `Local(String)`); `pub fn x86_new() -> Encoder`; `pub fn x86_emit_mov(...)`, `x86_emit_add`, `x86_emit_call_sym`, `x86_emit_jump`, … — one function per emitted instruction form, mirroring the `Emitter` methods in `src/elf.rs`; `pub fn x86_patch_fixups(e: Encoder) -> Result<Encoder, CompileError>` | `common/diag.fer` |
| `codegen/elf.fer` | The ELF writer. Takes finished `.text` bytes and `.rodata` bytes and returns a complete ELF64 file image: ELF header (64 bytes) + one program header (56 bytes), `R+X`, entry `_start`, base `0x400000`, `.text` at offset `0x80`, one `PT_LOAD` segment holding `.text` then `.rodata`. No `.bss` (the number-printing helper keeps its scratch buffer on the stack; `ferra_argc`/`ferra_argv` live in the writable segment). This file knows nothing about instructions — only the file format. | `pub fn elf_write(text: Vec<i32>, rodata: Vec<i32>, entry_offset: i32) -> Result<Vec<i32>, CompileError>`; `pub fn elf_base() -> i32` (`0x400000` — kept as a function, not a bare literal at use sites) | `common/diag.fer` |
| `codegen/runtime.fer` | The runtime helpers, emitted as machine code. Every `ferra_*` helper the compiled program links against, written with the `x86.fer` encoder (not as assembly text, not as Ferra source): `ferra_write_i64`, `ferra_write_bool`, `ferra_write_str`, `ferra_str_eq`, `ferra_panic_divzero` / `ferra_panic_index` / `ferra_panic_oom`, `ferra_string_from`, `ferra_box_new`, `ferra_drop_string` / `ferra_drop_box` / `ferra_drop_vec` / `ferra_drop_slice` / `ferra_drop_vec_string`, `ferra_vec_new` / `ferra_vec_push`, `ferra_slice_new` / `ferra_slice_of_array`, `ferra_enum_new`, `ferra_args` (`std::env::args()`), `ferra_read_to_string` (`std::fs::read_to_string`), and the allocator `ferra_alloc` / `ferra_free` / `ferra_realloc` (page-rounded `mmap`/`munmap`, mapped size stored 8 bytes before the returned pointer — no libc, no `malloc`). Heap layouts are fixed here and in `ir/ir.fer` together: `String` = length-prefixed heap buffer (length quad immediately before the bytes, so length is `*(ptr - 8)`); `Box<T>` = pointer to one 8-byte slot; `Vec<T>` = heap header `[len:8][cap:8]` + one 8-byte slot per element; slice `&[T]` = heap box `[data_ptr:8][len:8]`; `Option`/`Result` = heap box `[tag:8][payload:8]` (`None` tag 0 / `Some` tag 1; `Ok` tag 0 / `Err` tag 1). | `pub fn runtime_emit(e: Encoder) -> Encoder` — emits every helper into the encoder and registers their symbols; `pub fn runtime_helper(name: String) -> String` — the canonical helper name for a `DropKind`/`PrintKind` (the `match` that today lives inline in `codegen.rs`/`elf.rs`) | `codegen/x86.fer`, `ir/ir.fer` (`DropKind`, `PrintKind`) |
| `codegen/codegen.fer` | The backend driver. The single entry point from IR to bytes: emits `_start` (saves `argc`/`argv`, calls `main`, exits with its return value via syscall 60), emits every `IrFn` (one stack slot per temp, System V ABI: arguments in `rdi, rsi, rdx, rcx, r8, r9`, rest on the stack, return in `rax`; all integers 64-bit slots; signed comparisons), emits the runtime helpers (via `runtime.fer`), lays out `.rodata` (length-prefixed strings, `ferra_argc`/`ferra_argv`), patches fixups, and hands `.text` + `.rodata` to `elf.fer`. This is the *only* backend in the rebuild (§3.3). | `pub fn codegen_emit(prog: IrProgram) -> Result<Vec<i32>, CompileError>` | `ir/ir.fer`, `codegen/x86.fer`, `codegen/elf.fer`, `codegen/runtime.fer`, `common/diag.fer` |

## 2. Interfaces between stages

The pipeline, in order (the driver in `driver.fer` executes exactly
this sequence; a stage never calls a later stage, and never
re-enters an earlier one except for the two idempotent re-runs
noted below):

```
source file(s) --loader--> Program --expand--> Program
  --typecheck--> (Program, ProgramInfo) --borrowck--> Program
  --lower--> IrProgram --opt--> IrProgram
  --codegen--> Vec<i32> (ELF file image) --driver--> executable file
```

`--dump-ast` prints after parsing (before expansion, so the dump
shows what the user wrote); `--dump-ir` prints after lowering +
optimisation; `--dump-tokens` (new, §5) prints after lexing.
`ferra check` stops after borrowchecking (or after lowering if
`--dump-ir` is given).

### 2.1 Driver orchestration

`driver_run(args)` parses the command line, then runs the stages
in the order above, returning the process exit code (`0` success,
`1` compile error, `2` usage error). On the first stage error it
prints `diag_render(error)` to stderr and returns `1` without
running any later stage. The driver is the only stage that knows
about files on disk (input path, output path, `--output`), process
exit codes, and running the built program. No other file imports
anything OS-shaped except `loader.fer` (input reading) and the
builtins it uses.

### 2.2 Lexer → parser: `Vec<Token>`

The lexer returns a `Vec<Token>` where `Token { kind: TokenKind,
span: Span }` and the last element is always `TokenKind::Eof`.
`TokenKind` carries the literal text for identifiers, integers
(including suffixes, e.g. `"5u64"`), floats, strings (already
unescaped), and chars — the parser never re-scans source text.
Positions are line/column at the *start* of the token, 1-based,
per file. The lexer is total over its input except for the errors
it reports as `CompileError` with stage `"lex"`: unterminated
string/char/block comment, invalid escape, unexpected character.
Whitespace and comments produce no tokens. This is exactly the
Rust `lex(src) -> Result<Vec<Token>, LexError>`, with `LexError`
folded into `CompileError` (§2.7) and the file name added to the
span (the Rust lexer takes only `src: &str` and the driver adds
the file later — the rebuild passes the file in, so a token's span
is self-contained).

### 2.3 Loader → parser, parser → rest: `Program` (AST)

The loader calls `parse_source` once per file and merges the
results into a single `Program { items: Vec<Item>, visibility:
Vec<ItemVis> }`. The merged program is the *only* AST any later
stage sees: there is no per-file AST after loading, and item
names must be unique across the whole merged program. `Item::Mod`
never survives loading (the loader consumes it); `Item::Impl`
and `Item::Trait` never survive expansion (§2.4). Every AST node
carries a `Span` (`file`, `line`, `col`) — the rebuild's fix for
the Rust AST, where most nodes carry only a line, only `FnItem`
carries a column, and the file is supplied by the caller. The
parser is a pure function of tokens: same tokens, same AST. It
reports `CompileError` with stage `"parse"` (e.g. `expected ';'
at main.fer:3:12`).

### 2.4 Parser → typechecker, via expansion: `Program`

`expand_program` takes the merged `Program` and returns a new
`Program` with no `Impl`/`Trait` items and no method-call
expressions: inherent `impl` methods have become free functions
(`__method_<mangled-type>_<name>`, receiver first), method calls
have been rewritten to plain calls, trait declarations have been
dropped, and trait impls / struct-enum impls have been rejected
with a located `CompileError` (stage `"expand"`). Expansion is
idempotent — running it twice is a no-op — so `typecheck.fer`
and `ir/lower.fer` may re-run it defensively, as the Rust passes
do. The typechecker therefore never sees `impl`/`trait`, and
neither does the borrow checker or IR lowering.

### 2.5 Typechecker → borrow checker: `(Program, ProgramInfo)`

The typechecker consumes the expanded `Program` and returns
`ProgramInfo` alongside it (the `check_with_info` shape from
`src/typecheck.rs`): function signatures (`fns`), struct field
lists (`structs`), enum variant lists (`enums`), constant types
(`consts`), and the resolved type of every variable declaration
(`var_types`, keyed by `(function, name, scope depth)` — the
scope depth mirrors the checker's own discipline: parameters at
depth 1, each block one level deeper). The borrow checker takes
`(Program, ProgramInfo)` and returns `()` — it is a pure check
that produces no data. It never re-derives a type: anything it
needs about a variable's type comes from `ProgramInfo.var_types`,
and Copy-vs-Move classification comes from `ty_is_copy`. If
typechecking fails, borrow checking never runs. The typechecker
also enforces visibility (`pub`), exhaustiveness (via
`exhaust.fer`), `?` compatibility, and the `main` return-type
rule, so the borrow checker can assume all of those hold.

### 2.6 Borrow checker → IR lowering: `Program` (+ `ProgramInfo`)

Borrow checking passes the `Program` through unchanged; lowering
consumes the *same* `Program` together with the *same*
`ProgramInfo` the borrow checker used. This is a deliberate
change from the Rust compiler, where `ir::lower(prog)` takes only
the `Program` and rebuilds function signatures and the generic
function table from the AST itself. In the rebuild, lowering
looks signatures, struct/enum layouts, and variable types up in
`ProgramInfo` and never re-resolves an AST `Type` on its own —
one source of truth for "what is the type of this thing", owned
by the typechecker. Lowering still needs the AST itself (bodies,
statements, expressions) and still performs generic
monomorphization per call site (one concrete `IrFn` per
instantiation), because monomorphization is a lowering concern,
not a checking concern: the checker validates a generic body once
(generically), lowering stamps out the concrete copies.

### 2.7 The shared error type: `CompileError`

One type for all stages (`common/diag.fer`):

```
CompileError { message: String, span: Span, stage: String }
Span         { file: String, line: i32, col: i32 }
```

Rendered by `diag_render` as exactly:

```
error: <message> at <file>:<line>:<col>
```

`stage` (`"lex"`, `"parse"`, `"expand"`, `"typecheck"`,
`"borrowck"`, `"lower"`, `"codegen"`, `"load"`, `"driver"`) is
recorded for debugging and for tests, but is *not* printed in the
v1.0 rendering — the printed form is unchanged from the Rust
compiler so existing tests and user expectations keep passing.
Errors carry file/line/column because every `Span` carries all
three from the token that produced it (§2.2, §2.3); the two known
Rust gaps are closed by construction: (a) type/borrow errors no
longer report column 1 — the AST now has per-expression spans;
(b) codegen-stage rejections (floats, struct literals, …) no
longer print `error: codegen: <message>` with no location —
lowering reports them as `CompileError` with the offending
expression's span. A stage that has no meaningful span (e.g. the
loader failing to find a module file, the ELF writer failing on
an internal limit) uses the span of the `mod` item / the program
root, never a bare string with no location. `Result<T,
CompileError>` is the return type of every fallible stage
function; `Result` payloads are `String` on the error side (see
§4, G8 for the constraint this imposes on the value side).

### 2.8 IR → codegen: `IrProgram`

`IrProgram { fns: Vec<IrFn>, strings: Vec<StrLit> }`, where
`IrFn { name, params: Vec<(String, IrTy)>, param_temps: Vec<i32>,
ret: IrTy, instrs: Vec<IrInstr>, ntemps: i32 }` and `StrLit {
label: String, bytes: Vec<i32> }` (bytes 0–255, §4 G6). `IrInstr`
is the complete instruction list from `src/ir.rs` (see the
`ir/ir.fer` row in §1.4): `Const`, `StrConst`, `Copy`, `Bin`,
`Un`, `Load`, `Store`, `AddrOf`, `StrFrom`, `BoxNew`,
`IndexAddr`, `StrLen`, `VecNew`, `VecPush`, `VecLen`, `VecData`,
`VecIndexAddr`, `SliceNew`, `SliceLen`, `SliceData`,
`SliceIndexAddr`, `EnumNew`, `EnumTag`, `EnumPayload`, `StrIndex`,
`SliceOfArray`, `Drop { src, kind: DropKind }`, `Call { dest:
Option<i32>, name: String, args: Vec<i32> }`, `Print { kind,
src, stderr }`, `PrintLit { label, stderr }`, `PrintNewline {
stderr }`, `Jump`, `JumpIf`, `JumpIfNot`, `Label`, `Return {
src: Option<i32> }`, `Exit { code: i32 }`. Temps are mutable
slots, not SSA names; a `let` allocates a fresh temp and an
assignment writes back into the variable's temp. Control flow is
explicit jumps and per-function labels. The optimiser
(`ir/opt.fer`) consumes and produces `IrProgram`, so codegen
never knows whether optimisation ran. Codegen consumes only
`IrProgram`: it never sees the AST, never sees `ProgramInfo`,
and never re-derives a type — the lowering pass has already
decided which instruction variant to emit (e.g. `PrintKind::Int`
vs `PrintKind::Str`).

### 2.9 Codegen → ELF writer → driver: `Vec<i32>` (file image)

`codegen_emit(IrProgram) -> Result<Vec<i32>, CompileError>`
returns the *complete* ELF64 file image as bytes (each `i32`
0–255), not assembly text and not a partially-linked object.
`elf_write` takes finished `.text` + `.rodata` byte vectors and
returns the same kind of vector with headers prepended. The
driver writes those bytes to the output path and marks the file
executable (see §4, G5 — writing a file and setting its mode are
not v1.0 stdlib operations). The image layout is fixed: ELF
header (64 bytes) + one program header (56 bytes), base
`0x400000`, `.text` at file offset `0x80`, one `PT_LOAD`
(`R+W+X`) holding `.text` then `.rodata`, entry `_start`. There
is no separate link step and no external tool involved at any
point in the rebuild.

## 3. How the Rust implementation maps to this layout

### 3.1 File-by-file mapping

| Rust file (lines) | Ferra file(s) | Split / merge / change |
|---|---|---|
| `src/main.rs` (911) | `main.fer` + `driver.fer` | **Split.** `main.fer` is only `mod` declarations + `fn main`; everything else (flag parsing, `parse_and_check`, `build_program`, `run_tool`, temp-file handling, SIGPIPE reset) moves to `driver.fer`. The SIGPIPE reset and `ETXTBSY` spawn retry are Rust-runtime concerns with no Ferra equivalent and are dropped. `run_tool` (`as`/`ld` subprocesses) disappears with the asm backend (§3.3). |
| `src/lexer.rs` (486) | `lexer/token.fer` + `lexer/lexer.fer` | **Split.** Token vocabulary (`TokenKind`, `Token`) into `token.fer`; scanning into `lexer.fer`. Behaviour unchanged, except the lexer now takes the file name so spans are self-contained (§2.2). Rust `#[cfg(test)]` lexer tests become `.fer` tests (§5). |
| `src/ast.rs` (347) | `ast/ast.fer` | **Kept, extended.** Same node types; every node gains a `Span` (the Rust AST has line-only nodes). `type_to_string` / `type_mangle` / `method_fn_name` stay here for the *syntactic* `Type`; the resolved-`Ty` versions live in `types/ty.fer`. |
| `src/parser.rs` (1837) | `parser/parser.fer` | **Kept as one file.** Recursive descent + precedence climbing, unchanged in structure. The two Rust test-only items at the end of the file (`parse_hello_and_fib` fixture fns, `impl i32` test helpers) are deleted; their coverage moves to `.fer` tests. |
| `src/expand.rs` (462) | `expand/expand.fer` | **Kept.** Behaviour unchanged, including idempotence. |
| `src/modules.rs` (272) | `modules/loader.fer` | **Kept.** Behaviour unchanged (flat merge, load-once, cycle error naming files, relative-to-declaring-file resolution). Error type changes from bare `String` to `CompileError` (§2.7). |
| `src/typecheck.rs` (3438) | `types/ty.fer` + `types/typecheck.fer` + `types/exhaust.fer` | **Split three ways.** `Ty`/`IntTy`/`FloatTy` + pure predicates (`is_copy`, `contains_ref`, `strip_refs`, `subst_ty`, `Display` for `Ty`) → `ty.fer`. The `Checker` + scopes + signatures + `ProgramInfo` + `check_with_info` → `typecheck.fer`. Match exhaustiveness → `exhaust.fer` (it is a self-contained pure computation in the Rust file and deserves its own module and tests). `TypeError` is deleted, replaced by `CompileError`. |
| `src/borrowck.rs` (3587) | `borrowck/liveness.fer` + `borrowck/borrowck.fer` | **Split two ways.** The use/liveness analysis → `liveness.fer`; the loan/place checking → `borrowck.fer`. The interface between them (`UseInfo`) is made explicit instead of being an internal pass. `BorrowError` → `CompileError`. The documented approximations are kept verbatim (statement-granularity liveness, loop bodies live to loop end, prefix-overlap place conflicts, no definite-assignment analysis) — the rebuild does not redesign the borrow checker, it rehouses it. |
| `src/ir.rs` (4879) | `ir/ir.fer` + `ir/lower.fer` + `ir/opt.fer` | **Split three ways.** Vocabulary + printer (`IrTy`, `IrInstr`, `IrFn`, `IrProgram`, `StrLit`, `Display`) → `ir.fer`. Lowering (`lower`, `FnLower`, generic instantiation, drops, builtins) → `lower.fer`, now taking `ProgramInfo` (§2.6). Constant folding → `opt.fer` as its own pass (in Rust it is folded into lowering; separating it makes `--dump-ir` show pre- vs post-optimisation IR and makes future passes addable without touching lowering). |
| `src/codegen.rs` (1256) | *(deleted — see §3.3)* | **Deleted, not ported.** Its instruction-selection logic (`emit_fn`, `emit_instr`, `emit_bin`, `emit_call`, the `DropKind`/`PrintKind` → helper-name mapping) moves into `codegen/codegen.fer`, rewritten against the `x86.fer` encoder instead of formatting assembly text. Its runtime helpers move into `codegen/runtime.fer`. |
| `src/elf.rs` (1798) | `codegen/x86.fer` + `codegen/elf.fer` + `codegen/runtime.fer` | **Split three ways.** The `Emitter`'s encoding half (REX/ModR/M, fixups, per-instruction encoders) → `x86.fer`. The file-format half (`finish`, ELF header + program header) → `elf.fer`. The runtime helpers (`emit_runtime`, `emit_alloc/free/realloc`, `emit_write_*`, `emit_args`, `emit_read_to_string`, …) → `runtime.fer`. The `emit_fn`/`emit_instr`/`emit_bin`/`emit_call` instruction-selection half → `codegen/codegen.fer`. |
| — (new) | `common/span.fer`, `common/diag.fer`, `common/collections.fer`, `common/strbuf.fer`, `ast/print.fer` | **New.** The Rust compiler gets spans, errors, hash maps, string formatting, and `Debug` printing for free from Rust/`std`. Ferra v1.0 provides none of those, so the rebuild must own them explicitly, in exactly these files and nowhere else. |

### 3.2 What is simplified vs kept

**Kept exactly (semantics, not just names):** the pipeline
order; the AST node set; the type system and inference rules
(default `i32`, no implicit conversions, `as` casts); the
simplified borrow model and all its documented approximations;
the IR instruction set and temp model; heap layouts (`String`,
`Box`, `Vec`, slice, `Option`/`Result` boxes); the `mmap`
allocator; the System V calling convention; `_start` behaviour;
panic exit 101; the `PT_LOAD` ELF layout; `impl` desugaring and
method-name mangling; generic monomorphization per call site;
constant folding (never folding div/mod by zero); module
loading (flat merge, load-once, cycle error); `pub` visibility;
the list of unsupported features that fail with a clear error
(floats/tuples/struct values in codegen, raw pointers, traits,
generic structs, `Vec<Vec<_>>`, `&mut` slices, …). Any of these
changing is a SPEC change, not a rebuild decision.

**Simplified:** one error type instead of five (`LexError`,
`ParseError`, `TypeError`, `BorrowError`, `ExpandError`) plus
bare `String`s; one `ProgramInfo` consumer contract instead of
lowering re-deriving signatures; `HashMap`/`HashSet` replaced by
concrete `Vec`-backed maps in one file; `Display`/`Debug`
impls replaced by explicit `*_print` / `*_to_string` functions;
Rust `#[cfg(test)]` unit tests replaced by runnable `.fer` test
programs (§5); `main.rs`'s ad-hoc `Flags` struct and
`parse_flags` become the `Command`/`Flags` types in
`driver.fer`.

**Deliberately not simplified:** the borrow checker is not
redesigned (no NLL, no lifetime annotations — SPEC §5.5 stands);
the IR is not made SSA and no register allocator is added
(PLAN.md Phase 8 explicitly defers both); the two runtime
helpers that differ between backends are not unified by keeping
both — see §3.3.

### 3.3 Decision: keep two codegen backends? — No. One backend.

**Decision: the rebuild has exactly one backend — direct
machine code + ELF (`codegen/`). The v0.1 assembly backend
(`src/codegen.rs`, `--emit-asm`, `as` + `ld`) is deleted, not
ported.**

Justification, in order of weight:

1. **The Ferra language cannot express the asm backend at all.**
   The v0.1 path spawns two external processes (`as`, `ld`) and
   dynamically links against libc (`malloc`/`free`/`realloc`).
   Ferra v1.0 has no process spawning, no `Command`, and no
   libc FFI (§4, G5/G17). A Ferra compiler literally cannot run
   the asm path. Porting it would require adding process
   spawning to the language first, for a backend the spec
   already superseded.
2. **The spec says so.** SPEC §2: v0.1 assembly exists "to make
   codegen easy to debug"; v0.2 direct emission "is what
   'compiling straight to machine code' really means". PLAN.md
   Phase 6 keeps `--emit-asm` only as a debugging aid, and the
   default path is direct. The rebuild is the *final* compiler,
   not the debugging scaffold.
3. **Two backends double the runtime.** The heap runtime differs
   between them (libc `malloc`/`free`/`realloc` in `codegen.rs`
   vs `mmap`/`munmap` in `elf.rs`), as do the string/args
   helpers (`.bss` globals vs stack scratch + writable segment).
   Every runtime fix would have to be made twice and tested
   twice (the Rust repo already carries duplicate e2e tests for
   `--emit-asm`). One backend, one runtime, one set of tests.
4. **Debuggability is preserved without a second backend.**
   `--dump-ir` already shows exactly what the backend consumes,
   and the encoder (`x86.fer`) can log the mnemonic it is
   encoding. What `--emit-asm` uniquely offered — reading the
   generated assembly — is replaced by `--dump-ir` plus the
   existing practice of testing behaviour (fib = 55, fizzbuzz,
   `wc` vs system `wc`), not by a second code generator.

**Consequences.** `--emit-asm` is removed from the CLI (§5.3).
`--emit-elf` / `--direct` are also removed: direct ELF is the
only mode, so there is nothing to select. `codegen.rs`'s
instruction-selection logic is not lost — it is rewritten once,
against the encoder, in `codegen/codegen.fer` — and its runtime
helpers are not lost either; they are rewritten once, against
the encoder, in `codegen/runtime.fer`, using the `mmap`
allocator (the v0.2 runtime is the surviving one).

## 4. What Ferra v1.0 features the structure DEPENDS on

Status key: **supported** = SPEC §4/§6/§8 or README "What v1.0
supports" says it works; **partial** = it typechecks/parses but
does not run, or works only for a restricted set of types;
**needs gap-fill** = the structure assumes it, v1.0 does not
provide it (or this designer is unsure it provides it — *not
verified by running tests*; each flag is an assumption to check
against `BOOTSTRAP.md` later). Gap-fills are ordered by how much
of the rebuild they block. G1 is the master blocker: most other
gap-fills become moot or trivial once struct/enum values can be
built and passed in codegen.

| # | Feature the structure depends on | Used by | Status |
|---|---|---|---|
| — | `fn`, `let`/`let mut`, `const`, assignment (`=`, `+=`, …), `if`/`else` as expression, `loop`/`while`/`for i in a..b`, `break`/`continue`, `return`, integer arithmetic/comparison, `&&`/`||`, recursion | Every file | **Supported** |
| — | `struct` / `enum` declarations, `match` (exhaustive), `Result<T, E>` + `?`, `Option<T>` | `ast`, `types`, `borrowck`, `ir` | **Supported** (declarations + `match` on `Option`/`Result`/bool/int; see G1 for values) |
| — | `String`, `Vec<i32>` / `Vec<bool>` / `Vec<String>`, `Box<i32>` / `Box<bool>`, `&str`, `&T` / `&mut T`, slices `&[T]`, arrays `[T; N]`, string indexing `s[i] -> char` | `common`, `lexer`, `ir`, `codegen` | **Supported** (for the listed `T`; `Vec<Vec<_>>` and `Vec` of other heap types are not) |
| — | Modules: `mod foo;`, `pub`, flat merged namespace | `main.fer`, `driver.fer`, every file | **Supported** (single-identifier `mod`, same-directory loading) |
| — | Generic free functions, monomorphized per call site | `types`, `ir/lower.fer` | **Supported** (concrete `i32`/`bool`/`String`/`Vec<i32>`…; body restricted to operations valid for every `T`) |
| — | `impl` methods on `i32`/`bool`/`String`/`Vec<T>`/`Box<T>`, autoref at call site | `expand.fer` (desugaring target types) | **Supported** (method names unique across `impl` blocks) |
| — | `println!` / `print!` / `panic!` (exit 101), `std::env::args() -> Vec<String>`, `std::fs::read_to_string(&str) -> Result<String, String>` | `driver.fer`, `modules/loader.fer` | **Supported** |
| — | `unsafe { … }` as an ordinary block | — (the compiler source does not need `unsafe`) | **Supported** |
| G1 | **Struct and user-enum *values* in codegen** — constructing a struct literal, reading a field, constructing/matching a user-enum value, passing/returning a struct or enum value. The entire design is struct/enum values: `Span`, `Token`, `Program`, `Ty`, `IrInstr`, `CompileError`, `Encoder`, … | Every file; `ast`, `types`, `ir`, `codegen` most of all | **Needs gap-fill — BLOCKER.** SPEC §6 / README: structs/enums typecheck and `match` on them is exhaustiveness-checked, but struct literals and field access "cannot be built or run yet". The rebuild cannot run a single stage without this. *Assumption to check against BOOTSTRAP.md:* whether the bootstrap extends codegen to struct/enum values first, or the rebuild must encode its data differently (e.g. tagged integers + parallel `Vec`s) as an interim step. |
| G2 | **Generic structs / generic user containers** (`struct Map<K, V>`, `HashMap<K, V>`) | `common/collections.fer` | **Needs gap-fill — avoided by design.** The design does not need it: `collections.fer` provides concrete monomorphic maps (`StrMap`, `IntMap`, …) instead. Flagged so nobody "improves" `collections.fer` into a generic `Map<K, V>` during the rebuild and silently depends on a feature v1.0 rejects (generic structs parse but cannot be used as a type). |
| G3 | **Methods on user structs/enums** (`impl Token { … }`, `impl Ty { … }`) | Every file (by omission) | **Needs gap-fill — avoided by design.** `impl` on structs/enums is a compile error in v1.0. The design uses free functions (`ty_to_string`, `ir_print_instr`) throughout. Flagged so the rebuild does not drift into method syntax. |
| G4 | **`HashMap` / `HashSet` (or any stdlib map/set)** | `types`, `borrowck`, `ir`, `codegen`, `modules` | **Needs gap-fill — worked around in-design.** No map/set exists in the v1.0 stdlib (SPEC §8 lists only `println!`/`print!`/`panic!`, `String`/`Vec`/`Box`/`Option`/`Result`, `env::args`, `fs::read_to_string`). `common/collections.fer` implements the needed maps as `Vec` of pairs with linear scan. If BOOTSTRAP.md adds a real `HashMap` to the stdlib, `collections.fer` is the one file that changes; no other file may use a map directly. |
| G5 | **Writing a file, setting it executable, printing to stderr, exiting with a chosen code** (`fs::write`, `chmod 0755`, `eprintln!`, `process::exit`) | `driver.fer` (writes the output binary, prints errors, returns exit codes) | **Needs gap-fill — BLOCKER for the driver.** v1.0 stdlib has `read_to_string` but no write, no chmod, no stderr printing, no explicit exit. `main` returning `i32` gives the exit code, which covers the last of the four; the other three need new builtins (or syscalls) in the bootstrap compiler before `driver.fer` can be written as designed. *Assumption to check:* whether BOOTSTRAP.md plans these as compiler builtins (like `fs::read_to_string`) or as a Ferra-level syscall facility. |
| G6 | **`Vec<u8>` / byte buffers and byte arithmetic** — a byte vector for `.text`, `.rodata`, and the ELF image; truncating an `i64` to one byte (`& 0xFF`), shifting bytes | `codegen/x86.fer`, `codegen/elf.fer`, `ir/ir.fer` (`StrLit.bytes`) | **Needs gap-fill — worked around in-design.** `Vec<u8>` is not in the supported `Vec<T>` list (`i32`/`bool`/`String` only, per README). The design stores bytes as `Vec<i32>` with values 0–255 and masks explicitly (`value & 0xFF`) at every emission point; the final file write (G5) truncates each `i32` to a byte. *Assumption to check:* whether `Vec<u8>` codegen works in the bootstrap compiler, which would let `Vec<i32>` be replaced mechanically. |
| G7 | **String building** — `push_str`, `String +=`, `format!`, concatenation | `common/strbuf.fer`, `ast/print.fer`, `ir/ir.fer`, `common/diag.fer` | **Needs gap-fill — worked around in-design.** String growth (`+=`, `push_str`) is listed as unsupported in README. The design confines all string building to `StrBuf` (`Vec<String>` parts joined at the end), so the gap-fill — or a `String::from` + concatenation builtin — lands in one file. *Assumption to check:* how `StrBuf::to_string` joins parts without a concatenation primitive (repeated `String::from` + … — the exact primitive is BOOTSTRAP.md's call). |
| G8 | **`Result<T, E>` where `T`/`E` are user structs/enums** — e.g. `Result<IrProgram, CompileError>`, `Result<Program, CompileError>`, `Result<Vec<Token>, CompileError>` | Every stage boundary (§2) | **Needs gap-fill — BLOCKER, subsumed by G1.** SPEC §6 restricts `Option`/`Result` payloads to `i32`, `bool`, `String`, `Box<i32|bool>`, `Vec<i32|bool|String>`, `&[i32|bool]`, nested `Option`/`Result`, `&T`, `()`. A struct/enum payload (which is every stage output and every error type in this design) is outside that list. *Assumption to check:* whether BOOTSTRAP.md extends `Option`/`Result` codegen to struct payloads together with G1 (the natural fix — both are "enum/struct values in codegen"), or the rebuild must return errors some other way (e.g. a stage returning a `(bool, …)` sentinel — itself blocked, since tuples are not supported in codegen either; see G18). Do not design a workaround here; G1 is the fix. |
| G9 | **Bitwise ops and shifts on `i64` in codegen** (`&`, `|`, `<<`, `>>` on values the encoder manipulates) | `codegen/x86.fer` | **Needs gap-fill (verify).** `BitAnd`/`BitOr`/`BitXor`/`Shl`/`Shr` exist in the AST and in `IrBinOp`, and the Rust codegen emits them — but this designer did not verify by running tests that the v1.0 *codegen* handles all of them on 64-bit slots (signed vs unsigned shift, masking). Flagged as an assumption to check, not as a known failure. |
| G10 | **Directory modules** (`mod lexer::token;` / `mod lexer/token;` loading `lexer/token.fer`) | §1.1 layout | **Needs gap-fill — avoided by design.** v1.0 `mod` takes a single identifier and loads `<name>.fer` from the declaring file's directory. The design ships flat (`lexer_token.fer`) and treats the tree as documentation until/unless directory modules land. If BOOTSTRAP.md adds them, the rename is mechanical (file moves + `mod` lines). |
| G11 | **File-path manipulation** — joining a directory + `foo.fer`, parent directory, canonical path, file stem for the default output name (`tests/fib.fer` → `tests/fib`) | `modules/loader.fer`, `driver.fer` | **Needs gap-fill (verify).** The Rust loader uses `Path::join`/`canonicalize`/`parent`; Ferra v1.0 has no path API, only string values. The design assumes path handling is done with plain string operations (append `"/"`, strip `".fer"`) inside `loader.fer`/`driver.fer` — *assumption to check:* whether string indexing/slicing suffices for this (slicing a `String` by byte range is supported only via `&s[a..b]` producing a `&str`, and there is no documented substring-to-`String` operation). |
| G12 | **`Vec<Vec<T>>` / nested `Vec`** | — (avoided) | **Needs gap-fill — avoided by design.** Not supported in v1.0. The design never holds one: the loader lexes+parses one file at a time and merges items immediately; token streams are never stored per file. Flagged so no stage introduces a nested `Vec` (e.g. `Vec<Vec<Token>>` for multi-file lexing). |
| G13 | **Closures, iterators, traits with behaviour** | — (not used) | **Not needed.** The design uses free functions and explicit `for` loops throughout. Listed only so the absence is explicit: if a later optimisation wants an iterator adapter, that is a language feature request, not a rebuild detail. |
| G14 | **Integer width / wrapping semantics** — `i32` wrapping, `u8` truncation, unsigned comparison | `codegen/x86.fer`, `ir/opt.fer` | **Partial (known simplification).** All integers are 64-bit slots in v1.0; an `i32` that overflows 32 bits keeps its 64-bit result instead of wrapping, and comparisons are signed. The design keeps this simplification (it is the Rust compiler's documented behaviour) and the encoder masks to a byte explicitly where the ISA requires it (G6/G9). A wrapping-`i32` fix is a SPEC change for after the rebuild, not part of it. |
| G15 | **Tuples in codegen** (including tuple struct fields such as `Vec<(String, Ty)>` and multi-value returns) | `types/typecheck.fer` (`ProgramInfo`), `ir/ir.fer` (`IrFn.params`) | **Partial — worked around in-design.** Tuples typecheck but are not supported in codegen. Every place the Rust code uses a tuple — `Vec<(String, Ty)>`, `(String, String, usize)` keys, `(name, type)` params — is represented in this design as a named struct (needs G1) or, where a struct would be overkill, as parallel `Vec`s. Flagged because the *field types as written* in §1.4 (e.g. `Vec<(String, Ty)>`) are only valid after G1 lands; until then they are the first thing to re-check. |
| G16 | **Floats in codegen** (`f32`/`f64` values) | — (not used by the compiler's own logic) | **Partial — not needed.** Floats parse and typecheck; codegen rejects them. The compiler source itself uses no floats (all counters, offsets, and addresses are integers), so this blocks nothing in the rebuild. Listed for completeness. |
| G17 | **Process spawning / external tools** (`Command`, `as`, `ld`) | — (not used) | **Not available, by design.** No process API exists in Ferra v1.0. This is a supporting reason for §3.3 (one backend): the rebuild cannot spawn an assembler even if it wanted to. |
| G18 | **Multiple return values / tuple returns** | `driver.fer`, `types/typecheck.fer` | **Needs gap-fill — avoided by design.** No tuple returns in codegen (see G15). Functions returning two values in Rust (e.g. `(flag_args, prog_args)` in `main.rs`, `(stdout, stderr, code)` in tests) are split in this design into two calls, a named struct (needs G1), or a `Vec` result with a documented layout. No stage interface in §2 returns a tuple. |

Notes on the table: "supported" entries are taken from SPEC.md
§§4/6/8 and README.md "What v1.0 supports" as read, not from
running the compiler. Anything marked **needs gap-fill** is an
assumption this design makes about what BOOTSTRAP.md will provide
or what the rebuild must work around; if BOOTSTRAP.md provides
less, the affected file is the one named in the "Used by" column
and the fallback is the workaround stated in the row — there is
no silent fallback to a different structure.

## 5. Build order for the final rebuild

Order is dependency order: a module is written only after the
modules it consumes exist and pass their tests. Each step ends
with its tests green under the *bootstrap* compiler (the Rust
`ferra` binary, then the stage-1 Ferra-built `ferra` once it
exists — the staging itself is BOOTSTRAP.md's job; this section
says what is built and how it is tested, not which binary builds
it).

**Test harness (Ferra has no test framework).** There is no
`#[test]` and no `assert` in Ferra v1.0. A unit test is a small
`.fer` program under `ferra-src/tests/unit/` whose `main`
prints `PASS` or `FAIL: <what>` (or panics with a message, exit
101) for one behaviour; a shell script (kept next to the tests,
not part of the compiler) runs each program and compares stdout
against `ferra-src/tests/unit/<name>.expected`. Negative tests
(error cases) are programs that must *fail to compile* with an
error containing a given substring — the script runs `ferra
check` on them and greps the error. Golden tests (`--dump-ast`,
`--dump-ir`) compare output text against a checked-in
`.expected` file. End-to-end tests reuse the Rust repo's
fixtures (`tests/fib.fer` → `55`, `tests/fizzbuzz.fer` →
1..100, `examples/wc.fer` → `4 13 75` matching system `wc`)
and the error fixtures in `tests/type_errors/` and
`tests/ownership_errors/` (each must fail `check` with its
documented error). The Rust repo's `cargo test` suite is the
oracle for expected behaviour at every step: a Ferra stage that
disagrees with the Rust stage on any fixture is wrong until
proven otherwise.

| Step | Build | Test in isolation (`.fer` tests) | Done when |
|---|---|---|---|
| B0 | Scaffolding: `main.fer`, `driver.fer` (help/version/usage errors only — pipeline calls stubbed to "not implemented" errors), `common/span.fer`, `common/diag.fer`, `common/strbuf.fer`, `common/collections.fer` | `tests/unit/driver_help.fer` (`--help` text), `driver_version.fer`, `driver_usage_error.fer` (no file → exit 2, message on stderr); `diag_render.fer` (renders `error: … at f.fer:3:12` exactly); `strbuf.fer` (join/mangle cases); `collections_strmap.fer` (put/get/has, overwrite, missing key) | `ferra --help`, `--version`, and usage errors behave exactly like the Rust binary; `diag_render` output is byte-identical to the Rust error format |
| B1 | `lexer/token.fer`, `lexer/lexer.fer`; add `--dump-tokens` to the driver (new flag, §5.3) | `tests/unit/lexer_basic.fer`, `lexer_numbers.fer` (`5u64`, `2.0f32`), `lexer_strings.fer` (escapes), `lexer_comments.fer`, `lexer_ops.fer` (all two-char operators), `lexer_errors.fer` (unterminated string/comment, invalid escape, unexpected char — each a `check`-must-fail case with the expected substring) | `--dump-tokens` on every `tests/*.fer` and `examples/*.fer` produces the token stream the Rust lexer produces (compare against a Rust `--dump-tokens`-equivalent or a checked-in golden file) |
| B2 | `ast/ast.fer`, `ast/print.fer`; wire `--dump-ast` in the driver | `tests/unit/ast_print.fer` (prints a hand-built AST — this test needs G1, struct literals, to construct the AST; if G1 is not yet landed, this step waits for it rather than faking the AST with strings) | `--dump-ast` on `tests/fib.fer`, `tests/structs.fer`, `tests/generics.fer` matches the checked-in golden files |
| B3 | `parser/parser.fer` | `tests/unit/parser_*.fer`: `parser_fib.fer` (round-trip: parse `fib.fer`, dump AST, compare golden), `parser_expr.fer` (precedence: `1 + 2 * 3`, `a && b \|\| c`, casts, `?`, ranges, struct literals, tuple field `.0`), `parser_items.fer` (`struct`/`enum`/`const`/`mod`/`impl`/`trait`), `parser_errors.fer` (missing `;`, missing `}`, inline `mod` body — each must fail with a located error) | Parser accepts every program in SPEC.md §§3/6 and every `tests/` + `examples/` fixture, and rejects every broken program with a file:line:col error (never a panic) |
| B4 | `modules/loader.fer`, `expand/expand.fer` | `tests/unit/loader_*.fer` (multi-file program in a temp dir: `pub` visible, private rejected, missing module names the path, circular chain names the files, module loaded once, nested module resolves relative to its own file — mirroring `src/modules.rs` tests); `expand_*.fer` (method → free function + call rewrite, duplicate method name rejected, trait impl rejected, trait dropped, struct impl rejected) | The `examples/wc.fer` program (which uses no `mod`) and a multi-file fixture both load to the same merged `Program` the Rust loader produces |
| B5 | `types/ty.fer`, `types/typecheck.fer`, `types/exhaust.fer` | `tests/unit/typecheck_*.fer` + all of `tests/type_errors/` (each must fail `check` with its error) + positive fixtures (`fib`, `fizzbuzz`, `structs.fer` typechecks); `exhaust_*.fer` (missing `None`, missing `false`, `i32` without `_`, `Some(0)` does not cover `Some`); `generics.fer` (monomorphization *checking*: arithmetic on `T` rejected, uninferable `T` rejected) | `ferra check` passes every positive fixture and fails every `tests/type_errors/` fixture with the Rust compiler's error (same message, same location); `ProgramInfo` for `fib.fer` matches the Rust `ProgramInfo` field for field (compared via a debug dump, not by eye) |
| B6 | `borrowck/liveness.fer`, `borrowck/borrowck.fer` | All of `tests/ownership_errors/` (each must fail `check` with its error) + `tests/ownership.fer` and every heap fixture (must pass) | `ferra check` passes every positive fixture and fails every `tests/ownership_errors/` fixture with the Rust compiler's error; no positive fixture regresses |
| B7 | `ir/ir.fer`, `ir/lower.fer`, `ir/opt.fer`; wire `--dump-ir` in the driver | `tests/unit/ir_*.fer` (golden `--dump-ir` for `fib`, `fizzbuzz`, `hello`, a `Vec` program, an `Option`/`Result` + `?` program); `opt_const_fold.fer` (`1 + 2 * 3` folds to `7`; `1 / 0` is *not* folded); `lower_errors.fer` (float, tuple, struct literal, `Vec<Vec<_>>` — each fails `check`/`build` with a clear error, never a miscompile) | `--dump-ir` on the fixtures matches golden files byte-for-byte; constant folding matches `tests/const_fold.fer` expectations |
| B8 | `codegen/x86.fer`, `codegen/elf.fer`, `codegen/runtime.fer`, `codegen/codegen.fer` | `tests/unit/x86_*.fer` (encoder golden bytes for a handful of instruction forms — compared as hex dumps, since the encoder's output is bytes); `elf_*.fer` (header fields: magic, `PT_LOAD`, entry, base); then end-to-end: `hello` → `hello, ferra`, `fib(10)` → `55`, `fizzbuzz` → 1..100, heap fixtures (`heap_string`, `heap_box`, `heap_array`, `heap_vec`, `heap_slice`), `impl_methods`, `generics`, `unsafe_block`, `wc` → `4 13 75` vs system `wc` | Every e2e fixture in the Rust repo produces byte-identical output under the Ferra-built compiler; binaries are valid ELF64 (check with `readelf -h` / `file`); no `as`/`ld`/libc is involved (build with an empty `PATH` as the Rust Phase 6 test does) |
| B9 | Driver completion: `build`/`run`/`check` end-to-end, `--output`, `--` argument forwarding, exit-code forwarding, panic exit 101 | `tests/unit/driver_*.fer` (build to `--output`, run with args after `--`, program exit code forwarded, `panic!` → 101 with message on stderr, div-by-zero → 101, index out of bounds → 101) | `ferra build/run/check` behave exactly like the Rust binary on every fixture, including exit codes; the compiler itself never exits 101 on any input (101 is reserved for the *compiled program's* panic) |
| B10 | Self-host check (with BOOTSTRAP.md): stage-1 Ferra-built `ferra` compiles `ferra-src/main.fer` into a stage-2 `ferra`; stage-2 compiles the fixtures again | The whole fixture suite, compiled by stage-2; plus compiling the compiler's own test programs with stage-2 | Stage-1 and stage-2 binaries produce byte-identical output on every fixture (or, if timestamps/paths differ, identical stdout/exit codes); the loop is repeatable from a clean checkout |

### 5.1 What each step does *not* do

- No step adds a language feature. If a step needs a feature
  (e.g. B2 needs struct literals to build an AST in a test),
  the step waits for the gap-fill (BOOTSTRAP.md) instead of
  working around it with a different data representation — a
  workaround in the test would hide the gap in the compiler.
- No step rewrites a later stage's interface. The interfaces in
  §2 are fixed before B0; if a stage cannot meet its interface,
  the interface is renegotiated in this document first, not
  patched in code.
- No step depends on the asm backend, on `cargo test`, or on
  Rust-specific tooling. The Rust test suite is an oracle, not a
  dependency of the Ferra build.

### 5.2 Test inventory (minimum)

- Lexer: 6 unit programs + 4 error cases (B1).
- Parser: 4 unit programs + 3 error cases (B3).
- Loader/expand: 5 loader cases + 5 expand cases (B4).
- Typecheck/exhaust: all `tests/type_errors/` (3 files) +
  4 exhaust cases + generics cases (B5).
- Borrowck: all `tests/ownership_errors/` (21 files) (B6).
- IR/opt: 5 golden dumps + folding + 4 lowering rejections (B7).
- Codegen: 2 encoder goldens + 1 ELF golden + 12 e2e fixtures (B8).
- Driver: 6 CLI cases (B9).
- Reused as-is from the Rust repo (not copied into
  `ferra-src/tests/` — referenced by path): `examples/hello.fer`,
  `examples/wc.fer`, `tests/fib.fer`, `tests/fizzbuzz.fer`,
  `tests/heap_*.fer`, `tests/impl_methods.fer`,
  `tests/generics.fer`, `tests/const_fold.fer`,
  `tests/unsafe_block.fer`, `tests/assign.fer`,
  `tests/structs.fer`, `tests/ownership.fer`.

### 5.3 Final driver (`ferra-src/main.fer`) CLI surface

Preserved from the Rust v1.0 CLI, with the §3.3 removal applied:

```
ferra build <file.fer> [--dump-ir] [--dump-ast] [--output <path>]
    Compile to an executable (default output: <stem> next to the
    source file, e.g. tests/fib.fer -> tests/fib). Always emits
    x86-64 machine code + ELF directly; no external assembler
    or linker, no libc link.
ferra run <file.fer> [--dump-ir] [--dump-ast] [--output <path>] [-- <args...>]
    Build and run, forwarding the program's stdout/stderr and
    exit code. Arguments after `--` are passed to the program
    itself (e.g. `ferra run wc.fer -- input.txt`).
ferra check <file.fer> [--dump-ast] [--dump-ir] [--dump-tokens]
    Lex + parse + expand + typecheck + borrowcheck, no codegen
    (--dump-ir also lowers to IR and prints it).
ferra --help             Show help
ferra --version          Show version (ferra 1.0.0, then the
                         self-hosted version when it diverges)
```

Flags:

| Flag | Meaning | Status in rebuild |
|---|---|---|
| `--dump-ast` | Print the AST after parsing (before expansion) and continue | Kept; output is the hand-written printer from `ast/print.fer`, not Rust `Debug` |
| `--dump-ir` | Print the IR after lowering + optimisation | Kept |
| `--dump-tokens` | Print the token stream after lexing | **New** (lexer testing aid; the Rust compiler has no equivalent flag) |
| `--output <path>` / `--output=<path>` | Output binary path (default: source stem next to the source) | Kept |
| `--emit-asm` | v0.1 path: assembly + `as` + `ld` | **Removed** (§3.3). Passing it is an unknown-flag error (exit 2), with the message naming `--dump-ir` as the debugging replacement |
| `--emit-elf` / `--direct` | Aliases selecting the default direct mode | **Removed.** Direct ELF is the only mode; passing them is an unknown-flag error (exit 2) |
| `-- <args...>` | Arguments forwarded to the program (only meaningful for `run`) | Kept |

Exit codes: `0` success; `1` compile error (exactly one
`error: <message> at <file>:<line>:<col>` on stderr);
`2` usage error (unknown command/flag, missing file, file not
found, non-`.fer` file); the compiled program's own exit code
is forwarded by `run` (including `101` for a runtime panic).
`ferra check` prints `ok: parsed N items, typechecked ok,
borrowchecked ok` on success, exactly as the Rust compiler
does. `ferra build` prints `built <output>` on success.
`--dump-ast` / `--dump-ir` / `--dump-tokens` output goes to
stdout; errors go to stderr (see §4, G5 — stderr printing is
itself a gap-fill).

## 6. Top design decisions (summary)

1. **One backend, direct ELF only; the v0.1 assembly backend is
   deleted.** Ferra v1.0 cannot spawn `as`/`ld` or link libc, the
   spec already calls direct emission the real compiler, and two
   runtimes (libc `malloc` vs `mmap`) double every fix and test.
   Debuggability is kept via `--dump-ir`, not via a second code
   generator. (§3.3)
2. **One error type, one span type, carried by every node.**
   `CompileError { message, span, stage }` replaces five
   per-stage error types plus bare `String`s, and every AST node
   carries a full `Span { file, line, col }` — closing the Rust
   compiler's two known gaps (type/borrow errors reporting
   column 1; codegen rejections with no location at all). The
   printed form stays byte-identical to v1.0. (§0 rules 6–7, §2.7)
3. **The IR is the only codegen input, and `ProgramInfo` is the
   only type information.** Lowering takes `(Program,
   ProgramInfo)` instead of re-deriving signatures from the AST
   (as the Rust `lower()` does); codegen takes only `IrProgram`
   and never sees the AST or a type. Each stage's input is
   exactly what the previous stage produced, with nothing
   re-derived and nothing smuggled through globals. (§2.5–§2.8)

## 7. Open questions for BOOTSTRAP.md (not decided here)

1. G1/G8: does the bootstrap extend codegen to struct/enum
   values (and `Result`/`Option` struct payloads) before the
   rebuild starts, or does the rebuild start with an interim
   encoding? This gates B2 and everything after it.
2. G5: are file writing, executable bits, and stderr printing
   added as compiler builtins (like `std::fs::read_to_string`)
   or as a Ferra syscall facility? This gates `driver.fer`.
3. G6/G7: is `Vec<u8>` real, and what is the string-concatenation
   primitive `StrBuf` should use? This gates `x86.fer` /
   `elf.fer` / `strbuf.fer`.
4. Directory modules (G10): is the flat layout (`lexer_token.fer`)
   the permanent layout, or does the bootstrap add directory
   modules so the §1.2 tree becomes real files?
5. Versioning: when the self-hosted compiler diverges from Rust
   v1.0.0, what does `--version` print, and where is the
   version constant owned (`driver.fer` vs a `const` in
   `main.fer`)?
