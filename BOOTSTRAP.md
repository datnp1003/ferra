# Ferra Bootstrap — Gap Assessment (v1.0 → self-hosting)

> Assessment only. No compiler code was changed for this document.
> Every gap below was verified against the real v1.0 compiler
> (`ferra 1.0.0`, `cargo test` 153/153 pass) by running a small
> `.fer` program through `ferra check` / `ferra run`, or by pointing
> at the exact rejecting code in `src/*.rs`.
> Verification programs: `/tmp/gaptests/g01`–`g69` (+ `rec_*`,
> `big12k.fer`, `mods/`), run on 2026-12-08. Key snippets and their
> exact error messages are quoted in the table so each gap is
> reproducible without those files.
>
> Method note: `ferra check` only lexes/parses/typechecks/
> borrow-checks — it does **not** run codegen. Several gaps below
> pass `check` and only fail at `build`/`run`, and codegen errors
> carry no file/line (see G-35).

## 1. Verified v1.0 capabilities (short)

What a Ferra program **can** already do, confirmed by `tests/`,
`examples/`, and the verification runs:

- Types: integers (`i32`/`i64`/`u8`/`u64`/… — all stored in 64-bit
  slots), `bool`, `char` (a byte value), `String`, `&str`, `&T` /
  `&mut T`, `Vec<i32|bool|String|u8>`, `Box<i32|bool>`, `&[T]`
  slices, `[T; N]` arrays, `Option<T>`, `Result<T, E>`, tuples
  **in the type checker only**.
- Ownership: moves, `Copy` for numbers/`bool`/`char`/`&T`,
  borrow checker rejects use-after-move / dangling refs / double
  `&mut` with located errors. Shadowing works; `let mut x: i32;`
  deferred init works (g59).
- Control flow: `if`/`else if`/expression-`if`, `loop`/`while`/
  `for i in a..b`, `for x in vec|slice|array`, `break`/`continue`,
  `return`, `&&`/`||`, bitwise `& | ^ << >>` (g30), `as` casts
  (g50), integer arithmetic and comparisons, `==`/`!=` on most
  types, `print!`/`println!` with multiple `{}` args (g18),
  `panic!` with format args (g49).
- `match`: exhaustive on integers (needs `_`), `bool`, `Option`,
  `Result`; `?` on `Option`/`Result` with matching enclosing
  return type; `const` with constant-folded expressions (g55).
- Functions: recursion (fib works), generic free functions
  (incl. two type params, g37), `impl` methods on `i32`/`bool`/
  `String`/`Vec<T>`/`Box<T>` by value and `&self` (except the
  `Vec` `&self` bug, G-29), `unsafe {}` as ordinary block.
- Modules: `mod foo;` loads `foo.fer` from the declaring file's
  directory, nested `mod` resolves relative to its own file
  (`src/modules.rs`, unit test
  `nested_module_resolves_relative_to_its_own_dir`), `pub` /
  private visibility, cycle + missing-module errors. All modules
  merge into **one flat namespace** (duplicate names rejected).
- Stdlib: `std::env::args() -> Vec<String>`,
  `std::fs::read_to_string(&str) -> Result<String, String>`,
  `String::from`, `Vec::new` / `vec![...]` / `.push()` / `.len()`,
  `Box::new`, string byte indexing `s[i] -> char`, `&String` → `&str`
  coercion, `Option<Vec<i32>>` match (g44), `for` over
  `Vec<String>` (g43).
- Scale: an 18,004-line generated program (3,000 fns + calls)
  compiles and runs in ~0.14 s total (big12k.fer); a 5,000-term
  expression and 200-deep nested blocks parse and check fine.
  Recursion works to ~50,000 frames (see G-34).

## 2. Gap table

Severity: **blocker** = bootstrap cannot proceed without it (in B0
or earlier); **workaround** = the Ferra rewrite can route around it,
at a cost; **nice-to-have** = not needed for bootstrap.

| # | Gap | Where verified (test / error / src) | Severity | Workaround if any |
|---|---|---|---|---|
| G-01 | Struct values cannot be built or used in codegen (literals, field access, passing/returning) | g14: `Point { x: 3, y: 4 }; p.x` → `check` ok, `run`: `error: codegen: struct literal 'Point' is not supported in codegen v0.1` (`src/ir.rs`, `NOT_SUPPORTED`) | **blocker** | None — the compiler's AST *is* structs (`src/ast.rs`: ~18 struct/enum defs; ~82 struct/enum defs across `src/`). Free functions cannot substitute for struct values. |
| G-02 | User enums cannot be constructed or matched in codegen — even plain field-less enums | g15 `Shape::Circle(5)` → `error: codegen: 'Shape::Circle' (enum variant) is not supported in codegen v0.1`; g48 `Color::Red` → `error: codegen: identifier 'Color::Red' is not a variable or constant; bare enum variants other than 'None' are not supported in codegen v0.1` | **blocker** | None — `Expr`/`Stmt`/`Type`/`BinOp` are enums; the whole compiler is one big `match` on enums. |
| G-03 | Generic structs parse but cannot be used as a type | g01: `struct Pair<T> { a: T, b: T }` + `let p: Pair<i32>` → `error: generic struct 'Pair' is parsed but not supported in v1.0: struct values cannot be built or passed in codegen; use a concrete type instead at …:1:1` | **blocker** | Hand-specialize every generic struct (e.g. `VecI32`, `VecString`…) — mechanical but multiplies code; or avoid generics in the Ferra rewrite entirely. |
| G-04 | No traits; `impl Trait for Type` is an error | g03: `trait Greet {…} impl Greet for i32 {…}` → `error: impl of trait 'Greet' for 'i32' is not supported in v1.0: traits are parsed but not implemented` (`src/expand.rs:78`) | workaround | The Rust compiler itself defines **no** custom traits and uses no `dyn` (verified by grep); its 7 `Display` impls (`src/ir.rs`, `src/typecheck.rs`, `src/lexer.rs`, `src/parser.rs`, `src/borrowck.rs`) are only for error/IR pretty-printing — replace with free functions (`fn ty_to_string(t: &Ty) -> String`, as `src/ast.rs: type_to_string` already does). No trait machinery needed for B1–B5. |
| G-05 | No closures (`|x| …`) | g05: `let f = \|x: i32\| x + 1;` → `error: expected expression, found '\|' at 1:21` (lexer has `TokenKind::Pipe` but only as `BitOr`, `src/lexer.rs:409`, `src/parser.rs:998`) | workaround | Restructure to named functions + explicit loops. Costly: the Rust code uses closures in 155 `.iter()` / 68 `.map()` / 47 `.any()` / 40 `.collect()` / 12 `.filter()` call sites — each becomes a hand-written loop. |
| G-06 | No function pointers / `fn` types; no dynamic dispatch | g06: `let f: fn(i32) -> i32 = inc;` → `error: expected type, found 'fn' at 2:20` | workaround | Same as G-05: no callbacks; pass behaviour via enums + `match`, or duplicate code per call site. No `dyn` is used in `src/`, so no true dynamic dispatch is needed. |
| G-07 | No file writing: `std::fs::write` does not exist | g07: `std::fs::write("out.txt", "hi")` → `error: unknown function 'std::fs::write' at …:1:1`. Only `std::fs::read_to_string` exists (`src/codegen.rs:998` `ferra_read_to_string`; no write helper in the helper list at `src/codegen.rs:1169`) | **blocker** | None — the compiler's whole job is to *write* the output executable (`src/main.rs` uses `fs::write` for the ELF bytes and the `.s` file). B0 must add `std::fs::write(path, bytes)` plus a way to mark the output executable (`main.rs` uses `fs::set_permissions` `0o755`; Ferra has no chmod). |
| G-08 | No string concatenation: `String + String` and `String + &str` both fail; no `push_str`, no `+=` on `String` | g08: `a + "!"` → `error: cannot apply '+' to values of types 'String' and '&str'`; g39 `String + String` → `error: cannot apply '+' to values of type 'String'; only numbers support arithmetic`; g09 `s += "!"` passes `check` but `run` fails: `error: codegen: compound assignment is only supported on integers in codegen v0.1, not 'String'` | **blocker** | None in-language. String building is the compiler's core output operation: error messages, `type_to_string`, mangled names (`src/ast.rs: type_mangle`), IR/ASM text, ELF bytes. B0 must add `+`/`push_str` for `String` (or a `String::push_str` / `format!`, see G-17). |
| G-09 | No `format!` macro (string formatting beyond `println!`) | g23: `format!("x={}", 42)` → `error: unknown macro 'format!'`. Only `println!`/`print!`/`panic!` accept `{}`. | **blocker** | Same as G-08: every diagnostic and every generated name needs formatting. B0 must add `format!` (or `String` concat + an int→string conversion; `println!("{}", i)` already prints ints, but there is no `i32.to_string()`). |
| G-10 | No `HashMap` / hash map / associative array | No such type in the language; `src/` uses `HashMap`/`HashSet`/`BTreeMap` on 114 lines (typecheck 42, ir 28, borrowck 17, elf 9, expand 9, modules 5, ast 2, parser 2) — symbol tables, `var_types`, `visibility`, label maps, dedup sets. | **blocker** | Implement a hash map **in Ferra** on top of `Vec` once B0 provides string hashing / string equality (both doable with integer arithmetic over `s[i]` bytes) — but a std `HashMap<K, V>` in B0 would be far cheaper. Either way the Ferra compiler cannot be written without *some* map. |
| G-11 | No tuples in codegen | g12: `let t = (1, 2); t.0` → `check` ok, `run`: `error: codegen: tuples are not supported in codegen v0.1`. Tuples typecheck only. | **blocker** | After G-01 (structs), small structs substitute for tuples. Before that, no multi-value return at all — use `&mut` out-params. The Rust code returns tuples pervasively (e.g. `(temp, type)` pairs in `ir.rs`); the Ferra rewrite must either wait for structs or thread out-params everywhere. |
| G-12 | No floats (`f32`/`f64`) in codegen | g13: `let x: f64 = 1.5;` → `check` ok, `run`: `error: codegen: type 'f64' (floating point) is not supported in codegen v0.1; integers and bool only` | nice-to-have | The compiler never uses floats (no float literal/operation in `src/` outside the lexer). Skip. |
| G-13 | No `Vec<Vec<T>>`, no `Vec<Box<T>>`, no `Box<String>` | g10 `Vec<Vec<i32>>` → `check` ok, `run`: `error: codegen: type 'Vec<Vec<int>>' is not supported in codegen v0.1 (Phase 7 supports 'Vec<i32>', 'Vec<bool>' and 'Vec<String>' only)`; g24 `Vec<Box<i32>>` → same error; g41 `Box<String>` → `error: codegen: 'Box::new' with a value of type 'String' is not supported in codegen v0.1 (Phase 5a supports 'Box<i32>' and 'Box<bool>' only)` | workaround | Flatten nested vecs into one `Vec` + index ranges, or wrap elements in a struct (needs G-01). Note `src/` itself uses `Vec<Vec<i32>>` 5× and `Vec<Vec<_>>` 2×. |
| G-14 | No `&mut` slices; no `&mut v[i]`; no `&Vec<T>` type | g21 `&mut [i32]` → `error: codegen: '&mut [T]' is not supported in Phase 5b; index the Vec or array directly` (`src/ir.rs:2676`); `&mut v[i]` rejected at `src/ir.rs:2636` | workaround | Index the `Vec`/array directly (the error message's own advice). The Ferra rewrite can live without `&mut` slices. |
| G-15 | No `String` methods: `contains`, `split`, `starts_with`, `ends_with`, `trim`, `chars`, `lines`, `replace`, `join`… — only `.len()` and `.push()` exist as builtins | g22 `s.contains("ell")` → `error: no method 'contains' for this type; v1.0 methods come from 'impl' blocks … (plus '.len()' and '.push()')`; g27 `s.split(",")` → same. `src/` uses `.contains` 130×, `.join` 62×, `.find` 12×, `.push_str` 7×, `.split_once` 6×, `.ends_with` 4×, `.chars` 4×, `.starts_with` 2×, `.split` 2×, `.replace` 1×, `.lines` 1×, `.to_string` 138×. | **blocker** | Implement them **in Ferra** (stdlib written in Ferra) once G-08/G-09 give string building + `s[i]` byte indexing (already works) + `char` comparison (works, g62). The lexer especially needs `chars`-style classification; that is implementable with `c >= 'a' && c <= 'z'` comparisons. |
| G-16 | Unsigned integers have no unsigned semantics: all ints are signed 64-bit slots | g16: `u64::MAX` prints as `-1`; g32: `u64::MAX > 5u64` is **false** (`small`) and `u64::MAX + 1 == 0` (wraps at 64 bits, fine); g46/g69: `255u8 + 1u8 == 256`, `i32::MAX + 1 == 2147483648` — no truncation to 8/16/32 bits. Printing goes through a single signed helper (`src/codegen.rs:584` `ferra_write_i64`, `PrintKind::Int` at `:430`). | workaround | Avoid values ≥ 2⁶³ and never rely on truncation or unsigned ordering. ELF emission uses `u64` addresses/offsets/sizes — all far below 2⁶³ in practice, so this is survivable; but every `usize`/`u64` print in diagnostics will be wrong for large values, and `u8` byte values must be masked by hand (`x & 0xFF`) when building ELF bytes. B0 should add unsigned compare/print. |
| G-17 | Format placeholders beyond `{}` unsupported (`{:x}`, `{:?}`, `{:.2}`…) | g19: `println!("{:x}", 255)` → `error: codegen: unsupported format placeholder in codegen v0.1; only '{}' and '{{'/'}}' are supported` (`src/ir.rs:4290`) | nice-to-have | Only `{}` is needed for bootstrap; hex/debug formatting can be hand-rolled in Ferra. |
| G-18 | `char` prints as its numeric code; no `char` → `String` conversion; no char arithmetic | g20: `println!("{}", 'a')` prints `97`, `s[0]` prints `97`; g40 `'a' + 1` → `error: cannot apply '+' to values of types 'char' and 'i32'`. | workaround | Treat `char` as a byte (`u8`) everywhere; build strings byte-by-byte once G-08 exists (needs a `String::push(c: char)`-style primitive in B0, or `String::from` on a 1-char `&str`). |
| G-19 | No string patterns in `match`; no matching on `&str`/`String` | g25: `match s { "a" => … }` → `error: expected pattern, found string "a" at 1:50` (parser `Pattern` has no string literal, `src/ast.rs`) | workaround | `if s == "…" { } else if …` chains — `String == String` and `String == &str` both work (g64/g67, `tests/heap_string.fer`). Verbose but sufficient for a lexer/parser. |
| G-20 | No sorting in stdlib (`.sort()` unknown) | g26: `v.sort()` → `error: no method 'sort' for this type…`. `src/` uses sorting once (`src/ir.rs:1434` `sort_by_key` for temp allocation). | workaround | Implement a sort **in Ferra** (insertion/quicksort over `Vec<i32>`); the one use in `src/` is an optimisation aid, not load-bearing. |
| G-21 | No `eprintln!` (stderr printing) | g28: `eprintln!("oops")` → `error: unknown macro 'eprintln!'`. Only `panic!` writes to stderr. | workaround | B0 should add `eprintln!` (or a stderr `print!`); the Ferra compiler must report errors on stderr and exit non-zero — `main() -> i32` already gives the exit code. Until then, errors can go to stdout (wrong stream, but functional) or via `panic!` (exit 101, wrong code). |
| G-22 | No match guards | g33: `Some(x) if x > 3 => …` → `error: expected '=>', found 'if' at 1:61` | workaround | Bind then `if` inside the arm body. |
| G-23 | `loop` is not a value; `break <value>` unsupported | g34: `let x = loop { break 42; };` → `error: codegen: cannot print a '()' value with '{}'` (the loop evaluates to `()`) | workaround | Use a `let mut` variable assigned before `break`. |
| G-24 | User enums cannot be `Option`/`Result` payloads (only `i32`/`bool`/`String`/`Box<i32|bool>`/`Vec<…>`/`&[T]`/nested `Option`/`Result`/`&T`/`()` per SPEC §6) | g35: `Result<i32, MyErr>` → `error: codegen: type 'MyErr' (struct/enum) is not supported in codegen v0.1; only i32/i64, bool, &str and String values are supported` | **blocker** | Follows from G-02: once user enums work in codegen, error enums work. Until then, errors must be `String` (`Result<T, String>` already works). |
| G-25 | No `mut` parameters | g38: `fn inc(mut x: i32)` → `error: expected identifier, found 'mut' at 1:8` | workaround | Copy the parameter into a `let mut` local first line. |
| G-26 | No `String` slicing: `&s[a..b]` rejected despite SPEC §7 claiming it | g52 `&s[1..3]` on `String` and g53 on `&str` both → `error: string index must be an integer, found 'Range<i32>'` (`src/typecheck.rs:1431`); `src/ir.rs:2657` even has the lowering code for `&s[a..b]`, but typechecking rejects it first. SPEC-vs-reality bug. | workaround | Slice via explicit index loop + string building (needs G-08), or keep `&str` borrows of the whole string plus start/len pairs. |
| G-27 | No hierarchical module paths (`mod a::b;`) | g47: `mod sub::helper;` → `error: expected ';', found '::' at 1:8`. Modules are flat files in one directory; dotted names exist only as the *recorded* module path (`sub::inner`). | workaround | Put all compiler files in one directory and prefix item names by module (`lex_…`, `tc_…`, `bc_…`, `ir_…`, `cg_…`, `elf_…`) — required anyway because item names must be globally unique (verified: duplicate `dup()` across two modules → `error: duplicate definition of 'dup'`). |
| G-28 | No `for` over `String` / no string iteration | g63: `for c in s` → `error: cannot iterate over 'String'; only ranges, arrays, slices and 'Vec<T>' are iterable` | workaround | `for i in 0..s.len() { let c = s[i]; … }` — byte indexing already works. |
| G-29 | `&self` / `&mut self` methods on `Vec<T>` are broken (v1.0 bug) | g60: `impl Vec<i32> { fn first(&self) -> i32 { self[0] } }` → `error: argument to '__method_Vec_i32_first' has wrong type: expected '&Vec<i32>', found '&[i32]'`. Root cause: `src/expand.rs:379` autoref wraps the receiver in `&recv`, but the type checker has no `&Vec<T>` value type — `&v` always produces `&[T]` (SPEC §7) — so the generated call never typechecks. `&self` works on `i32`/`bool`/`String`/`Box` (see `tests/impl_methods.fer`, which only uses by-value `self` for `Vec`). | workaround | Use by-value `self` methods on `Vec` (as the existing test does), or free functions taking `&[T]`. B0 should fix the autoref/type mismatch. |
| G-30 | `String != &str` rejected while `String == &str` and `String != String` work | g64: `a != "y"` (`String` vs `&str`) → `error: cannot compare 'String' with '&str' using '!='`; g67 `String != String` works fine. Asymmetry bug. | workaround | Compare `String` with `String` only, or use `==` + `!`. |
| G-31 | No `i32::MIN` literal: `-2147483648` is out of range | g42: `let x: i32 = -2147483648;` → `error: integer literal '2147483648' is out of range for 'i32'` (unary minus applies after the literal is range-checked). | nice-to-have | Write it as an expression: `0 - 2147483647 - 1` (g58, works, prints `-2147483648`). |
| G-32 | Method names must be globally unique across all `impl` blocks | g56: `dbl` on both `i32` and `bool` → `error: method 'dbl' is defined in more than one 'impl' block; v1.0 requires method names to be unique across all 'impl' blocks` | workaround | Prefix method names by type (`i32_dbl`, …) — same discipline as G-27. |
| G-33 | Deep recursion in compiled programs segfaults (no stack-overflow diagnostic) | g31: `count(100000)` → `error: program terminated by a signal` (segfault, no message); 50,000 frames OK, 75,000 crashes. Limit is between 50k–75k frames for a trivial function (default 8 MB stack). | workaround | The Ferra compiler's own recursion (recursive-descent parser, recursive type/borrow passes) is shallow per input construct, not per input size — 200-deep nesting and 5,000-term expressions check fine — so this mainly bites *user* programs, not the compiler. Mitigation: keep the Ferra compiler's recursion shallow (iterative where cheap); a stack-probe/growth feature is a later phase. |
| G-34 | Integer literal suffixes work, but `i32`/`i64`/`u64` are all the same 64-bit slot (see G-16) | g16/g46/g69 (above). | — | Covered by G-16. |
| G-35 | `ferra check` passes programs that cannot compile, and codegen errors have no line numbers | g12–g15, g09, g10, g13, g24, g41: `check` prints `ok: parsed N items, typechecked ok, borrowchecked ok`, `run`/`build` then fails with `error: codegen: <message>` — no `file:line:col` (compare typecheck errors, which are located). `src/main.rs`: `ir::lower` errors are formatted as `format!("error: codegen: {e}")` with no location. | workaround | For bootstrap debugging this is painful: a Ferra compiler that miscompiles its own source will report *where* only if B0 threads line info through `ir::lower` (the AST already carries `line`/`col` on every node, `src/ast.rs`). B0 should attach the source location to IR errors. Until then, bisect by `ferra check` + incremental builds. |
| G-36 | No iterator adapters (`.map`, `.filter`, `.collect`, `.iter`, `.any`, `.enumerate`, `.zip`…) | No such methods exist; `src/` uses `.iter` 155×, `.map` 68×, `.any` 47×, `.collect` 40×, `.zip`/`.enumerate`/`.cloned` 17× each, `.filter` 12×, `.copied` 6×, `.all` 4×, `.position` 2×, `.flat_map` 1×. | workaround | Same as G-05: hand-written `for` loops. This is the single largest source of code-size inflation in the Ferra rewrite (estimate +30–50% lines vs the Rust original). |
| G-37 | No `Vec::new()` type inference without annotation in some positions; `Box` element types restricted | `Vec::new()` defaults to `Vec<i32>` (g68 works with `mut`); `Vec<String>` needs an annotation (`SPEC §7`). `Box` is `i32`/`bool` only (G-13). | workaround | Annotate. |
| G-38 | No `const` of composite types; `const` only for scalar expressions | `const GREETING: &str = "hi"` works (g36); `const X: i32 = 1 + 2 * 3` folds (g55). No `const` arrays/vecs/structs (structs don't exist in codegen anyway, G-01). | nice-to-have | Use `fn` accessors or literals at use sites. |

**Gap count: 38 verified gaps** (G-01–G-38), of which **10 blockers**
(G-01, G-02, G-03, G-07, G-08, G-09, G-10, G-11, G-15, G-24),
**21 workarounds**, **7 nice-to-have**.
Two of the blockers (G-11 tuples, G-24 error enums) are consequences
of G-01/G-02 and fall away once struct/enum codegen lands.

### What the Rust compiler uses that Ferra lacks — construct map

Counts are from `grep` over `src/*.rs` (v1.0, ~19,900 lines total):

| Rust construct in `src/` | Ferra v1.0 equivalent | Status |
|---|---|---|
| `HashMap<K, V>` / `HashSet` (114 lines) | none | G-10 blocker |
| `format!` / `println!` / `eprintln!` (~570 uses) | `println!`/`print!`/`panic!` only, `{}` only | G-09 blocker, G-17/G-21 |
| `String` methods (`.to_string` 138, `.contains` 130, `.join` 62, `.as_str` 35, `.find` 12, `.push_str` 7, `.split_once` 6, …) | `.len()` only | G-15 blocker |
| Iterator adapters (`.iter` 155, `.map` 68, `.any` 47, `.collect` 40, …) | `for` loops only | G-36 workaround |
| Closures (`\|…\|`) | none | G-05 workaround |
| `fn` pointers / `dyn` | none / not used in `src/` | G-06 workaround |
| Traits (`Display` ×7, `Error` ×1) | `trait` parses, no effect | G-04 workaround |
| `Result<T, E>` with custom error enums | `Result<T, String>` only in codegen | G-24 blocker (via G-02) |
| Tuples as return values | none in codegen | G-11 blocker |
| `Vec<Vec<T>>` (7 uses), `Vec<Box<T>>` | none | G-13 workaround |
| `fs::write` / `set_permissions(0o755)` | none | G-07 blocker |
| `std::process::Command` (spawn `as`/`ld`) | none | Not needed: the default direct-ELF path spawns nothing (`src/main.rs` `build_program`); the `--emit-asm` path can simply be dropped in the Ferra rewrite. |
| `std::env::args`, `fs::read_to_string` | both exist | OK |
| `unwrap()` / `expect()` / `panic!` (~900 uses, mostly `writeln!(…).unwrap()` in the asm emitter, `src/codegen.rs` 677) | `panic!` exists; no `Result::unwrap` | Workaround: `match` on every `Result` (verbose), or B0 adds `.unwrap()` / `?` already covers propagation. |
| `sort` / `sort_by_key` (1 use, `src/ir.rs:1434`) | none | G-20 workaround |
| `u64`/`usize` arithmetic, addresses, hashes | same names, signed semantics | G-16 workaround |
| Structs (~82 defs) / enums (`Expr`, `Stmt`, `Type`, `BinOp`, `IrInstr`, …) | parse + typecheck only | G-01/G-02 blockers |
| `char` classification (`.is_ascii_alphabetic()`, etc.) | `char` compare only | G-15/G-18 workaround |

## 3. Phased bootstrap plan

### Phase B0 — Gap-fill in the Rust compiler (Ferra v1.1)
*Goal: the smallest Ferra that can express the compiler itself.
Work happens in Rust, in this repo. No Ferra code yet.*

Must-have (blockers from §2):
1. **Struct codegen** (G-01): stack layout for struct values,
   field access, struct literals, passing/returning (System V:
   ≤16-byte structs in registers, larger by pointer — SPEC §9
   already promises this).
2. **User-enum codegen** (G-02, G-24): tag + payload layout
   (reuse the `Option`/`Result` heap-box scheme or a stack
   tagged union), variant construction, `match` on variants with
   payload bindings (nested/tuple patterns already partially
   rejected in `src/ir.rs:3332` — extend or document limits).
3. **Generic structs** (G-03): monomorphize like generic fns.
4. **`String` building** (G-08, G-09): `String + String`/`+ &str`,
   `push_str`, `format!`, int→`String` (`to_string`); `char`
   push (G-18).
5. **File writing** (G-07): `std::fs::write(path, bytes)` where
   bytes is `Vec<u8>` (works, g61) or `&[u8]`; executable bit on
   the output (builtin or `fs::write` with mode).
6. **A map type** (G-10): either a std `HashMap<K, V>` builtin
   (string keys at minimum) or a Ferra-stdlib map over `Vec`
   with a provided string hash. Builtin is less work overall.
7. **String methods, minimal set** (G-15): `contains`,
   `starts_with`, `ends_with`, `split` (→ `Vec<String>`),
   `trim`, `find`, `chars`-equivalent iteration via `s[i]` is
   already there. These can be Ferra-stdlib functions once (4)
   exists, rather than Rust builtins.
8. **Tuples in codegen** (G-11) — or defer and use structs
   (then it is free once (1) lands; prefer structs, skip tuples
   if time is short).
9. **`&self` on `Vec` fix** (G-29) + **codegen error locations**
   (G-35): thread the AST `line` through `ir::lower` so a
   miscompile of the Ferra compiler reports *where*.

Should-have (cheap, removes whole workaround classes):
- Unsigned compare/print for `u64`/`usize` (G-16); `eprintln!`
  (G-21); `Vec<Vec<T>>` / `Vec<Box<T>>` / `Box<String>` (G-13);
  match guards (G-22); `&s[a..b]` actually working (G-26);
  `mut` params (G-25).

Explicitly **not** in B0: floats (G-12), closures/fn pointers
(G-05/G-06 — restructure instead), traits (G-04), `format!`
specifiers (G-17), `sort` (write it in Ferra), iterator adapters
(G-36 — write loops).

*Rough size: ~3,000–5,000 lines of new Rust (struct/enum codegen
is the bulk; string/file/map builtins are small), plus tests.
Estimate 4–8 weeks at the v1.0 pace. Gate: every B0 feature has
a `tests/*.fer` end-to-end test, and `cargo test` stays green.*

### Phase B1 — Lexer + parser in Ferra
*Goal: a Ferra program that reads a `.fer` file and prints its AST
(or a token stream), compiled by the Rust compiler.*

- Port `src/lexer.rs` (486 lines) and `src/parser.rs` (1,837
  lines) to Ferra: `lexer.fer`, `parser.fer`, plus a shared
  `ast.fer` defining `Token`, `Expr`, `Stmt`, `Type`, … as
  structs/enums (needs B0 struct/enum/generic-struct support).
- Needs from B0: structs, enums, `Vec<Vec<T>>` or flattened
  token stream, string building, `format!`/error strings,
  `HashMap` or a keyword table (can be a `match` on `&str` —
  G-19 workaround), `std::fs::read_to_string` (already exists),
  char classification via comparisons.
- Verification: the Ferra lexer/parser output must match the Rust
  one's `--dump-ast` on all of `tests/*.fer` + `examples/*.fer`.
- *Rough size: ~2,500–3,500 lines of Ferra. Estimate 2–3 weeks.*

### Phase B2 — Type checker + borrow checker in Ferra
*Goal: `ferra check` reimplemented in Ferra.*

- Port `src/typecheck.rs` (3,438 lines), `src/borrowck.rs`
  (3,587 lines), `src/expand.rs` (462 lines, method desugar +
  trait rejection), `src/modules.rs` (272 lines).
- Needs from B0/B1: `HashMap` (symbol tables are `HashMap`s
  everywhere), `Result<T, String>` error propagation with `?`
  (works), string building for diagnostics, `Vec<String>`,
  sorting not needed.
- Hardest part: the borrow checker is the largest single
  component and the most stateful (loan sets, scopes); expect
  this phase to surface missing B0 pieces (e.g. a `HashSet`).
- Verification: the Ferra checker must accept exactly the same
  programs as the Rust checker — run both over `tests/*.fer`,
  `tests/type_errors/*`, `tests/ownership_errors/*`, and a
  corpus of generated valid/invalid programs; outputs (accept /
  exact error message) must agree.
- *Rough size: ~7,500–9,500 lines of Ferra. Estimate 4–6 weeks.*

### Phase B3 — IR + codegen + ELF in Ferra
*Goal: a Ferra program that lowers a checked AST to machine code
and writes a Linux ELF executable.*

- Port `src/ir.rs` (4,879 lines), `src/codegen.rs` (1,256 lines,
  the `--emit-asm` path can be dropped — keep only direct ELF),
  `src/elf.rs` (1,798 lines).
- Needs from B0: `Vec<u8>` byte buffers (works, g61) +
  `std::fs::write` (G-07) + executable bit; unsigned arithmetic
  for addresses/offsets (G-16 — values stay < 2⁶³); byte-level
  emission (`emit_u8/u32/u64`, little-endian — all plain integer
  ops, which work); `String` building for the assembly path is
  dropped with `--emit-asm`.
- Verification: byte-identical ELF output vs the Rust compiler
  for a fixed corpus (fib, fizzbuzz, wc, heap tests) — or at
  least identical observable behaviour (stdout/exit code) plus
  a diff of `--dump-ir` text.
- *Rough size: ~8,000–10,000 lines of Ferra. Estimate 4–6 weeks.*

### Phase B4 — Stage-1 compile
*Goal: the Ferra compiler compiled by the Rust compiler, compiling
real programs.*

- Port `src/main.rs` (911 lines: CLI, `build`/`run`/`check`,
  flags, exit codes) to Ferra as `main.fer`; wire B1+B2+B3
  together behind the same command-line interface.
- Build it with the Rust compiler → `ferra-stage1` binary.
- Verification: stage-1 must build and run every program in
  `tests/` + `examples/` with identical output to the Rust
  compiler; `cargo test`-equivalent end-to-end suite run
  through stage-1.
- *Rough size: ~800–1,200 lines of Ferra + harness scripts.
  Estimate 1–2 weeks (mostly debugging; the code is small).*

### Phase B5 — Stage-2 self-compile + verification
*Goal: the compiler compiles itself, and the result is trustworthy.*

1. Run `ferra-stage1` on the Ferra compiler sources → `ferra-stage2`.
2. Run `ferra-stage2` on the same sources → `ferra-stage3`.
3. **Verification gates:**
   - `ferra-stage2` and `ferra-stage3` are byte-identical
     (deterministic codegen; if not byte-identical, diff the
     IR dumps and fix nondeterminism — `HashMap` iteration
     order is the classic culprit, so B0's map must iterate in
     insertion order or the compiler must sort before emitting).
   - The full end-to-end suite (`cargo test` corpus, rebuilt
     through stage-2) passes.
   - `ferra-stage2` compiles Ferra v1.0's own test programs
     (`tests/*.fer`, `examples/*.fer`) with identical output.
   - A "poison" check: stage-2 built from a *modified* Ferra
     source (e.g. one extra `println!` in the lexer) must
     produce a stage-3 that behaves differently in exactly
     that way — proving the binary really comes from the source
     it claims.
4. After the gates pass, the Rust compiler becomes the
   bootstrap seed only; day-to-day development moves to Ferra.
- *Rough size: harness + fixes only, ~500 lines of scripts/tests.
  Estimate 1–3 weeks (dominated by chasing nondeterminism and
  stage-1 bugs found only at this scale).*

**Total estimate: ~19,000–24,000 lines of Ferra** (vs ~19,900 lines
of Rust today; the Ferra version runs longer because loops replace
iterators/closures and every `Result` needs an explicit `match`),
**plus ~3,000–5,000 lines of Rust in B0. Roughly 16–26 weeks**
at the pace Phases 0–8 were built (one day, 2026-12-08 — but that
was a single intensive session; a sustainable pace is slower).

## 4. Open questions / risks

1. **Determinism of codegen (B5 gate).** The Rust compiler uses
   `HashMap` iteration in several places; if B0's map (or the
   Ferra rewrite's map) iterates in hash order, stage-2/stage-3
   binaries will differ run to run. Decide in B0: insertion-ordered
   map, or sort keys before every emission that affects output.
   (Risk: high — this is the classic bootstrap trap.)
2. **How much of B0 is really minimal?** G-10 (HashMap) could be
   done as Ferra-stdlib instead of a Rust builtin, and G-15
   (string methods) as Ferra-stdlib — but both need G-08 first.
   If B0 slips, B1 can start with a `Vec`-of-pairs map and a
   hand-rolled keyword `match`, and swap in the real map later.
   Decide per-feature: builtin vs Ferra-stdlib, before B0 starts.
3. **Struct/enum ABI decisions in B0 are load-bearing.** The
   layout chosen for struct values and enum payloads in B0 is
   what the Ferra compiler will itself be compiled with; changing
   it later means re-bootstrapping. Get the ABI right in B0
   (follow SPEC §9: ≤16-byte structs in registers, larger by
   pointer; tag+payload for enums) and freeze it before B1.
4. **Recursion depth (G-33).** The Ferra compiler recurses in
   the parser and in `type_to_string`-style helpers. Input
   programs for the compiler are wide, not deep, so this is
   probably fine — but a pathological `.fer` file (10,000-deep
   nesting) could segfault stage-1. Consider a nesting-depth
   limit with a clean error in B1.
5. **Error-message fidelity as a test oracle (B2).** B2's
   verification compares error *messages* between the Rust and
   Ferra checkers. That requires the Ferra rewrite to reproduce
   messages byte-for-byte, including `file:line:col`. Worth it
   (it is the strongest available oracle), but it makes B2
   slower than a behaviour-only check.
6. **No floats, no threads, no `unsafe` that works.** None of
   these block bootstrap (the compiler uses none of them), but
   they bound what the self-hosted compiler can ever do without
   further B0-style gap-fills — e.g. a future parallel compiler
   or a float constant folder needs new work.
7. **The `--emit-asm` path.** The Ferra rewrite drops it (no
   process spawning in Ferra, G-07 note). That removes the only
   human-readable codegen output. Keep `--dump-ir` (IR text is
   printable with `println!`) as the debugging surface, and make
   sure B3's IR dump matches the Rust one.
8. **Single flat module namespace (G-27).** A ~20k-line compiler
   in one directory with globally-unique item names is workable
   but brittle: every helper needs a module prefix, and a name
   clash is a compile error, not a warning. If this becomes
   painful in B1, consider adding real namespaced modules
   (`a::b`) to B0 instead of living with prefixes.
9. **Performance of the stage-1 compiler.** The Rust compiler
   builds an 18k-line program in ~0.14 s; the Ferra compiler's
   speed is unknown (no optimiser beyond constant folding, and
   `Vec`-of-pairs maps would be O(n) lookups). If stage-1 is
   10–100× slower, self-compilation is still tolerable (seconds
   to a minute); if it is worse, B0 needs a real `HashMap`
   rather than a Ferra-stdlib one. Measure in B4.
10. **What "done" means.** B5's byte-identical stage-2/stage-3
    gate is the definition of done. Anything weaker (e.g.
    "stage-2 runs the test suite") leaves open the possibility
    that stage-2 was silently miscompiled. Do not declare
    bootstrap complete without the byte-identity check.

---

## Appendix: B0a ABI — struct / enum / tuple values (2026-12-08)

Implemented by subagent B0a in the Rust compiler (v1.0 + B0a). This
ABI is load-bearing for the Ferra rewrite: keep it simple and
deterministic, and do not change it without updating this note and
the code comments in `src/ir.rs`, `src/codegen.rs`, `src/elf.rs`.

- **Layout.** A struct/tuple value occupies N consecutive 64-bit
  stack slots, fields in declaration order, nested structs/tuples/
  arrays flattened in place. Field `i` is slot `base + i` (after
  summing the `slot_count` of the preceding fields). No padding:
  every field is 8-byte aligned. `slot_count`: scalar = 1, array =
  n x element, struct/tuple = sum of fields, user enum = 1.
- **Stack slots grow down.** Slot `t` lives at `-8*(t+1)(%rbp)`,
  so the slot *after* the base slot is 8 bytes *below* it in
  memory. Any pointer-based access to field/slot `i` therefore
  uses a **negative** byte offset `-8*i` from the base slot's
  address (`LoadOff`/`StoreOff`). (An early B0a build used `+8*i`
  and returned garbage for every field past the first; the
  negative-offset rule is the fix.)
- **Arguments.** Struct/tuple arguments are passed **by pointer**:
  the caller passes the address of the argument's base slot
  (`AddrOf`) as a single 64-bit argument in the normal
  register/stack positions; the callee copies the fields out of
  the caller's slots into its own multi-slot parameter slots at
  function entry.
- **Returns.** A struct/tuple return uses a hidden **out-pointer**:
  the caller allocates the result slots and passes their base
  address as an extra **last** argument (after all declared
  arguments, so declared argument positions are unchanged); the
  callee stores each result slot through that pointer before
  returning (`%rax` is ignored / 0). In the IR this is
  `IrFn.ret_ptr_temp: Option<Temp>`; both emitters load it from
  argument position `params.len()`.
- **User enums.** One 64-bit slot holding a pointer to a heap box
  `[tag:8][payload slots...]`; tag = variant index in declaration
  order (0-based); payload = variant fields flattened in order;
  box size = `8 * (1 + max_payload_slots)` bytes. Unit variants
  have no payload slots. Enums pass/return in a single register,
  like `Option`/`Result`. Copying an enum copies the pointer;
  dropping frees live payload heap values, then the box. Payload
  extraction reads through the box with **positive** offsets
  (`8 + 8*slot`): heap boxes grow up, unlike stack slots.
  Constructors emit `EnumNewMulti`; `match` on an enum tests the
  tag (`EnumTag` + `JumpIf`) and extracts payloads per arm with
  `LoadOff`.
- **Generic structs.** Monomorphised at use: each concrete
  instantiation (e.g. `Pair<i32>`) gets its own layout from the
  substituted field types; the identity of a generic-struct value
  is its substituted type. The type checker instantiates from an
  explicit annotation (`let p: Pair<i32> = ...`) or by unifying
  declared field types against inferred field-expression types;
  a bare generic struct with no arguments is an error, as is a
  field-type conflict between two fields sharing one parameter.
  The borrow checker substitutes concrete arguments into field
  types, so `Pair<i32>.a` is `i32` (`Copy`), not placeholder `T`.
- **Tuples.** Implemented as flattened multi-slot values with the
  same machinery as structs, not via struct lowering.

**Deliberately deferred** (not bugs — out of scope for B0a):
- `Vec<struct>`, `Box<struct>`, `Option<struct>`,
  `Result<T, struct>`: multi-slot values do not fit the
  single-slot element/payload representation.
- `&field` references only for field chains rooted at a variable.
- Nested enum patterns (bind a payload, then match again);
  literal payload patterns in multi-field variants.
- Recursive structs/enums by value (infinitely sized — rejected
  with a clear error; needs `Box`/indirection, which B0a does not
  provide for structs/enums).
- Struct/enum equality and `println!("{}", struct)` (compare/print
  fields instead).
- Moving a heap field out of a *temporary* struct value leaks the
  struct's other heap fields.
- `let (x, y) = ...` tuple destructuring is not parsed, and
  `t.0.1` lexes as a float — use an intermediate binding.
  `match` on a tuple needs a `_` arm (a single tuple pattern is
  not treated as exhaustive).

Tests: `tests/struct_values.fer`, `tests/user_enums.fer`,
`tests/tuples.fer`, `tests/generic_structs.fer` (plus e2e tests in
`src/main.rs` and IR unit tests in `src/ir.rs`).

## Appendix: B0b — string building, `format!`, string methods, file writing (2026-12-08)

Implemented by subagent B0b in the Rust compiler (v1.0 + B0a + B0b).
Closes G-07 (file writing), G-08 (string concatenation), G-09
(`format!`) and G-15 (string methods) in the gap table, and fixes
the G-30 asymmetry: `String != &str` is now accepted, and — contrary
to what the old gap table claimed — `String == &str` was also
rejected before B0b; both now compare by contents, either way round.

- **String representation (unchanged).** A `String`/`&str` is a
  pointer to a length-prefixed heap or rodata buffer (8-byte length
  quad immediately before the bytes); capacity equals length. There
  is no capacity and no growth: every concatenation allocates a
  fresh buffer of the exact size.
- **Concatenation.** `+` on `String`/`&str` in any combination lowers
  in IR to a call to the new runtime helper `ferra_str_concat(a, b)`,
  which returns a fresh `String`. Both operands are only borrowed
  (the borrow checker checks binary operands as reads), so `a + b`
  leaves `a` and `b` usable. `s += x` concatenates and stores back
  into the place; `+=` on a `String` accepts `&str` or `String` and
  the right-hand side stays usable afterwards.
- **`format!`.** Reuses the existing `parse_format` (`{}` only,
  `{{`/`}}` escapes; placeholder count is checked in codegen, as for
  `println!`). Arguments are converted to `String` first (integers
  via `ferra_int_to_string`, `bool` via `ferra_bool_to_string`, a
  `char` literal via `ferra_string_from_char`, `String`/`&str` used
  directly), then accumulated with `ferra_str_concat`. A `char`
  *variable* formats as its numeric code — `char` is an integer at
  IR level, exactly like `println!` (pre-existing G-18 behaviour,
  left unchanged). Owned `String` temporaries produced by a call
  argument (another `format!`, `.trim()`, `String::from`) are dropped
  after their bytes are copied; variables and `&str` results are
  never dropped.
- **`push_str` / `push`.** Concatenate then store back into the
  place (Ident/Field/Index places supported). A non-place base is
  concatenated and then dropped, mirroring `Vec::push` on a
  temporary.
- **String methods.** `.is_empty()` (len == 0, in IR);
  `.starts_with()` / `.ends_with()` (len guard, then slice +
  `StrEq`, in IR); `.contains()` / `.find()` (naive-scan runtime
  helpers `ferra_str_contains` / `ferra_str_find`; `.find()` returns
  `i32`, `-1` if absent, `0` for an empty needle);
  `.trim()` / `.trim_start()` / `.trim_end()` (index loops in IR
  over ASCII whitespace — space, tab, newline, `0x0B`, `0x0C`,
  carriage return — then one `ferra_str_slice`); `.split(sep)`
  (IR loop: slice-compare for the separator, push pieces, always
  push the tail, so `"a,".split(",")` is `["a", ""]` and
  `"".split(",")` is `[""]`; an empty separator splits into
  one-character strings, but `"" .split("")` gives an empty `Vec` —
  a documented deviation from Rust's `["", ""]`);
  `.to_string()` on integers / `bool` / `String` / `&str` (a `char`
  literal gives the one-character string; a `char` variable gives
  the numeric code, same limitation as `format!`).
- **File writing.** `std::fs::write(path, content)` returns
  `Result<(), String>` (creates or truncates, `O_WRONLY|O_CREAT|
  O_TRUNC`, mode `0644`, loops over partial writes);
  `std::fs::write_bytes(path, bytes)` where `bytes` is a `Vec` of
  integers (any integer element type — all integers share one
  64-bit slot, so `Vec<u8>` in Ferra terms) or a `&[u8]` slice
  (`&v`, `&v[a..b]`), writing the low byte of each element slot;
  `std::fs::set_executable(path)` (`chmod`, mode `0o755`). All three
  return `Ok(())` or `Err("cannot open file")` /
  `Err("cannot write file")` / `Err("cannot set executable")`. The
  Ferra compiler driver writes ELF bytes with `write_bytes` and
  then calls `set_executable`.
- **New runtime helpers** (same names in both emitters — the direct
  ELF emitter in `src/elf.rs` and the `as`+`ld` assembly emitter in
  `src/codegen.rs`; IR emits plain `Call`s to them, so no new IR
  instruction variants were needed):
  `ferra_string_from_bytes`, `ferra_str_concat`, `ferra_str_slice`,
  `ferra_string_from_char`, `ferra_int_to_string`,
  `ferra_bool_to_string`, `ferra_str_contains`, `ferra_str_find`,
  `ferra_path_to_cstr` (internal: NUL-terminated copy of a path,
  caller frees), `ferra_write_to_string`, `ferra_write_bytes`,
  `ferra_set_executable`. Syscall numbers used: open 2, write 1,
  close 3, chmod 90; open flags 577, mode 420 (0644); chmod mode
  493 (0o755).
- **Also fixed along the way.** `std::env::args` return type
  (`Vec<String>`) was missing from the borrow checker's `expr_ty`,
  so `format!("{}/x", &args[1])` and friends now typecheck there;
  `String += String` (previously only `String += &str`) is accepted.

**Deliberately deferred** (not bugs — out of scope for B0b):
- `.chars()` — no iterator type exists; iterate with
  `for i in 0..s.len() { let c = s[i]; … }`.
- `.join()` / `.replace()` / `.lines()` — all expressible in Ferra
  with a loop plus `push_str` / `+`, so they are Ferra-stdlib
  candidates, not Rust builtins.
- `{:x}` / `{:?}` format specifiers (G-17) — `format!` supports
  `{}` only, like `println!`.
- String slicing `&s[a..b]` (G-26) — `.split()` and indexing cover
  the bootstrap need.
- `push_str` / `push` on a `Vec<String>` element stores the new
  string but leaks the old element's buffer (leak only, not
  unsound).

Tests: `tests/string_build.fer`, `tests/string_methods.fer`,
`tests/fs_write.fer` (plus e2e tests in `src/main.rs`, IR unit
tests in `src/ir.rs` and type-checker unit tests in
`src/typecheck.rs`).

## Appendix: B0c — `HashMap`, `&self` on `Vec`, codegen error locations (2026-12-08)

Implemented by subagent B0c in the Rust compiler (v1.0 + B0a + B0b).
Closes G-10 (`HashMap`), G-29 (`&self` on `Vec`) and G-35
(codegen error locations) in the gap table.

- **`&self` / `&mut self` on `Vec<T>` (G-29).** Root cause was
  that `&v` always produced `&[T]`, so the autoref in
  `src/expand.rs` generated a call whose receiver type never
  matched the `&Vec<T>` the method expected. `&Vec<T>` /
  `&mut Vec<T>` is now a real type: a pointer to the Vec value's
  slot (which holds the heap header pointer), distinct from `&[T]`
  (a `[data, len]` slice box). `&v` yields `&Vec<T>` only when the
  context expects it (method receiver, `&Vec<T>` parameter /
  annotation / return); otherwise it still yields `&[T]`. A
  `&Vec<T>` coerces to `&[T]` at value positions (call arguments,
  `let` annotations, returns, assignments) with a real IR
  conversion to a slice box. An early attempt at a coercion inside
  `types_match` was reverted: it passed a raw Vec pointer where a
  slice box was expected (`sum_slice(self)` returned 67 instead
  of 60). `.len()`, indexing, `for x in self`, `self[i] = x` and
  `self.push(x)` all work through `&self` / `&mut self` receivers.
  See `tests/vec_self_methods.fer`.

- **Codegen error locations (G-35).** `ir::lower` now returns
  `Result<IrProgram, IrError>`, where `IrError` is `{ message,
  line, col }` (`line == 0` means no source construct, e.g. a
  missing `fn main` or a `const` initializer — `ConstItem` carries
  no line). The location is the enclosing statement's line and
  column 1 (expressions carry no line); signature-resolution
  errors use the function's line/col. The CLI renders
  `error: codegen: <msg> at <file>:<line>:<col>` when a location
  is known, else the plain form. See `tests/codegen_error_loc.fer`.

- **`HashMap<String, V>` (G-10).** A real builtin, not a Vec-of-
  pairs pattern: a chained hash table, FNV-1a over the key bytes,
  power-of-two buckets starting at 16 and doubling at load factor
  3/4, with tombstones for removed entries. Keys are always
  `String`; values are integers, `bool` or `String` (one 64-bit
  slot per value). Iteration order is insertion order of live
  entries — this is the determinism-relevant fact for the B5
  stage-2/stage-3 byte-identical gate: a Ferra compiler that
  iterates a map must not depend on bucket order, and this map's
  order is the insertion order, which is deterministic for a
  given insertion sequence.
  - **Representation.** One heap header box, allocated by
    `EnumNewMulti` tag 0 with 7 payloads: buckets `Vec<i32>`
    (head entry index + 1, 0 = empty) at offset 8, keys
    `Vec<String>` at 16, values `Vec<V>` at 24, `next` `Vec<i32>`
    at 32, `live` `Vec<bool>` at 40, `len` `i32` at 48, `cap`
    `i32` at 56. The header is never moved: `insert`/`remove`
    mutate it through its pointer, so `&HashMap` / `&mut HashMap`
    parameters work, and `VecPush` on a header field Vec stores
    the possibly-moved Vec back into the header. No new IR
    instructions and no new emitter code were needed — the map
    lowers to existing instructions only, so both emitters
    (direct ELF and `as`+`ld`) support it.
  - **Semantics.** `HashMap::new()` (value type from the expected
    type, default `HashMap<String, i32>`); `insert(key, value)`
    (keys `String` or `&str`, a `&str` key is copied via
    `StrFrom`; values move in; replacing a value frees the old
    `String` value); `get(key) -> Option<V>` (clones `String`
    values into the `Some`, the map keeps its own copy);
    `contains(key) -> bool`; `remove(key) -> bool` (tombstones
    the entry, frees and zeroes the `String` key/value slots so
    the later `Vec<String>` drop cannot double-free, decrements
    `len`); `len() -> i32` (live entries). `insert`/`remove`
    require a mutable place or a `&mut` base, like `Vec::push`.
    Dropping a map drops the five Vecs (keys via `VecStr`) and
    then frees the header box.
  - **Performance proof.** `tests/hashmap.fer` inserts 1000
    entries (forcing growth from 16 to 2048 buckets, with
    rehashing), looks all of them up, overwrites, removes and
    re-inserts; the whole `ferra run` (compile + run) takes
    ~0.04 s on this machine.

**Deliberately deferred** (not bugs — out of scope for B0c):
- `&mut self` methods on `String` (`push_str` through `&mut
  String`) — the IR `lower_store` cannot store through a `&mut
  String` pointer; `String` methods still take by-value `self`
  or work on a mutable place.
- `Some(self)` / `Option<&[T]>` payload coercion and generic-fn
  `&[T]` parameter unification with a `&Vec` argument are
  rejected with clear type errors (the `&Vec -> &[T]` coercion
  applies only at the listed value positions).
- `HashMap` keys other than `String`; values other than
  integers / `bool` / `String` (no `Vec` or struct values); no
  iteration over a map; no `HashSet`. These are Ferra-stdlib or
  later-B0 candidates, not needed for the compiler's symbol
  tables as currently planned.

Tests: `tests/hashmap.fer`, `tests/vec_self_methods.fer`,
`tests/codegen_error_loc.fer` (plus e2e tests in `src/main.rs`,
IR unit tests in `src/ir.rs`, type-checker unit tests in
`src/typecheck.rs` and borrow-checker unit tests in
`src/borrowck.rs`).
