# Ferra — Build Plan

> Answer to the core question: **yes, build the compiler in Rust first, then the language grows inside that compiler.** There is no separate "build the language after" step — the language *is* the spec + the compiler that implements it + the test programs written in Ferra. Each feature goes: spec -> implement in the Rust compiler -> test with a `.fer` program.

## 0. Principle

1. **Compiler first, in Rust.** Rust is the host language. Writing the compiler in Rust teaches the exact ownership/borrow model Ferra needs, and Rust's own safety catches compiler bugs early.
2. **One feature at a time, always runnable.** After every phase the compiler must still build a real program and run it. Never go dark for weeks.
3. **Spec is the contract.** If a feature is not in `SPEC.md`, it is not implemented. If implementation shows the spec is wrong, update the spec first, then the code.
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
    SPEC.md
    PLAN.md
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
- **Done when:** the parser accepts all examples in `SPEC.md` section 3 and 6, and rejects broken programs with a location.

### Phase 2 — Type Checker (Weeks 4–5)
**Goal:** wrong types are caught before codegen.

- Symbol tables, scopes, function signatures.
- Types from `SPEC.md` section 4: integers, floats, `bool`, `char`, `String`, `&str`, arrays, tuples, structs, enums, `Option<T>`, `Result<T, E>`.
- Type inference for `let` (default `i32`), no implicit int/float conversion, explicit `as`.
- **Done when:** `fib.fer` and `fizzbuzz.fer` typecheck; programs with a type error fail with a clear message.

### Phase 3 — Codegen v0.1, Assembly (Weeks 6–7)
**Goal:** first real programs run. This is the first "it works" moment.

- Simple IR (3-address code) from the AST.
- Emit x86-64 assembly (System V ABI), assemble with `as`, link with `ld`. No borrow checker yet beyond simple moves.
- Support: `i32`, `bool`, `fn`, `let`, `if`, `loop`, `println!`.
- Runtime minimum: `println!` via a small runtime written in assembly/C, `panic!` with exit code 101.
- **Done when:** `fib(10)` and `fizzbuzz` compile and print the correct output on Linux x86-64.

### Phase 4 — Borrow Checker v1 (Weeks 8–10)
**Goal:** Ferra becomes safe. This is the hardest phase — budget time for it.

- Implement `SPEC.md` section 5: single owner, move by default, `Copy` for numbers/`bool`/`char`/`&T`.
- `&T` (many) vs `&mut T` (one, exclusive), borrow must not outlive its owner.
- Simplified lifetimes (no `'a` annotations), structs holding `&` are rejected in v1.
- Catch: use-after-move, dangling reference, double mutable borrow.
- **Done when:** every negative test in `tests/ownership.fer` fails to compile with the right error, and every positive test still runs.

### Phase 5 — Heap Types + Runtime (Weeks 11–12)
**Goal:** real strings and collections.

- `String`, `Vec<T>`, `Box<T>`: heap allocation via libc `malloc`/`free`, drop on scope exit (RAII).
- `&str`, slices `&[T]`, bounds checks at runtime + `panic` on out-of-bounds.
- **Done when:** a program that builds a `Vec`, pushes, prints, and drops it runs without leaks (check with `valgrind`).

### Phase 6 — Codegen v0.2, Direct Machine Code (Weeks 13–15)
**Goal:** "compiles straight to machine code" for real.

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

### Phase 8 — v1.0 Polish (Weeks 18+)
**Goal:** a language other people can try.

- `unsafe` blocks, `impl`/methods, simple generics (monomorphization), minimal traits.
- Basic optimisation: simple register allocation, dead-code elimination.
- Docs, error-message polish, `ferra --help`, README, examples.
- **Done when:** someone who has never seen Ferra can install it, write `hello.fer`, and run it from the README alone.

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
