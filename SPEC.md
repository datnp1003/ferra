# Ferra Language Specification — v1.0
> Name confirmed on 2026-12-08: **Ferra** (from *ferrum* = iron, evoking Rust without colliding). Rejected alternative: ByteLang (BL).
> Goal: a compiler that compiles **straight to x86-64 machine code, as a Linux ELF executable**, and is **memory-safe like Rust** — no GC, no null, no use-after-free, no data race in safe code.

## 1. Philosophy & Goals

**Goals:**
1. Memory safety without a garbage collector.
2. C/Rust-level performance: compile to native code, no VM, no bytecode.
3. Simpler than Rust: fewer concepts, compiler errors that are short and easy to understand.
4. Self-contained: the final compiler emits machine code itself, with no dependency on LLVM.

**Non-goals (v1):**
- No VM, JIT, or interpreter as the main runtime.
- No Windows/macOS support in v1 — Linux x86-64 only.
- No package manager, LSP, or formatter in v1.
- No multithreading in v1.

## 2. Compiler Pipeline Overview

```
source .fer
  -> Lexer (tokens)
  -> Parser (AST)
  -> Name resolution + Type checker
  -> Borrow checker (ownership)
  -> Simple IR (3-address form, close to Rust's MIR)
  -> x86-64 Codegen
  -> ELF executable (Linux)
```

**Codegen roadmap — important:**
- **v0.1:** emit x86-64 assembly text, then use `as` + `ld` to produce an executable. The point is to make codegen easy to debug and to test the borrow checker early.
- **v0.2:** emit **x86-64 opcodes directly + write the ELF header ourselves**, with no external assembler/linker. This is what "compiling straight to machine code" really means.
- The compiler itself is written in **Rust** (the host language). Later it may be bootstrapped in Ferra itself.

## 3. Overall Syntax

- Source files: `.fer`, entry point: `fn main()`
- Comments: `//` and `/* ... */`
- Statements end with `;`, except blocks `{ ... }`
- Rust/C-like syntax, so anyone familiar with Rust can read it immediately.
- v1 keywords: `fn let mut const struct enum if else match loop while for in break continue return true false as unsafe`

Hello World + ownership example:

```rust
fn main() {
    let s = String::from("hello");
    let t = s;          // move: s can no longer be used
    // println!("{}", s); // ERROR: use after move
    println("{}", t);

    let mut x = 5;
    let y = &mut x;
    *y += 1;
    println("{}", x);  // ok: the borrow has ended
}

fn fib(n: i32) -> i32 {
    if n <= 1 {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}

struct Point {
    x: i32,
    y: i32,
}

enum Shape {
    Circle(f64),
    Rect(Point, Point),
}
```

## 4. Type System

| Group | v1 Types |
|---|---|
| Integers | `i8 i16 i32 i64`, `u8 u16 u32 u64`, `isize usize` |
| Floats | `f32 f64` |
| Other | `bool`, `char`, `()` (unit) |
| Strings | `str` (borrowed, `&str`), `String` (owned, heap) |
| Collections | `[T; N]` (array, stack), `[T]` (slice, `&[T]`), `Vec<T>` (heap, std) |
| Owning pointer | `Box<T>` (heap, single owner) |
| References | `&T`, `&mut T` |
| Tuple | `(T1, T2)` |
| User-defined | `struct`, `enum` |
| Special | `Option<T>`, `Result<T, E>` (builtin enums) |

- Type inference: `let x = 5;` => `i32` by default, `let y = 5u64;` when needed.
- No `null` / `nil`. A value that may be absent is `Option<T>`.
- No implicit conversion between integers and floats. Explicit conversion with `as`.
- `Copy` types: integers, floats, `bool`, `char`, `&T`. Assignment copies, it does not move.
- Every other type is `Move` by default.

## 5. Ownership & Borrowing — the Heart of the Language

This is what makes Ferra "safe like Rust". v1 is **simpler than Rust**: no lifetime annotations are required.

### 5.1. The Three Ownership Rules
1. Each value has exactly **one owner** at a time.
2. When the owner goes out of scope, the value is **dropped automatically** (RAII) and its memory is freed.
3. Assignment, passing to a function, and returning are **moves** by default, except for `Copy` types.

```rust
fn take(s: String) { /* ... */ }
fn main() {
    let a = String::from("hi");
    take(a);       // a is moved into take
    // println!("{}", a); // ERROR
}
```

### 5.2. Borrowing — Borrow, Don't Take Ownership
- `&T`: immutable borrow, **many** borrows may coexist.
- `&mut T`: mutable borrow, only **one** at a time, and no `&T` may coexist with it.
- A borrow **must not outlive its owner**. The compiler infers lifetimes; v1 does **not** require writing lifetime annotations (`'a`).

```rust
let mut x = 5;
let r1 = &x;
let r2 = &x;      // ok: 2 immutable borrows
println!("{} {}", *r1, *r2);

let m = &mut x;   // ERROR while r1/r2 are still in use
*m += 1;
```

### 5.3. Errors the Compiler Must Catch (v1)
- Use-after-move
- Use-after-free / dangling reference (returning a `&` pointing at a local variable)
- Double mutable borrow
- Borrowing `&mut` while a `&` is still live
- Out-of-bounds array/slice access — caught at **runtime** with a bounds check + `panic`, not at compile time
- Double free — impossible if ownership is correct, because only the owner drops a value

### 5.4. What Does NOT Exist in Safe Code
- No raw pointers `*const T` / `*mut T`
- No pointer arithmetic
- No hidden `unsafe` — in v1.0 raw pointers are not supported at all,
  even inside an `unsafe { ... }` block (there is no raw-pointer
  codegen yet, so `*const T` / `*mut T` is a compile error); an
  `unsafe` block parses, typechecks and runs as an ordinary block,
  and the programmer takes responsibility for whatever it contains
- No mutable globals

### 5.5. Lifetimes in v1 — Simplification Decision
- Inside one function: the compiler infers lifetimes, no `'a` annotations.
- Structs holding references: **forbidden in v1** (`struct Foo { r: &i32 }` is an error). To hold a reference, use an owned type (`String`, `Box`, an index, ...) or wait for v2.
- Functions returning a reference: v1 only allows returning a reference to an input parameter, following a simple rule (like Rust's lifetime elision). Complex cases are a compiler error, and the programmer must return an owned value instead.

## 6. Functions, Control Flow, Structs/Enums

- Functions: `fn name(param: Type, ...) -> ReturnType { ... }`, no return type means `()`.
- `fn main` must return `()` or `i32` (an `i32` return becomes the process exit code); `main` returning any other type is a compile error.
- `if` is an expression: `let x = if a > b { a } else { b };`
- `match` must be exhaustive: every variant of an enum (`Some`/`None`, `Ok`/`Err`, every variant of a user enum), both `true` and `false` for a `bool`, or a `_` arm must be present, or the compiler reports a located error naming the missing case. A match on an `i32` (or any other type) always requires a `_` arm — the compiler makes no attempt to prove integer exhaustiveness. A variant counts as covered only if its pattern arguments are all irrefutable (a binding, `_`, or `()`); a literal payload such as `Some(0)` does not cover `Some`.
- Loops: `loop { ... }`, `while cond { ... }`, `for i in 0..10 { ... }`, `break`, `continue`.
- `struct` has fields only; methods come from `impl` blocks (v1.0,
  see below) — otherwise use free functions, e.g.
  `fn distance(p: Point) -> f64`.
- `impl` + methods (v1.0): `impl i32 / bool / String / Vec<i32|bool|String> / Box<i32|bool> { fn method(&self / &mut self / self, ...) -> T { ... } }`.
  Method calls `obj.method(args)` auto-borrow the receiver for
  `&self` / `&mut self`. Method names must be unique across all
  `impl` blocks in v1.0. `impl` on structs/enums (whose values
  codegen cannot build or pass yet) and on any other type is a
  compile error, as are generic methods.
- Simple generics (v1.0): generic free functions such as
  `fn id<T>(x: T) -> T { x }` are monomorphized per call site, for
  concrete instantiations (`i32`, `bool`, `String`, `Vec<i32>`, …).
  A generic body may only use operations valid for every `T`
  (return it, pass it on); arithmetic on a type parameter is a type
  error at the definition, and every type parameter must be inferable
  from a parameter type (there is no turbofish syntax in v1.0).
  Generic structs (`struct Box2<T> { ... }`) parse, but using one as
  a type is a compile error — struct values cannot be built in
  codegen yet.
- Minimal `trait`s (v1.0): `trait Name { fn method(...); }`
  declarations parse but have no effect, and
  `impl Trait for Type` is a compile error — traits are not
  implemented in v1.0.
- `unsafe` blocks (v1.0): `unsafe { ... }` parses, typechecks and
  runs as an ordinary block; raw pointers remain unsupported (see
  §5.4).
- Basic optimisation (v1.0): constant folding of integer literals in
  the IR (`1 + 2 * 3` folds to `7`); division/modulo by zero is never
  folded, so it still panics at runtime.
- `const`: `const MAX: i32 = 100;`
- Error handling: `Result<T, E>` + the `?` operator (propagate the error), `panic("...")` for unrecoverable errors.
  - `?` on `Option<T>` requires the enclosing function to return `Option<_>`; `?` on `Result<T, E>` requires it to return `Result<_, E>` with the **same** error type `E`. Using `?` in a function returning `()` (including `main`) is a located compile error. `Option`/`Result` values are **Move**, not Copy.
  - `?` moves its operand (a use after `o?` is a borrow-check error).
  - `Option`/`Result` are represented as a heap box `[tag:8][payload:8]`; `None` = tag 0, `Some` = tag 1, `Ok` = tag 0, `Err` = tag 1. Supported payload types: `i32`, `bool`, `String`, `Box<i32|bool>`, `Vec<i32|bool|String>`, `&[i32|bool]`, nested `Option`/`Result`, `&T`, `()`. Other payloads (floats, tuples, structs, user enums, arrays, `Vec<Vec<_>>`) are compile errors. Equality on `Option`/`Result` is not supported.

```rust
fn read_num(s: &str) -> Result<i32, String> {
    if s == "" {
        return Err(String::from("empty"));
    }
    return Ok(42);
}

// `?` can only be used in a function returning a compatible
// `Result`/`Option` — so the fallible work goes in a helper and
// `main` handles the `Result` with a `match`.
fn run() -> Result<(), String> {
    let n = read_num("42")?;
    match n {
        0 => println!("zero"),
        _ => println!("got {}", n),
    }
    return Ok(());
}

fn main() {
    match run() {
        Ok(()) => {},
        Err(e) => println!("error: {}", e),
    }
}
```

## 7. Memory: Stack / Heap / Drop

- Local variables, parameters, fixed-size arrays: **stack**.
- `String`, `Vec<T>`, `Box<T>`: **heap**, allocated on creation, freed when the owner drops.
- Allocator v1: use libc `malloc`/`free` via syscalls, or `mmap` directly. A custom allocator comes in v2.
- No GC, no default reference counting. `Rc<T>` is a v2 idea if needed.
- Strings are UTF-8, `&str` is a slice. Indexing `s[i]` returns the `i`-th byte as a `char` (bounds-checked, runtime panic on out-of-bounds); indexing a multi-byte UTF-8 character yields its individual bytes, not a `char`.
- `Vec<T>` (Phase 5b, `T` is `i32`/`bool`/`String`) is a heap header `[len][cap]` followed by one 8-byte slot per element; `push` grows it with `realloc`, doubling capacity. Indexing bounds-checks at runtime (panic, exit 101). An unannotated `Vec::new()` defaults to `Vec<i32>`, like an integer literal defaults to `i32`; `Vec<bool>` and `Vec<String>` need an annotation. `Vec<String>` drops its elements before freeing the header.
- A slice `&[T]` (Phase 5b) is a heap `[ptr, len]` box viewing a Vec's buffer or a stack array (array slices are copied into the box — unobservable, since a borrowed array cannot be mutated). Slices are **Move** in v1, unlike Rust where `&[T]` is Copy: assigning a slice moves it, so its box is freed exactly once. `&v` / `&arr` produce a slice by default; a `&Vec<T>` value type also exists (B0c, G-29): it is a pointer to the Vec value's slot, produced when the context expects it — a `&self` / `&mut self` receiver on `Vec<T>`, a `&Vec<T>` parameter, annotation or return type — and it coerces to `&[T]` at value positions (call arguments, `let` annotations, returns, assignments). Supported slice forms: `&v`, `&arr`, `&v[a..b]`, `&arr[a..b]`, `&s[a..b]`, `&s` (reborrow). Not supported: open-ended ranges (`&v[..]`, `&v[..b]`, `&v[a..]`), inclusive ranges (`a..=b`), `&mut` slices, returning a slice borrowed from an owned Vec/array (it would dangle).
- A `HashMap<String, V>` (B0c, G-10) is a heap value, **Move** like `Vec<T>`. Keys are always `String`; values are integers, `bool` or `String`. See §8.

## 8. Modules & Minimal Standard Library (v1)

- One file = one module, `mod foo;` loads `foo.fer` from the same directory as the file that declares it (relative to the source file, never the working directory). Nested modules resolve relative to their own file. Each file is loaded at most once; a circular `mod` chain is a compile error naming the files. `pub` exports items; non-`pub` items are visible only inside their own module (a private type can still leak opaquely through a `pub` signature, but it cannot be named from another module). All modules are merged into a single flat namespace, so item names must be unique across the whole program.
- v1 stdlib (implemented as compiler builtins / runtime helpers, not Ferra source):
  - `println!`, `print!`, `panic!`
  - `format!` (B0b, see below)
  - `String`, `Vec`, `Box`, `Option`, `Result`, `HashMap<String, V>`
    (B0c, see below)
  - `std::env::args() -> Vec<String>` — the OS argv (program name first, then the arguments; arguments passed to the program follow `--` on the `ferra run` command line, e.g. `ferra run examples/wc.fer -- input.txt`).
  - `std::fs::read_to_string(path: &str) -> Result<String, String>` — reads a whole file as a `String`; on failure returns `Err("cannot open file")` or `Err("cannot read file")`.
  - `std::fs::write(path: &str, content: &str) -> Result<(), String>` (B0b) — creates or truncates the file and writes the whole content; on failure returns `Err("cannot open file")` or `Err("cannot write file")`. The content is only borrowed.
  - `std::fs::write_bytes(path: &str, bytes) -> Result<(), String>` (B0b) — writes raw bytes, where `bytes` is a `Vec<u8>` (any `Vec` of integers works — each element's low byte is written) or a `&[u8]` slice (`&v`, `&v[a..b]`). This is the form a compiler uses to write ELF output. Same `Err` messages as `write`.
  - `std::fs::set_executable(path: &str) -> Result<(), String>` (B0b) — marks a file executable (mode `0o755`); on failure returns `Err("cannot set executable")`. A compiler writes its output with `write_bytes` and then calls this.
  - String indexing: `s[i]` returns the `i`-th byte as a `char` (bounds-checked; multi-byte UTF-8 characters yield individual bytes, not a `char`). `&String` coerces to `&str`. Assigning to a byte of a `String`/`&str` is a compile error.
  - String building and methods (B0b, see below).

### String building and string methods (B0b)

- Concatenation: `String + String`, `String + &str`, `&str + String`,
  `&str + &str` all return a fresh `String` and borrow both operands
  (so `let c = a + b;` leaves `a` and `b` usable). `s += x` works for
  `x: &str` or `x: String` (the right-hand side is only read).
- `format!("...", args)` returns a `String`. The format string uses
  the same syntax as `println!`: only `{}` placeholders, with
  `{{`/`}}` escaping to literal braces; anything else in braces
  (`{:x}`, `{0}`, …) is a compile error. Arguments may be integers,
  `bool`, `String`/`&str`, or a `char` literal (which formats as the
  character itself). A `char` *variable* formats as its numeric code,
  exactly like `println!` — a `char` is an integer at IR level — so
  build a one-character string with `String::push(c)` instead.
  `format!` with no placeholders and no arguments returns a copy of
  the literal.
- `s.push_str(x: &str)` / `s.push_str(x: String)` appends in place
  (the `String` must be in a mutable place); `s.push(c: char)`
  appends one character. Both also work on a struct field
  (`p.name.push_str("…")`).
- `x.to_string() -> String` on integers, `bool`, `String` and `&str`
  (decimal for integers, `"true"`/`"false"` for `bool`). On a `char`
  *literal* it gives the one-character string; on a `char` variable
  it gives the numeric code, as with `format!`.
- Read-only methods on `String` and `&str`: `.len()` (exists),
  `.is_empty() -> bool`, `.starts_with(p: &str) -> bool`,
  `.ends_with(p: &str) -> bool`, `.contains(n: &str) -> bool`,
  `.find(n: &str) -> i32` (byte index of the first occurrence, or
  `-1`; an empty needle is found at `0`), `.trim()`,
  `.trim_start()`, `.trim_end() -> String` (ASCII whitespace:
  space, tab, newline, `0x0B`, `0x0C`, carriage return),
  `.split(sep: &str) -> Vec<String>` (empty pieces are kept, so
  `"a,".split(",")` is `["a", ""]` and `"".split(",")` is `[""]`;
  an empty separator splits into one-character strings, except that
  `"".split("")` gives an empty `Vec` rather than Rust's `["", ""]`).
- `String == &str` and `String != &str` compare by contents in
  either order (previously both were rejected).
- Known limitations (B0b): `push_str`/`push` on a `Vec<String>`
  element stores the new string but leaks the old element's buffer
  (no double free, just a leak); `.chars()` is not provided — iterate
  with `for i in 0..s.len() { let c = s[i]; … }`; `.join()`,
  `.replace()`, `.lines()` are not provided — all three are
  expressible in Ferra with `+`/`push_str` and a loop. There is no
  `String` capacity: every concatenation allocates a fresh buffer.
- No networking, regex, or JSON library in v1.

### HashMap (B0c)

- `HashMap<String, V>` is a string-keyed map with `V` an integer,
  `bool` or `String` (a single 64-bit slot per value). It is the
  builtin the Ferra compiler itself needs for its symbol tables
  (G-10). Iteration order is insertion order of live entries.
- Construction: `HashMap::new()` — the value type comes from the
  annotation or the expected type; without either it defaults to
  `HashMap<String, i32>`, like an unannotated `Vec::new()` defaults
  to `Vec<i32>`. A map is **Move**: passing it by value moves it.
- Methods:
  - `m.insert(key, value)` — `key` is `String` or `&str` (a `&str`
    key is copied into the map); `value` moves in. Replacing an
    existing key frees the old `String` value. The map must be in a
    mutable place, or behind a `&mut` reference. Returns `()`.
  - `m.get(key) -> Option<V>` — `key` is `String` or `&str` and is
    only borrowed. A `String` value is cloned into the `Some`, so
    the map keeps its own copy.
  - `m.contains(key) -> bool` — `key` is `String` or `&str`.
  - `m.remove(key) -> bool` — `true` if the key was present. The
    map must be in a mutable place, or behind a `&mut` reference.
    A removed `String` key/value is freed and its slot zeroed.
  - `m.len() -> i32` — the number of live entries.
- Maps work as `&HashMap<String, V>` / `&mut HashMap<String, V>`
  parameters and as a return type, and drop their entries when
  they go out of scope.
- Implementation (not observable, except for performance):
  a chained hash table, FNV-1a over the key bytes, power-of-two
  buckets starting at 16 and doubling at load factor 3/4, with
  tombstones for removed entries. A 1000-entry map inserts and
  looks up in well under a tenth of a second (see
  `tests/hashmap.fer`).
- Not supported: keys other than `String`; values other than
  integers / `bool` / `String` (no `Vec` or struct values); no
  iteration over a map (use `.get()` / `.contains()` with known
  keys); no `HashSet`.

### Diagnostics — codegen error locations (B0c)

- Errors from the codegen stage (IR lowering) now carry the source
  location of the enclosing statement, like type errors do:
  `error: codegen: <message> at <file>:<line>:<col>`. Errors with
  no source construct (for example a missing `fn main`) still
  print without a location. See `tests/codegen_error_loc.fer`.

## 9. ABI & Output Format

- First and only v1 target: **Linux x86-64, ELF64, System V ABI**.
- Calling convention: arguments in `rdi, rsi, rdx, rcx, r8, r9`, the rest on the stack; return value in `rax`.
- Small structs (<= 16 bytes) may be passed in registers under System V; larger structs are passed by pointer.
- `main` is the entry point; the compiler generates `_start` itself, calls `main`, then exits via syscall.
- Runtime errors: panic prints the file + line + message, then exits with code 101 (like Rust).

## 10. MVP Roadmap

**v0.1 — "it runs" (2-3 weeks at a steady pace):**
Lexer + Parser + AST + basic type checker for `i32, bool, fn, let, if, loop, println`. Codegen to x86-64 assembly. No full borrow checker yet, only simple moves. It can run `fib` and `fizzbuzz`.

**v0.2 — "really safe":**
Add `String, Vec, Box, struct, enum, &T, &mut T`, a full borrow checker, and bounds checks. Codegen emits opcodes + ELF directly, with no external assembler.

**v0.3 — "write real programs":**
Exhaustive `match`, `Result + ?`, modules, file/args reading, minimal stdlib.

**v1.0:**
`unsafe` blocks (ordinary blocks; raw pointers still unsupported),
`impl`/methods on `i32`/`bool`/`String`/`Vec<T>`/`Box<T>`, simple
generic functions (monomorphization), `trait` declarations parsed but
not implemented, basic codegen optimisation (constant folding of
integer literals in the IR).

## 11. Branding

- Name: Ferra.
- File extension: `.fer` (e.g. `main.fer`).
- Official logo: the PNG version Dat made — `ferra-logo-final.png` (geometric faceted F, steel blue-grey stem, rust-orange bars, dark navy background, white "Ferra" wordmark). Use the PNG, do not redraw it as SVG.

## 12. Open Decisions — Dat to Confirm

1. **Name:** confirmed — `Ferra`.
2. **Syntax:** keep the Rust-like syntax in this spec, or switch to a simpler Go/C-like syntax?
3. **Borrow checker v1:** agree to the simplified version (no lifetime annotations, no struct holding `&`) in section 5.5?
4. **Compiler written in Rust**, first target Linux x86-64 — ok?
