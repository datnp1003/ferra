# Ferra

Ferra is a memory-safe programming language that compiles **straight to
x86-64 machine code** — a Linux ELF executable, with no LLVM, no external
assembler or linker, and no garbage collector. It is written in Rust, has
Rust-like syntax and ownership (moves, borrows, no null), and is
deliberately simpler than Rust: no lifetime annotations, no `unsafe`
escape hatch that actually works yet (see below).

- File extension: `.fer`
- First and only v1.0 target: Linux x86-64, ELF64, System V ABI
- The compiler itself is written in Rust.

## Install

The easiest way is the installer: it downloads a prebuilt Ferra
binary from a GitHub release, verifies it, and puts it on your
`PATH`. No Rust toolchain or build tools are needed — the release
binary is a static ELF that runs on its own. Linux x86-64 is
supported now; Windows and macOS binaries are not published yet.

```sh
curl -fsSL -o install.sh \
  https://raw.githubusercontent.com/datnp1003/ferra/main/tooling/install.sh
sh install.sh                 # latest release, installs to ~/.local/bin
sh install.sh --version v1.3.0
```

See `tooling/README.md` for options (`--version`, `--to`,
`--sha256`, `--force`), the checksums convention, and the current
limitation that releases need a published binary asset before the
installer can download anything.

Or build from source — you need a Rust toolchain (stable) and a
Linux x86-64 machine. No other dependencies: the default codegen
path emits machine code + ELF directly and spawns no external tools.

```sh
git clone https://github.com/datnp1003/ferra
cd ferra
cargo build --release
```

This produces `./target/release/ferra`. Put it on your `PATH`, or call it
by that path. (There is no `cargo install` package published yet; building
from this repo is the install.)

Check it works:

```sh
./target/release/ferra --version   # ferra 2.1.0
./target/release/ferra --help
```

## Hello, Ferra

Write `hello.fer`:

```rust
fn main() {
    println!("hello, ferra");
}
```

Build it and run it:

```sh
ferra build hello.fer   # produces ./hello next to the source
./hello                 # hello, ferra
```

Or build and run in one step:

```sh
ferra run hello.fer     # hello, ferra
```

`ferra check hello.fer` only lexes, parses, typechecks and borrow-checks
— no codegen. `ferra build` accepts `--emit-asm` (the old v0.1 path:
emit assembly, assemble with `as`, link with `ld`) and `--output <path>`.

## A bigger example: fib

```rust
fn fib(n: i32) -> i32 {
    if n <= 1 {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}

fn main() {
    println!("{}", fib(10));
}
```

```sh
ferra run fib.fer       # 55
```

More examples live in this repo: `examples/hello.fer`,
`examples/wc.fer` (a word counter written entirely in Ferra — run it
with `ferra run examples/wc.fer -- examples/wc_input.txt`, it prints
`4 13 75`, the same as system `wc`), and `tests/` (fib, fizzbuzz,
ownership, heap `String`/`Vec`/`Box`/slices, `unsafe`, `impl` methods,
generics, constant folding).

## Projects and packages (v2.0)

A single `.fer` file is fine for a small program, but real tools are
packages. A package is a directory with a `ferra.toml` manifest:

```sh
ferra new hello            # binary package: ferra.toml + src/main.fer
ferra new --lib text-utils # library package: ferra.toml + src/lib.fer
cd hello
ferra build                # writes target/hello
./target/hello             # hello, ferra
ferra run                  # build and run in one step
ferra check                # typecheck + borrowcheck, no binary
```

Add a library as a dependency (path dependencies only in v2.0):

```sh
ferra add text-utils --path ../text-utils --version ^0.1.0
```

Then call it with a qualified path — `text_utils::double(21)` in
source (the package name `text-utils` normalizes to `text_utils`).
Bare names resolve only inside the current package, only `pub`
items are visible across packages, and a dependency's dependencies
are not visible to you (declare them yourself if you use them
directly). The first build writes `ferra.lock`; `ferra build
--locked` refuses to build if the lockfile is missing or stale.
Workspaces group packages under one root manifest (`[workspace]
members = ["crates/*", "tools/*"]`); build one member with `ferra
build -p wc`, or all of them with `ferra build --workspace`. See
`SPEC.md` §8.1 and `V2.0.md` for the full design; example packages
live in `packages/`, test fixtures in `tests/packages/`.

## Formatter and language server (v2.0)

```sh
ferra fmt                  # format every .fer file under the current directory
ferra fmt src/main.fer     # format one file, in place
ferra fmt --check          # list files that would change (exit 1 if any)
ferra fmt --diff           # print unified diffs instead of rewriting
ferra lsp                  # stdio JSON-RPC language server (no flags)
```

The formatter is token-stream based: 4-space indent, K&R braces,
comments and literal spellings byte-preserved, idempotent. The
language server provides diagnostics (parse + type + borrow errors),
hover, go-to-definition, and completion — including snippet templates
for `fn` / `struct` / `impl` / `match` / `println!` and more, plus
symbol and method completion. It has no dependencies beyond the
compiler itself. In VS Code, point the Ferra extension's server
command at `ferra lsp`; see `LSP-FMT.md` for the full design, the
exact snippet templates, and what is explicitly not supported.

## What v1.0 supports

- Types: integers (`i32`/`i64` and friends, all 64-bit slots), `bool`,
  `char`, `String`, `&str`, `&T` / `&mut T`, `Vec<T>`, `Box<T>`, slices
  `&[T]`, stack arrays `[T; N]`, `Option<T>`, `Result<T, E>`, tuples in
  the type checker (not in codegen).
- Ownership and borrowing: moves by default, `Copy` for numbers/`bool`/
  `char`/`&T`; the borrow checker rejects use-after-move, dangling
  references and double mutable borrows with a located error.
- Functions, `let`/`let mut`, `const`, assignment (`=`, `+=`, `-=`, …),
  `if`/`else` (as an expression), `loop` / `while` / `for i in a..b`,
  `break` / `continue`, `return`, integer arithmetic and comparisons,
  `&&` / `||`, `println!` / `print!` / `panic!` (exit 101).
- Exhaustive `match` on integers, `bool`, `Option`, `Result` and user
  enums (an `i32` match always needs a `_` arm), `Result<T, E>` + the
  `?` operator (the enclosing function must return a compatible
  `Result`/`Option`), modules (`mod foo;` loads `foo.fer`, `pub`
  exports items), and the minimal stdlib: `std::env::args()` and
  `std::fs::read_to_string(path) -> Result<String, String>`.
- `unsafe { ... }` blocks parse, typecheck and run as ordinary blocks.
- `impl` methods on `i32`, `bool`, `String`, `Vec<i32|bool|String>` and
  `Box<i32|bool>`, with `self`, `&self` or `&mut self` (the call site
  auto-borrows the receiver). Method names must be unique across all
  `impl` blocks in v1.0.
- Simple generic functions, monomorphized per call site, e.g.
  `fn id<T>(x: T) -> T { x }` works for `i32`, `bool`, `String`,
  `Vec<i32>` and other concrete types. A generic body may only use
  operations valid for every `T` (return it, pass it on); arithmetic
  on a type parameter is a type error at the definition.
- Constant folding of integer literals in the IR (`1 + 2 * 3` folds to
  `7`); division/modulo by zero is never folded, so it still panics
  at runtime (exit 101).

## What v1.0 does NOT support

These fail with a clear `error: ...` message instead of miscompiling:

- Floats (`f32`/`f64`) and tuples in codegen; struct/enum values in
  codegen (they typecheck, and `match` on them is
  exhaustiveness-checked, but struct literals and field access cannot
  be built or run yet — use free functions).
- Raw pointers (`*const T` / `*mut T`), even inside `unsafe` blocks —
  there is no raw-pointer codegen in v1.0.
- Traits: `trait` declarations parse but have no effect, and
  `impl Trait for Type` is a compile error.
- Generic structs: `struct Box2<T> { ... }` parses, but using it as a
  type is a compile error. Generic methods are not supported either.
- `impl` on structs/enums, and methods on any other type.
- `String` growth (`+=`, `push_str`), `Vec<Vec<_>>`, `Vec` of
  non-`String` heap types, `&mut` slices, open-ended/inclusive slice
  ranges, `&mut v[i]`, equality on `Option`/`Result`.
- Structs holding references (`struct Foo { r: &i32 }` is an error),
  `main` returning anything but `()` or `i32`, Windows/macOS,
  multithreading, a package manager, an LSP, and bootstrapping the
  compiler in Ferra itself — all out of scope for v1.0.

Error messages look like `error: <message> at <file>:<line>:<col>` and
the compiler exits non-zero; codegen-stage rejections (floats, struct
literals) currently print `error: codegen: <message>` without a line
number.

## Running the tests

```sh
cargo test
```

This runs the Rust unit tests plus end-to-end tests that build real
`.fer` programs and check their output (fib = 55, fizzbuzz 1..100, the
`wc` example against system `wc`, and the Phase 8 `unsafe` / `impl` /
generics / constant-folding programs).

## How it works (one paragraph)

`source .fer` → lexer → recursive-descent parser (AST) → type checker →
borrow checker → a small 3-address IR → an x86-64 machine-code emitter
that encodes instructions itself and writes the ELF64 header and one
`PT_LOAD` segment, with a `mmap`-based heap allocator and no libc. See
`SPEC.md` for the language specification and `PLAN.md` for the build
plan and per-phase status.
