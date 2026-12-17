# Ferra v4.11.0 — Release Notes

> **Prepared 2026-12-16, not yet published.** Tag + release creation
> are Dat's manual steps. The agent did not push to GitHub, did not
> tag, and did not create a release. The numbers below were all
> measured in this run. v4.11.0 is the gaps batch on top of the
> (also not yet released) v4.10.1/v4.10.0: part 1 Windows CI stub,
> `HashMap::entries()`, ui widgets; part 2 `std::time`/`std::io` on
> Windows + macOS ARM64; part 3 closures (this document's focus).
> Design: `docs/design/V4.11.md`; port record:
> `docs/self-hosting/PORT-V4.11.md`.

## 1. Closures

Capturing lambda literals and a first-class `fn` value type, in
both compilers (Rust and Ferra-written):

```ferra
let add: fn(i64) -> i64 = |x| x + 1;
let k: i64 = 10;
let scaled = xs.map(|x| x * k);            // capture by value
let total = xs.fold(0, |acc, x| acc + x);
let evens = xs.filter(|x| x % 2 == 0).collect();
let f: fn(i64, i64) -> i64 = |a: i64, b: i64| -> i64 { a + b };
let g = || 42;
println!("{}", add(41));                    // call a closure variable

fn apply(f: fn(i64) -> i64, x: i64) -> i64 { f(x) }
fn apply_generic<T>(f: fn(T) -> T, x: T) -> T { f(x) }
fn double(x: i64) -> i64 { x * 2 }
let h: fn(i64) -> i64 = double;             // bare fn coerces
```

Supported:

- Capture **by value only**. Copy captures are copied (the
  original stays usable); heap captures (`String`, `Vec`, another
  closure, ...) are moved into the environment, so later use is a
  use-after-move error. Captures are read-only inside the body:
  no assignment, no `&mut` borrow or mutating methods, no moving
  out (clone for an owned copy). Every closure is `Fn`-like and
  callable repeatedly.
- Parameter/return inference from annotations or the expected
  `fn` type at the use site (adapter element type, annotation,
  parameter type, immediate-call arguments); otherwise a compile
  error asks for an annotation.
- Escaping closures: returned, stored in struct fields, tuples,
  `Vec<fn(..) -> ..>`, `Option`/`Result` payloads, `HashMap`
  values, and `Box<fn(..) -> ..>`; passed as function parameters
  (concrete `fn` type, and generic `fn(T) -> T`); nested closures
  (Copy capture-of-capture); immediate calls, struct-field calls
  `s.f(x)`, `Vec` index calls `v[0](x)`, boxed deref calls
  `(*b)(x)`.
- `map`/`filter`/`fold`/`sort_by` accept a bare fn name
  (unchanged), a closure literal, or any `fn`-typed value.
  `collect()` copies the `Vec` (`String` elements cloned) for API
  parity; adapters stay eager. Adapter/`sort_by` element types
  stay `{i32, i64, f64, String, bool}`.
- Bare top-level/module fn names coerce to a matching `fn` type
  where one is expected (let annotation, assignment, argument,
  return, struct field, `vec!`/push/insert elements, `Box::new`).
  `thread::spawn`/`scope` and the adapters' bare-fn form keep
  working exactly as before.

Rejected, with targeted compile errors (examples in
`docs/design/V4.11.md` §6): capture by reference and mutating
captures; `FnMut`/`FnOnce` and the `move` keyword; `dyn Fn` and
generic `F: Fn(..)` bounds; recursive closures; closures in
`thread::spawn`/`scope` (the `fn` type is never `Send`/`Sync`);
capturing a borrowed local (including an `&str` local); nested
move capture-of-capture (clone into a local first); capturing
the adapter/`sort_by` source `Vec` itself; returning a reference
to a capture; generic/async/unsafe bare fns as `fn` values;
multi-slot parameters/returns/captures (structs, tuples, arrays,
slices, SIMD vectors, user enums — box the value or capture a
field); closures inside generic functions whose
parameter/return/capture types mention the enclosing type
parameters; lazy iterators; closure printing/equality; async
closures; arrays of closures (array literals still only accept
scalar elements in codegen).

Known leaks (never double-frees): dropping a `Box<fn(..) -> ..>`
frees the box only and leaks the environment, like other heap
payloads in a `Box`; a fresh closure environment produced through
a block/`if`/`match` callee or callable expression may leak.
The formatter prints closure pipes spaced (`| x | x + 1`),
valid and idempotent.

Representation: a closure value is one slot pointing at a heap
environment box `[code_ptr][drop_ptr][captures...]`; calls load
the code pointer and pass the environment as a hidden first
argument (the existing `DynCall`); drops tail-call the drop
pointer via the new `ferra_closure_drop` runtime helper (hosted
and freestanding). Bare-fn coercion generates a wrapper with an
empty environment.

## 2. Also in v4.11.0 (gaps batch parts 1-2)

- Windows CI: `reset_sigpipe` stub on non-Unix.
- `HashMap::entries() -> Vec<(String, V)>` in both compilers
  (boxed tuple elements).
- `packages/ui`: checkbox, radio, slider, progress bar, tabs.
- `std::time` + `std::io` on Windows x86-64 and macOS ARM64
  (freestanding still rejects both in the type checker).

## 3. Verification (measured in this run)

| Gate | Result |
| --- | --- |
| `cargo test --bin ferra` | 570 passed, 0 failed (incl. `e2e_closures`, direct + `--emit-asm` identical output) |
| Integration (serial, per file) | dns 2, json 2, regex 2, registry 8, ui 10, lsp 17, tls 25 — all pass |
| Integration pre-existing failures | http 8/9 (`fmt_check_new_files` on `packages/crypto/src/lib.fer`), crypto 10/12 (`crypto_basic`/`crypto_basic_asm` OOM on the shared host) — both pre-date this batch |
| `tests/closures.fer` fixture | identical output under Rust direct, Rust `--emit-asm`, stage1, stage2 |
| Error cases | use-after-move capture, wrong arity, wrong argument type, move-out/assign/mutate capture, uninferrable parameter, borrowed capture, nested move capture, multi-slot capture, type-parameter capture, adapter-source capture, returning `&capture`, closure to `thread::spawn`, generic bare fn as value, recursive closure — all rejected with targeted messages (spot-checked identical under stage1) |
| fib / wc / threads | fib 55, wc `4 13 75`, threads_spawn 5050, threads_mutex 4000 (Rust + stage1) |
| Re-bootstrap | stage2 == stage3 byte-identical, 6,995,664 bytes, SHA-256 `b32a84fb3f7260322713cad0ea728787e4882f4360c5396809d832df21166dde`; `ferra 4.11.0` from both compilers |
| Cross-target (structural) | closure probe builds for windows-x86_64, macos-x86_64, macos-aarch64, feros-x86_64, freestanding-x86_64; execution on those targets not verified in this run |

## 4. Manual publish steps (Dat)

1. Review the local commits on `ferra-gaps-v4.11`.
2. Push the branch / merge to `main` as decided.
3. Tag `v4.11.0` and create the GitHub release (the tag-triggered
   workflow builds the Linux x86-64 asset).
