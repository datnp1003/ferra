# Ferra Language Specification — v0.1 Draft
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
- No hidden `unsafe` — raw pointers require an `unsafe { ... }` block, and the programmer takes responsibility for them
- No mutable globals

### 5.5. Lifetimes in v1 — Simplification Decision
- Inside one function: the compiler infers lifetimes, no `'a` annotations.
- Structs holding references: **forbidden in v1** (`struct Foo { r: &i32 }` is an error). To hold a reference, use an owned type (`String`, `Box`, an index, ...) or wait for v2.
- Functions returning a reference: v1 only allows returning a reference to an input parameter, following a simple rule (like Rust's lifetime elision). Complex cases are a compiler error, and the programmer must return an owned value instead.

## 6. Functions, Control Flow, Structs/Enums

- Functions: `fn name(param: Type, ...) -> ReturnType { ... }`, no return type means `()`.
- `if` is an expression: `let x = if a > b { a } else { b };`
- `match` must be exhaustive for enums, with `_` as a fallback.
- Loops: `loop { ... }`, `while cond { ... }`, `for i in 0..10 { ... }`, `break`, `continue`.
- `struct` has fields only, no methods/impl in v1 — use free functions, e.g. `fn distance(p: Point) -> f64`.
- `impl` + methods + `trait` / generics: **v2**. In v1, free functions + `match` are enough to write real programs.
- `const`: `const MAX: i32 = 100;`
- Error handling: `Result<T, E>` + the `?` operator (propagate the error), `panic("...")` for unrecoverable errors.

```rust
fn read_num(s: &str) -> Result<i32, String> {
    if s == "" {
        return Err(String::from("empty"));
    }
    return Ok(42);
}

fn main() {
    let n = read_num("42")?; // on Err, return Err immediately
    match n {
        0 => println!("zero"),
        _ => println!("got {}", n),
    }
}
```

## 7. Memory: Stack / Heap / Drop

- Local variables, parameters, fixed-size arrays: **stack**.
- `String`, `Vec<T>`, `Box<T>`: **heap**, allocated on creation, freed when the owner drops.
- Allocator v1: use libc `malloc`/`free` via syscalls, or `mmap` directly. A custom allocator comes in v2.
- No GC, no default reference counting. `Rc<T>` is a v2 idea if needed.
- Strings are UTF-8, `&str` is a slice, arbitrary byte indexing that could break UTF-8 is not allowed.

## 8. Modules & Minimal Standard Library (v1)

- One file = one module, `mod foo;` loads `foo.fer`, `pub` exports items.
- v1 stdlib contains only:
  - `println!`, `print!`, `panic!`
  - `String`, `Vec`, `Box`, `Option`, `Result`
  - Reading files / command-line args: `std::env::args()`, `std::fs::read_to_string()` — after the core is done
- No networking, regex, or JSON library in v1.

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
`unsafe`, `impl`/methods, simple generics (monomorphization), minimal `trait`s, basic codegen optimisation (simple register allocation).

## 11. Branding

- Name: Ferra.
- File extension: `.fer` (e.g. `main.fer`).
- Official logo: the PNG version Dat made — `ferra-logo-final.png` (geometric faceted F, steel blue-grey stem, rust-orange bars, dark navy background, white "Ferra" wordmark). Use the PNG, do not redraw it as SVG.

## 12. Open Decisions — Dat to Confirm

1. **Name:** confirmed — `Ferra`.
2. **Syntax:** keep the Rust-like syntax in this spec, or switch to a simpler Go/C-like syntax?
3. **Borrow checker v1:** agree to the simplified version (no lifetime annotations, no struct holding `&`) in section 5.5?
4. **Compiler written in Rust**, first target Linux x86-64 — ok?
