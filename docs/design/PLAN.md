# Ferra — Build Plan

> Answer to the core question: **yes, build the compiler in Rust first, then the language grows inside that compiler.** There is no separate "build the language after" step — the language *is* the spec + the compiler that implements it + the test programs written in Ferra. Each feature goes: spec -> implement in the Rust compiler -> test with a `.fer` program.

## 0. Principle

1. **Compiler first, in Rust.** Rust is the host language. Writing the compiler in Rust teaches the exact ownership/borrow model Ferra needs, and Rust's own safety catches compiler bugs early.
2. **One feature at a time, always runnable.** After every phase the compiler must still build a real program and run it. Never go dark for weeks.
3. **Spec is the contract.** If a feature is not in `docs/SPEC.md`, it is not implemented. If implementation shows the spec is wrong, update the spec first, then the code.
4. **No LLVM in the final compiler.** v0.1 may emit assembly to move fast; v0.2 emits machine code + ELF directly.

## 1. Repository Layout

```
ferra/
  Cargo.toml
  src/
    main.rs        # CLI: ferra build, ferra run, ferra check
    lexer.rs       # tokens
    parser.rs      # AST
    ast.rs
    typecheck.rs   # type checker
    borrowck.rs    # borrow checker (Phase 4)
    ir.rs          # simple 3-address IR
    codegen.rs     # x86-64 codegen
    elf.rs         # ELF writer (Phase 6)
  tests/
    fib.fer
    fizzbuzz.fer
    ownership.fer
  examples/
    hello.fer
  docs/
    docs/SPEC.md
    docs/design/PLAN.md
  assets/
    ferra-logo-final.png
```

CLI from day one:
```
ferra build main.fer   # -> ./main
ferra run main.fer     # build + run
ferra check main.fer   # lex + parse + typecheck only, no codegen
```

## 2. Phases

### Phase 0 — Setup (Week 1)
**Goal:** an empty compiler that runs and says hello.

- Install Rust toolchain (`rustup`, stable), `cargo new ferra`.
- Repo + Git, `Cargo.toml`, CLI skeleton with `clap` (or hand-rolled arg parsing to keep dependencies at zero).
- Test harness: `cargo test`, plus a script that builds every `tests/*.fer` and checks its output.
- **Done when:** `cargo run -- build examples/hello.fer` prints "not implemented yet" and exits cleanly, tests run.

*Note for Dat (.NET background): spend this week on Rust ownership, `Result`, `enum`, pattern matching, and `cargo`. That is not a detour — it is the design study for Ferra's borrow checker.*

### Phase 1 — Lexer + Parser + AST (Weeks 2–3)
**Goal:** Ferra source becomes a typed AST, with good errors.

- Lexer: keywords, identifiers, numbers, strings, comments, operators. Track file + line + column on every token.
- Parser: recursive descent. `fn`, `let`, `let mut`, `const`, `if/else`, `loop`, `while`, `for`, `match`, `return`, `break`, `continue`, expressions, calls, struct/enum declarations.
- AST + pretty-printer (for debugging: `ferra --dump-ast`).
- Error messages: `error: expected ';' at main.fer:3:12`, never a panic with no location.
- **Done when:** the parser accepts all examples in `docs/SPEC.md` section 3 and 6, and rejects broken programs with a location.

### Phase 2 — Type Checker (Weeks 4–5)
**Goal:** wrong types are caught before codegen.
**Status (2026-12-08): done.** `src/typecheck.rs` implemented (symbol tables/scopes, fn signatures, struct/enum defs, `let` inference defaulting to `i32`, no implicit conversions, `as` casts, `Option`/`Result` constructors, `println!`/`vec!`/string macros); `Stmt::Assign` added to the AST/parser (plain + `+= -= *= /= %=`; targets: variable, `*deref`, index, field) plus struct literals and tuple `.0` field access, which Phase 1 could not parse. `cargo test` 40 passed; `ferra check` prints `ok: parsed N items, typechecked ok`. Known Phase 2 limits: no move/borrow checking (Phase 4), no `match` exhaustiveness (Phase 7), type-error column is always 1 (AST has per-statement lines only).

- Symbol tables, scopes, function signatures.
- Types from `docs/SPEC.md` section 4: integers, floats, `bool`, `char`, `String`, `&str`, arrays, tuples, structs, enums, `Option<T>`, `Result<T, E>`.
- Type inference for `let` (default `i32`), no implicit int/float conversion, explicit `as`.
- **Done when:** `fib.fer` and `fizzbuzz.fer` typecheck; programs with a type error fail with a clear message.

### Phase 3 — Codegen v0.1, Assembly (Weeks 6–7)
**Goal:** first real programs run. This is the first "it works" moment.
**Status (2026-12-08): done.** `src/ir.rs` implemented (3-address IR: constants, binary/unary ops, moves, jumps, calls, returns, printable with `--dump-ir`); `src/codegen.rs` implemented (x86-64 assembly, System V ABI, Intel-syntax mnemonics for GNU `as`, stack-slot temps, runtime helpers for int/bool/string printing, string equality, divide-by-zero panic exit 101, `_start` calling `main`); `ferra build` assembles with `as` and links with `ld` (default output `<stem>` next to the source, `--emit-asm` keeps `<output>.s`, `--output` overrides), `ferra run` builds and runs forwarding stdout/stderr/exit code. `cargo test` 61 passed (40 pre-existing + 21 new, incl. end-to-end fib/fizzbuzz/hello/panic/div-by-zero); `fib(10)` prints `55`, fizzbuzz prints correct 1..100, `ferra run examples/hello.fer` prints `hello, ferra`. Deliberately NOT supported in v0.1 (clear error instead of miscompiling): floats, arrays/tuples, structs/enums, Vec/Box heap types, `?`, `for` over non-ranges. Known v0.1 simplifications: all integers are 64-bit slots (no i32 wrapping), signed comparisons only, `let x: T;` without initializer is zero-initialized, `String` values are pointers to literal data (no heap allocation).

- Simple IR (3-address code) from the AST.
- Emit x86-64 assembly (System V ABI), assemble with `as`, link with `ld`. No borrow checker yet beyond simple moves.
- Support: `i32`, `bool`, `fn`, `let`, `if`, `loop`, `println!`.
- Runtime minimum: `println!` via a small runtime written in assembly/C, `panic!` with exit code 101.
- **Done when:** `fib(10)` and `fizzbuzz` compile and print the correct output on Linux x86-64.

### Phase 4 — Borrow Checker v1 (Weeks 8–10)
**Goal:** Ferra becomes safe. This is the hardest phase — budget time for it.

- Implement `docs/SPEC.md` section 5: single owner, move by default, `Copy` for numbers/`bool`/`char`/`&T`.
- `&T` (many) vs `&mut T` (one, exclusive), borrow must not outlive its owner.
- Simplified lifetimes (no `'a` annotations), structs holding `&` are rejected in v1.
- Catch: use-after-move, dangling reference, double mutable borrow.
- **Done when:** every negative test in `tests/ownership.fer` fails to compile with the right error, and every positive test still runs.

### Phase 5 — Heap Types + Runtime (Weeks 11–12)
**Goal:** real strings and collections.
**Status (2026-12-08): 5b done (small scope).** `Vec<i32>`/`Vec<bool>` (`Vec::new()` defaulting to `Vec<i32>` when unannotated, `vec![...]`, `push` with `realloc` doubling growth, indexing with a runtime bounds check → panic exit 101, `.len()`, `v[i] = x`, `for` over a Vec/slice/array and `for x in &v`; Move, dropped exactly once on scope exit, moves transfer ownership) and `&[i32]`/`&[bool]` slices (`&v`, `&arr`, `&v[a..b]`, `&arr[a..b]`, `&s[a..b]`, `&s`, indexing, `.len()`, passing to a fn taking `&[i32]`). A slice is a heap `[ptr, len]` box viewing a Vec's buffer (array slices copy the elements into the box — unobservable under the borrow checker) and is Move in v1, unlike Rust; `&v` always yields a slice, `&Vec<T>` is rejected, and returning a slice borrowed from an owned Vec/array is rejected (it would dangle). The borrow checker treats `push` as a write (it conflicts with any live borrow, including one held by a `for x in &v` loop) and `for x in v` as a move. Tests: `tests/heap_vec.fer`, `tests/heap_slice.fer` + e2e tests (incl. Vec/slice out-of-bounds → 101); `cargo test` 118 passed. Not in 5b: `Vec<String>`/`Vec<Vec<_>>`, `String` growth/`+=`/`push_str`, `&mut` slices, open-ended/inclusive slice ranges, slices of `f32`/structs, `for x in f(&v)` with `f` returning an owned Vec freezing `v` for the loop (bind the result first) — all fail with a clear error instead of miscompiling.

- `String`, `Vec<T>`, `Box<T>`: heap allocation via libc `malloc`/`free`, drop on scope exit (RAII).
- `&str`, slices `&[T]`, bounds checks at runtime + `panic` on out-of-bounds.
- **Done when:** a program that builds a `Vec`, pushes, prints, and drops it runs without leaks (check with `valgrind`).

### Phase 6 — Codegen v0.2, Direct Machine Code (Weeks 13–15)
**Goal:** "compiles straight to machine code" for real.
**Status (2026-12-08): done.** `src/elf.rs` implements a small x86-64 machine-code emitter (REX/ModR/M encoding for exactly the instruction set the v0.1 assembly emitter uses, with rel32 fixups for calls/jumps/RIP-relative refs) + an ELF64 writer (ELF header + one PT_LOAD program header, R+X, entry `_start`). `ferra build`/`run` use it by default — no `as`, no `ld`, no libc link (verified by building with an empty PATH: the direct path spawns no subprocess). Heap (`String`/`Box`/`Vec`/slices) works in v0.2 too: the runtime allocator is `mmap`/`munmap`-based (`ferra_alloc`/`ferra_free`/`ferra_realloc`, one page-rounded mapping per allocation, mapped size stored 8 bytes before the returned pointer), so `malloc`/`free`/`realloc` are gone; the number-printing helper keeps its scratch buffer on the stack instead of `.bss`. The v0.1 assembly path is kept behind `--emit-asm` (also `--emit-elf`/`--direct` accepted as aliases for the default). `cargo test` 127 passed (118 pre-existing + 9 new: 7 encoder/ELF unit tests in `elf.rs` + 2 `--emit-asm` e2e tests; all pre-existing e2e tests now run the direct path by default); fib prints 55, fizzbuzz 1..100, hello/ownership/heap_vec/heap_slice outputs unchanged byte-for-byte in both modes. Note: parallel `cargo test` occasionally hit a transient `ETXTBSY` ("Text file busy") when exec'ing a freshly written binary — an environment quirk of this VM (reproduces with a plain write-then-exec loop, no Ferra code); the test harness retries the spawn (only the spawn) on that error.

- Replace the assembly emitter: emit x86-64 opcodes directly.
- Write the ELF64 header, program headers, and `_start` ourselves. No `as`, no `ld`.
- Keep the v0.1 assembly emitter behind a flag (`--emit-asm`) for debugging.
- **Done when:** `ferra build` produces an ELF binary with no external assembler/linker, and all Phase 3–5 tests still pass byte-for-byte.

### Phase 7 — Real Programs (Weeks 16–17)
**Goal:** Ferra can write a useful program, not just a demo.

- Exhaustive `match`, `Result<T, E>` + `?`, modules (`mod`, `pub`).
- Minimal stdlib: `std::env::args()`, `std::fs::read_to_string()`, file I/O.
- Example: a small CLI tool written in Ferra (e.g. a file word-counter).
- **Done when:** the example CLI tool is written entirely in Ferra and works.
- **Status (2026-12-08): done.** Exhaustive match (typecheck; `Option`/`Result`/`bool`/user-enum/`i32` — `i32` always requires `_`), `Result`/`Option` + `?` (compatible enclosing return required; `?` in a `()` fn is a located error; minimal enum codegen for `Option`/`Result` only: tag+payload heap box, `Some`/`None`/`Ok`/`Err`, match on them), modules (`src/modules.rs`: `mod foo;` loads `foo.fer` relative to the declaring file, `pub` visibility, circular-mod error), stdlib builtins `std::env::args() -> Vec<String>` and `std::fs::read_to_string(&str) -> Result<String, String>` (runtime helpers in both emitters), string indexing `s[i] -> char`, `&str` as a first-class parameter type (fixed a latent IR gap), `Vec<String>` support with element-wise drops, `for`-loop-var move prevention for non-Copy elements. Example: `examples/wc.fer` + `examples/wc_input.txt` — output `4 13 75`, identical to system `wc` (also verified on a 107,478-byte file). `cargo test` 146 passed (127 baseline + 19 new). Known Phase 7 limits: general struct/enum codegen still unsupported (clear error), tuples/floats, `Vec<Vec<_>>`, `&mut` slices, `&mut v[i]`, equality on `Option`/`Result`; `main` must return `()`/`i32`; a private type can leak opaquely through a `pub` signature but cannot be named elsewhere; a heap value declared inside a branch block and used as the block's tail in a `Read` context can be freed before it is copied (pre-existing `lower_if`/`lower_block` limitation, not hit by Phase 7 code).

### Phase 8 — v1.0 Polish (Weeks 18+)
**Goal:** a language other people can try.

- `unsafe` blocks, `impl`/methods, simple generics (monomorphization), minimal traits.
- Basic optimisation: simple register allocation, dead-code elimination.
- Docs, error-message polish, `ferra --help`, README, examples.
- **Done when:** someone who has never seen Ferra can install it, write `hello.fer`, and run it from the README alone.
- **Status (2026-12-08): done, as v1.0.** `unsafe { ... }` parses/typechecks/runs as an ordinary block; raw pointers (`*const T` / `*mut T`) are a parse error even in `unsafe` (no raw-pointer codegen). `impl` methods work on `i32`/`bool`/`String`/`Vec<i32|bool|String>`/`Box<i32|bool>` (`self`, `&self`, `&mut self`, autoref at the call site; method names unique across `impl` blocks); `impl` on structs/enums and generic methods are clear errors. Generic free functions (`fn id<T>(x: T) -> T`) monomorphize per call site for concrete types (`i32`, `bool`, `String`, `Vec<i32>`, …); generic bodies may only use operations valid for every `T`, and every type parameter must be inferable from a parameter (no turbofish). `trait` declarations parse but have no effect; `impl Trait for Type` is a clear error. Generic structs parse but cannot be used as a type. Optimisation: constant folding of integer literals in the IR (division/modulo by zero is never folded, so the runtime panic still fires); no dead-code elimination or register allocation in v1.0. README.md added and verified from a clean shell (see below); `ferra --help` updated; errors print `error: <message> at <file>:<line>:<col>` with a non-zero exit (codegen-stage rejections print `error: codegen: <message>` without a line number — a known limitation). `cargo test` 153 passed (146 pre-existing + 7 new); fib 55, fizzbuzz 1..100, `examples/wc.fer` prints `4 13 75` matching system `wc`. Version bumped to 1.0.0 (`Cargo.toml`, `docs/SPEC.md` v1.0).

## 3. Timeline Summary

| Phase | Weeks | Output |
|---|---|---|
| 0 Setup | 1 | Repo + CLI skeleton |
| 1 Lexer/Parser | 2 | AST, good errors |
| 2 Type checker | 2 | Type-safe programs |
| 3 Codegen v0.1 | 2 | First running programs |
| 4 Borrow checker | 3 | Memory safety |
| 5 Heap + runtime | 2 | String / Vec / Box |
| 6 Codegen v0.2 | 3 | Direct machine code + ELF |
| 7 Real programs | 2 | Modules, Result, stdlib |
| 8 v1.0 polish | open | Public-ready |

Total to a working, safe, native compiler: **~17 weeks at a steady part-time pace.** The borrow checker (Phase 4) and direct codegen (Phase 6) are the two places to expect overruns — that is normal, do not cut them to save time.

## 4. What NOT to Do

- Do not start with codegen. Without a parser and type checker, there is nothing to generate code for.
- Do not build a full Rust-style borrow checker with lifetimes in v1. Ship the simplified version in the spec, learn from it, then extend.
- Do not add generics, traits, or multithreading before Phase 8. They multiply the work in every earlier phase.
- Do not write the compiler in Ferra itself yet. Bootstrap only after v1.0 is stable.

## 5. Next Step

Start **Phase 0**: create the Rust repo + CLI skeleton. That is the concrete next action — one command, one runnable binary, no language feature yet.
