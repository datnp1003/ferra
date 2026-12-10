# Ferra v1.0.0 — Release Notes

> **Status: ready to publish.** Everything in this file was verified on
> Luna's server on 2026-12-09 (Rust 1.100.1, `PATH` includes
> `$HOME/.cargo/bin`). Nothing in this file has been published yet —
> publishing is Dat's step (see §4). Do not edit `ferra-logo-final.png`;
> it is the official logo.

## 1. What Ferra is

Ferra is a memory-safe programming language that compiles **straight to
x86-64 machine code** — a Linux ELF executable, with no LLVM, no external
assembler or linker, and no garbage collector. It is written in Rust, has
Rust-like syntax and ownership (moves, borrows, no null), and is
deliberately simpler than Rust: no lifetime annotations, no struct
holding a reference.

- **Fast like C:** native machine code, direct ELF emission, no VM, no
  bytecode, no interpreter.
- **Safe like Rust:** ownership + a borrow checker that rejects
  use-after-move, dangling references and double mutable borrows at
  compile time; bounds checks panic at runtime (exit 101).
- **Self-hosting:** the Ferra compiler is itself written in Ferra and
  compiles itself — stage-2 and stage-3 binaries are byte-identical
  (see §3).

Repository: https://github.com/datnp1003/ferra

## 2. Changelog — v0.1 → v1.0

### v0.1 (2026-12-08, commit `6494f65`)

- Spec, build plan, logo.
- Phase 0: CLI skeleton (`ferra build` / `run` / `check`).
- Phase 1: lexer + recursive-descent parser + AST, with
  `file:line:col` errors.

### v1.0 (2026-12-08, commit `c00f005`)

Phases 2–8, all in one day:

- **Phase 2 — Type checker:** symbol tables/scopes, `let` inference
  (default `i32`), no implicit conversions, `as` casts, `Option` /
  `Result` constructors, struct literals, tuple `.0` access.
- **Phase 3 — Codegen v0.1 (assembly):** 3-address IR, x86-64 assembly
  emitter (System V ABI), assembled with `as`, linked with `ld`.
  `fib(10)` = 55, fizzbuzz 1..100.
- **Phase 4 — Borrow checker v1:** single owner, move by default,
  `Copy` for numbers/`bool`/`char`/`&T`; `&T` (many) vs `&mut T`
  (one, exclusive); rejects use-after-move, dangling refs, double
  `&mut` with located errors.
- **Phase 5 — Heap types:** `String`, `Vec<T>`, `Box<T>`, slices
  `&[T]`, stack arrays `[T; N]`; `mmap`-based allocator
  (`ferra_alloc`/`ferra_free`/`ferra_realloc`); RAII drops; runtime
  bounds checks → panic, exit 101.
- **Phase 6 — Codegen v0.2 (direct machine code):** the compiler now
  encodes x86-64 opcodes itself and writes the ELF64 header + one
  `PT_LOAD` segment — no `as`, no `ld`, no libc link. The v0.1
  assembly path is kept behind `--emit-asm`. Verified with an empty
  `PATH`: the direct path spawns no subprocess.
- **Phase 7 — Real programs:** exhaustive `match` (integers, `bool`,
  `Option`, `Result`, user enums), `Result<T, E>` + `?`, modules
  (`mod foo;`, `pub`, circular-mod error), stdlib builtins
  `std::env::args()` and `std::fs::read_to_string()`, string indexing
  `s[i]`. Example: `examples/wc.fer`, a word counter written entirely
  in Ferra — output `4 13 75`, identical to system `wc`.
- **Phase 8 — v1.0 polish:** `unsafe { ... }` blocks (parse/typecheck/
  run as ordinary blocks; raw pointers still unsupported), `impl`
  methods on `i32`/`bool`/`String`/`Vec<T>`/`Box<T>` (`self`, `&self`,
  `&mut self`, autoref), simple generic functions (monomorphized per
  call site), `trait` declarations parsed but not implemented,
  constant folding of integer literals in the IR (division/modulo by
  zero is never folded, so the runtime panic still fires).

Version bumped to **1.0.0** (`Cargo.toml`, `docs/SPEC.md` v1.0). README
verified from a clean shell.

### v1.0 + bootstrap gap-fill (B0a–B0c, 2026-12-08)

The Rust compiler gained the features the Ferra rewrite needs
(`docs/self-hosting/BOOTSTRAP.md` appendices B0a–B0c; `cargo test` grew 153 → 175):

- **B0a — struct / enum / tuple codegen:** multi-slot stack layout
  (fields in declaration order, no padding), struct args by pointer,
  struct returns via hidden out-pointer, user enums as a heap box
  `[tag:8][payload…]`, generic structs monomorphized at use.
- **B0b — string building, `format!`, file writing:** `String + String`
  / `+ &str`, `push_str` / `push`, `format!`, `.to_string()`,
  `.contains()` / `.find()` / `.starts_with()` / `.ends_with()` /
  `.trim()` / `.split()`, `std::fs::write` / `write_bytes` /
  `set_executable` (mode `0o755`).
- **B0c — `HashMap<String, V>`, `&self` on `Vec`, codegen error
  locations:** chained hash table (FNV-1a, insertion-ordered
  iteration — the determinism fact the bootstrap gate depends on),
  `&Vec<T>` as a real type, IR errors now carry `file:line:col`.

### Bootstrap + clean rebuild (2026-12-08 → 2026-12-09, commit `2e562ff`)

- The compiler was rewritten in Ferra itself (~33,500 lines, 32
  `.fer` files: lexer, parser, type checker, borrow checker, IR,
  codegen, ELF writer, driver, test drivers).
- **Stage 1** (built by the Rust compiler) → **stage 2** (built by
  stage 1) → **stage 3** (built by stage 2).
- **Clean rebuild, verified 2026-12-09:** `ferra-src-clean/` rebuilt
  from scratch — `clean-stage2` and `clean-stage3` are **byte-identical**
  (1,823,882 bytes each, `cmp` exit 0), and `fib` built by stage 2 vs
  stage 3 is byte-identical (3,712 bytes). All three stage binaries are
  kept in `ferra-src-clean/` for independent re-verification.
- Test drivers under clean-stage2: **293 passed + 2 documented
  differences, 0 failed** (lexer 13, parser 32, loader/expand 43,
  typecheck 60, borrowck 50, IR 20 + 1 diff, codegen-smoke 4,
  codegen 19 + 1 diff, driver 56). The 2 documented differences are
  the same by-design HashMap hash (djb2 in the Ferra lowerer vs
  FNV-1a in the Rust lowerer) — observable behaviour is identical.
- `cargo test`: **175 passed, 0 failed** (re-verified 2026-12-09).
- Pushed to GitHub 2026-12-09 09:14 as commit
  `04468a1b0a8c1efb4e36dc8f7f6886430500ac72` on `main` (226 text
  files; local commit `2e562ff` on `master`).

Known limits (v1.0, all fail with a clear `error:` instead of
miscompiling): no floats in codegen, no raw pointers even in
`unsafe`, no traits, no generic methods, no `impl` on structs/enums,
no `Vec<Vec<T>>` / `Vec<Box<T>>` / `Box<String>`, no `&mut` slices,
no closures / function pointers / iterators, Linux x86-64 only.
See `README.md` ("What v1.0 does NOT support") and `docs/SPEC.md` for the
full list.

## 3. Verified numbers (2026-12-09, release build)

Built and checked on Luna's server with Rust 1.100.1:

| Check | Command | Result |
|---|---|---|
| Test suite | `cargo test` | **175 passed, 0 failed** (0.31 s) |
| Release build | `cargo build --release` | `target/release/ferra`, 2,047,584 bytes, 37.23 s |
| Version | `./target/release/ferra --version` | `ferra 1.0.0` |
| fib | `./target/release/ferra run tests/fib.fer` | `55` |
| hello | `./target/release/ferra run examples/hello.fer` | `hello, ferra` |
| wc | `./target/release/ferra run examples/wc.fer -- examples/wc_input.txt` | `4 13 75` (matches system `wc`: `4 13 75`) |
| ELF output | `file` on binaries built by the release binary | `ELF 64-bit LSB executable, x86-64, statically linked, no section header` — hello 3,334 B, fib 3,525 B, wc 5,294 B; all three run and print the same output |
| Stage binaries | `cmp ferra-src-clean/clean-stage2 ferra-src-clean/clean-stage3` | exit 0 — **byte-identical**, 1,823,882 bytes each |
| Stage version | `./ferra-src-clean/clean-stage2 --version` | `ferra 1.0.0` |

Source sizes: Rust compiler `src/*.rs` — 25,751 lines; Ferra-written
compiler — 33,552 lines, 32 `.fer` files per lineage
(`ferra-src/` and `ferra-src-clean/`).

## 4. How to publish this release (for Dat)

No publishing has been done. Run these steps from the repo root
(`workspace/work/ferra-lang`), with the GitHub account `datnp1003`
already authenticated:

```sh
# 1. Make sure the working tree is clean and on the pushed commit
git status --short          # expect empty output
git log --oneline -1        # expect: 2e562ff Ferra bootstrap + clean rebuild

# 2. Build the release binary and re-verify (takes ~40 s)
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release
./target/release/ferra --version        # ferra 1.0.0
./target/release/ferra run tests/fib.fer          # 55
./target/release/ferra run examples/hello.fer     # hello, ferra
./target/release/ferra run examples/wc.fer -- examples/wc_input.txt   # 4 13 75
cargo test                              # 175 passed, 0 failed

# 3. Tag the release
git tag -a v1.0.0 -m "Ferra v1.0.0 — memory-safe, native ELF, self-hosting"
git push origin v1.0.0

# 4. Create the GitHub release (tag v1.0.0, title "Ferra v1.0.0")
#    Release body: copy sections 1–3 of this file (everything above
#    this section). Attach the release binary:
cp target/release/ferra ferra-1.0.0-linux-x86_64
#    then upload ferra-1.0.0-linux-x86_64 as a release asset in the
#    GitHub release UI (or: gh release create v1.0.0 ferra-1.0.0-linux-x86_64
#    --title "Ferra v1.0.0" --notes-file docs/releases/RELEASE-v1.0.md)
```

Notes:

- The release binary is **not** committed to the repo (`.gitignore`
  excludes `target/`); it is a release asset only.
- Stage binaries (`ferra-src-clean/clean-stage1/2/3`,
  `ferra-src/stage1-ferra`, `stage2-ferra`) are also git-ignored and
  are **not** part of the release — they are kept on Luna's server for
  re-verification.
- The logo PNG/ICO files are git-ignored (`*.png`, `*.ico`) and were
  **not** pushed to GitHub — upload `ferra-logo-final.png` manually
  if the release page should show it.
- After publishing, the next step is v1.1 (the B0 gap-fill work in
  `docs/self-hosting/BOOTSTRAP.md` §3 is the roadmap: struct/enum codegen is done in
  B0a–B0c; remaining B0 items are the Ferra-side compiler polish).

## 5. Intro post — draft

### Vietnamese

> **Ferra v1.0.0 — ngôn ngữ lập trình biên dịch thẳng ra mã máy.**
>
> Ferra là một ngôn ngữ lập trình an toàn bộ nhớ, biên dịch thẳng thành
> mã máy x86-64 (file ELF trên Linux) — không LLVM, không assembler hay
> linker bên ngoài, không garbage collector.
>
> - Nhanh như C: mã máy native, không VM, không bytecode.
> - An toàn như Rust: ownership + borrow checker bắt lỗi use-after-move,
>   dangling reference, double mutable borrow ngay lúc biên dịch; không
>   có null, không có use-after-free.
> - Đơn giản hơn Rust: không cần viết lifetime annotation, không cho
>   struct chứa reference.
> - Tự biên dịch chính mình (self-hosting): trình biên dịch Ferra được
>   viết bằng chính Ferra, và bản stage-2 với stage-3 giống nhau từng
>   byte — bằng chứng trình biên dịch thật sự đến từ source của nó.
>
> Viết bằng Rust (~25.000 dòng), trình biên dịch Ferra (~33.500 dòng)
> biên dịch `fib(10)` ra `55`, và `wc` viết bằng Ferra cho kết quả
> giống hệt `wc` của hệ thống: `4 13 75`.
>
> Mã nguồn: https://github.com/datnp1003/ferra
>
> #Ferra #ProgrammingLanguage #Compiler #Rust #SystemsProgramming

### English

> **Ferra v1.0.0 — a programming language that compiles straight to
> machine code.**
>
> Ferra is a memory-safe programming language that compiles directly to
> x86-64 machine code (a Linux ELF executable) — no LLVM, no external
> assembler or linker, no garbage collector.
>
> - Fast like C: native machine code, no VM, no bytecode.
> - Safe like Rust: ownership + a borrow checker that catches
>   use-after-move, dangling references and double mutable borrows at
>   compile time; no null, no use-after-free.
> - Simpler than Rust: no lifetime annotations to write, no struct
>   holding a reference.
> - Self-hosting: the Ferra compiler is written in Ferra itself, and
>   the stage-2 and stage-3 binaries are byte-identical — proof the
>   compiler really comes from its own source.
>
> Written in Rust (~25,000 lines), the Ferra compiler (~33,500 lines)
> compiles `fib(10)` to `55`, and a `wc` written in Ferra matches the
> system `wc` exactly: `4 13 75`.
>
> Source: https://github.com/datnp1003/ferra
>
> #Ferra #ProgrammingLanguage #Compiler #Rust #SystemsProgramming
