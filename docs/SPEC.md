# Ferra Language Specification — v4.11.0
> v4.11.0 (2026-12-16, not yet released): closures — capturing lambda literals `|x| expr` / `|x| { ... }` with capture by value (Copy captures copied, heap captures moved), the `fn(T, U) -> R` value type, bare fn names coercing to `fn` values, closures as parameters/returns/struct fields/`Vec`/`Option`/`HashMap`/`Box` elements, `map`/`filter`/`fold`/`sort_by` accepting closures and `fn` values beside bare fn names, and `collect()`. No capture by reference, no `FnMut`/`FnOnce`, no `dyn Fn`, no closures in `thread::spawn`/`scope`. Both compilers; see docs/design/V4.11.md, docs/self-hosting/PORT-V4.11.md, docs/releases/RELEASE-v4.11.0.md. Also in v4.11.0 (gaps batch parts 1-2): Windows CI stub, `HashMap::entries()`, ui widgets, `std::time`/`std::io` on Windows + macOS ARM64.
> v4.10.1 (2026-12-16, not yet released): bug fix, no language changes — `&struct.string_field` (and `&tuple.0`, nested and behind-`&T` forms) passed as a `&String`/`&str` argument now passes the String's heap pointer, matching `&local`; previously the field slot's address was passed and the callee read the neighbouring slot as the length (garbage length, OOM/segfault). Both compilers; regression fixture `tests/ref_string_field.fer`; see docs/releases/RELEASE-v4.10.1.md.
> v4.10.0 (2026-12-16, not yet released): stdlib batch — `String::new`/`with_capacity`, `String::capacity`/`reserve`/`push_byte`, amortized `push`/`push_str`/`+=`/`format!` append (geometric growth; 200,000 pushes 15.157s -> 0.002s measured), Vec `pop`/`insert`/`remove`/`swap_remove`/`truncate`/`clear`/`capacity`/`reserve`/`sort_by` (bare fn comparator, stable merge sort), string slicing `s[a..b]` and `&s[a..b]` as a bounds-checked owned `String` copy (byte range; may split UTF-8), and an LICM fix for stale struct-literal scalar fields in loops. Both compilers; see docs/design/V4.10.md and docs/self-hosting/PORT-V4.10.md.
> v4.9.0 (2026-12-15, not yet released): compiler optimisation — no language changes. One IR optimiser mirrored in both compilers (`src/opt.rs`, `ferra-src-clean/ir_opt.fer`): constant folding/propagation, copy propagation, algebraic simplification, dead-code/unreachable elimination, jump threading; IR inlining of small functions; bounds-check elimination only under proof; LICM + copy-back elimination (stack-slot traffic); loop rotation + panic-block layout; PGO designed and explicitly deferred. (Post-4.9 addendum: codegen peepholes + a linear-scan register allocator exist in the direct ELF/PE emitter only; `FERRA_NO_PEEPHOLE=1` / `FERRA_NO_REGALLOC=1` disable them; see V4.9 §11.) Also fixes the Rust multi-slot deref load/store truncation. Data-layout guidance in §4.4. See docs/design/V4.9.md and docs/self-hosting/PORT-V4.9.md.
> v4.8.0 (2026-12-15, not yet released): explicit SIMD vector types `f32x4` / `f64x2` / `i32x4` / `i64x2` (§4.3) — 128-bit SSE2 baseline on x86-64, lane-wise operators, `cmp_*` mask methods with `any`/`all`/`select`, `splat`/`new`/`extract`/`insert`/`reduce_add`, bounds-checked `load`/`store`; AVX2, NEON (compile error on macos-aarch64) and auto-vectorization deferred. Implemented in both compilers (stage 1 Rust, stage 2 Ferra-written compiler port, re-bootstrapped byte-identical; the Ferra-written compiler is direct-ELF only, so `--emit-asm` and the macOS ARM64 error are Rust-compiler surfaces). See docs/design/V4.8.md and docs/self-hosting/PORT-V4.8.md.
> v4.7.0 (2026-12-11, not yet released): language fixes — Vec-field push persists (DOGFOOD 15), branch-move regression fixture (DOGFOOD 1, fixed v1.1), struct `Option`/`Result` payloads — plus stdlib: `std::path`, float math (methods + `std::math`), `HashMap::values()`, `Vec::sort()`, `std::io` fd APIs + buffered reader/writer, full `std::process` (spawn/wait/spawn_pipe/id/exit, Linux only), iterator adapters `map`/`filter`/`fold` via bare fn names (no closures, no `collect()`). See §8, docs/design/V4.7.md, docs/self-hosting/PORT-V4.7.md, docs/releases/RELEASE-v4.7.0.md.
> Name confirmed on 2026-12-08: **Ferra** (from *ferrum* = iron, evoking Rust without colliding). Rejected alternative: ByteLang (BL).
> Goal: a compiler that compiles **straight to x86-64 machine code, as a Linux ELF executable**, and is **memory-safe like Rust** — no GC, no null, no use-after-free, no data race in safe code.
> v2.1 (2026-12-10): version bump only — no language changes; the tree moved to 2.1.0 development after the v2.0.0 release prep (to be tagged at 37189d2).
> v3.0.0 (2026-12-10): `std::net` (TcpListener/TcpStream/UdpSocket, blocking, `Result<T, String>` errors) and an HTTP library package (`packages/http/`, example server `packages/hello-server/`) — see docs/design/NET.md; macOS ARM64 target (`--target macos-aarch64`, structural verification only); `ferra fmt` + `ferra lsp` ported to the Ferra-written compiler; allocator lock fix for multithreaded allocation. Released 2026-12-10 (docs/releases/RELEASE-v3.0.0.md). No breaking language changes.
> v3.1.0 (2026-12-10): freestanding mode, raw pointers, inline asm, `volatile` — see docs/design/V3.1.md. Released 2026-12-10 (docs/releases/RELEASE-v3.1.0.md).
> v3.2.0 (2026-12-10): concurrency complete — atomics (`std::sync::atomic`), `std::thread::sleep` / `yield_now`, scoped threads (`std::thread::scope`), channel `try_send` / `try_recv` / `select` / unbounded channels, `Mutex::try_lock` + poisoning rule (poisoned state currently unreachable — see §8.5), futex-based blocking Mutex (no more spinning under contention); `std::net` ported to the Ferra-written compiler (TCP only; UDP remains). See docs/design/V3.2.md and docs/self-hosting/PORT-V3.2.md. Send-on-closed (Q7/B8) still open pending Dat's decision.
> v3.3.0 (2026-12-10): verification & distribution — no language changes. Intel macOS `ferra_argc` bug fixed (B1: the Mach-O writer used a 48-byte writable-quad tail for seven quads, so `ferra_argc` pointed into read-only `__const`; now 56 bytes, `__data` 64 bytes, with a regression test); verification report (`docs/VERIFICATION.md` — per-target execution record and Dat's manual steps for real-Intel-Mac, real-Apple-Silicon, real-Windows, `install.ps1`, real VS Code); benchmark pack re-run (`docs/BENCHMARK.md`); LSP harness + bench pack stale-version fixes. B3/B5/B6 still open (real-hardware execution, UDP `send_to`, Windows/VS Code).
> v3.4.0 (2026-12-10, not yet released): packages that scale — registry dependencies (versioned deps resolved from a local file-based registry, checksum verified, exact version in `ferra.lock`) and git dependencies (git URL + `rev`/`tag`/`branch`), `ferra publish` (version rules, `ferra.toml` validation, `--dry-run`), `ferra clean` (removes `target/` and cached builds), incremental builds (fingerprint = source hash + compiler version; unchanged packages are a no-op — second build prints `fresh <path>`), caching under `~/.ferra/` (offline use from a populated cache via `--offline`), `std::fs::remove_file` / `remove_dir`. `[features]` deferred to v4.x (no `#[cfg(feature)]` mechanism yet; implemented later as the v4.3.1 follow-up). See docs/design/V3.4.md and docs/self-hosting/PORT-V3.4.md. B3/B5/B6 still open.
> v4.6.0 (2026-12-11, not yet released): `std::time` completed — `unix_now_parts() -> (i64, i32)`, `unix_now_millis()`, `monotonic_nanos()` (monotonic instant value; duration arithmetic is subtraction), `elapsed_nanos` / `elapsed_millis`, alongside the existing v4.2 `unix_now()` and `std::thread::sleep` — plus `std::fs::append` / `append_bytes` (O_APPEND semantics on every hosted target). `std::time` is Linux + macOS x86-64 only (compile error on Windows, macOS ARM64, freestanding), consistent with the v4.2 `unix_now` gate. `packages/datetime` now reads `std::time` instead of `/proc`, and `packages/log` appends with `std::fs::append`. See §8, docs/design/V4.6.md, docs/self-hosting/PORT-V4.6.md, docs/releases/RELEASE-v4.6.0.md.
> v4.5.0 (2026-12-11, not yet released): unit tests — `#[test]` attribute on free functions, `ferra test` (package library+binary targets and modules, single-file mode, name-substring filter, `-p`/`--workspace`, v4.3.1 feature flags; each test compiled into its own harness and run in its own process, captured output shown for failures, exit 1 on failure/compile error, 2 on usage error), `assert!`/`assert_eq!` macros (usable in any function; operands evaluated once and borrowed; left/right shown for the types `==` supports in codegen), tests excluded from normal `build`/`run`/`check` (`ferra test` is the checker for tests; the LSP checks them), and the minimal Linux-only `std::process::run_capture` builtin the Ferra-written driver uses to execute harnesses. No `#[should_panic]`/`#[ignore]`/`#[cfg(test)]`, no `tests/` directory, no parallel runner/timeouts/JSON output. See §8.3, docs/design/V4.5.md, docs/self-hosting/PORT-V4.5.md, docs/releases/RELEASE-v4.5.0.md.
> v4.4.0 (2026-12-11, not yet released): post-quantum crypto in `packages/crypto/` (version 0.2.0, called as `crypto::…`; no `std::crypto` builtin) — SHA3-256/512 + SHAKE128/256 (FIPS 202), ML-KEM-768 (FIPS 203; ek 1184 / dk 2400 / c 1088 / K 32, seeded internal APIs, implicit rejection), ML-DSA-65 (FIPS 204; pk 1952 / sk 4032 / sig 3309, hedged + deterministic signing with context, internal sign/verify), hybrid X25519+ML-KEM-768 combiner API (client share 1216, server share 1120, combined secret 64; TLS negotiation is a follow-up, not included). NIST ACVP vsId 42 KAT subset + PQClean interop (both directions) verified; constant-time contract and limits in docs/design/V4.4.md §6. No language/compiler changes. See docs/design/V4.4.md, docs/self-hosting/PORT-V4.4.md, docs/releases/RELEASE-v4.4.0.md.
> v4.3.1 (2026-12-11, not yet released): `[features]` in `ferra.toml` (the v3.4 follow-up Dat decided on 2026-12-11) — Cargo-style optional features with `default = [...]`, feature-to-feature enablement, optional dependencies enabled only via `dep:<name>` (no implicit features), strong (`dep/feature`) and weak (`dep?/feature`) references, dependent-side `features = [...]` / `default-features = false`, feature unification across the dependency graph, `#[cfg(feature = "...")]` item/module gating (`not`/`all`/`any`), `--features` / `--no-default-features` / `--all-features` CLI flags, feature selection recorded in `ferra.lock` and mixed into the incremental fingerprint. Implemented in both compilers; see docs/design/V4.3.1.md and docs/self-hosting/PORT-V4.3.1.md.
> v4.3.0 (2026-12-11, not yet released): GUI toolkit package (`packages/ui/`, version 0.1.0) — software framebuffer and drawing primitives, 8×8 bitmap text, PNG decoding (including DEFLATE inflate), file-based themes/icons, widget arena (button, text input, window, menu, list, scroll view), row/column layout, and a desktop shell (taskbar/dock, launcher, window management); demo in `packages/ui-demo/`. No language or compiler changes. The FerOS display-server protocol v0.1 is specified in docs/design/V4.3.md, but FerOS has no display server or framebuffer driver yet, so the QEMU desktop gate remains blocked and is not claimed. See docs/design/V4.3.md and docs/self-hosting/PORT-V4.3.md.
> v4.2.0 (2026-12-11, not yet released): standard library for servers — DNS + IPv6 in `std::net` (shutdown, try_clone, timeouts, non-blocking, local_addr), regex (`std::regex`, Thompson NFA + Pike VM, linear-time, no backtracking), full JSON (nested objects/arrays, numbers, escaping, builder), crypto (`packages/crypto`, called `crypto::`: SHA-256/384/512, HMAC/HKDF, AES-GCM, ChaCha20-Poly1305, X25519, P-256/P-384/P-521 ECDHE + ECDSA, RSA bignum/PKCS1-v1_5/PSS), TLS 1.3 from scratch in Ferra (3 cipher suites, X25519 + secp256r1/secp384r1/secp521r1 ECDHE, ECDSA P-256/P-384/P-521, RSA certs, chain verification), HTTP library v2 (keep-alive, chunked, static files, router with path parameters, middleware). See docs/design/V4.2.md and docs/self-hosting/PORT-V4.2.md. Still missing (full TLS 1.3 gate): Ed25519, X448, PSK/resumption/tickets/0-RTT, client certificates, ALPN, HelloRetryRequest, KeyUpdate. B3/B5/B6/B8 still open; v3.2.0/v3.3.0/v3.4.0/v4.0.0/v4.1.0 still unpublished — Dat decides the publish order.
> v4.1.0 (2026-12-11, not yet released): tooling that understands code — LSP `textDocument/references`, `rename` (with `prepareRename`), `signatureHelp`, document symbols, workspace symbols, semantic tokens, `completionItem/resolve`, incremental sync (replacing full sync); formatter edge cases F1–F6 (unary spacing, generic break, comment struct literal, `--diff` trailing newline, v3.1/v4.0 syntax golden, `unsafe fn` blank line); VS Code extension repackaged at 4.1.0. No language changes. See docs/design/V4.1.md. B3/B5/B6/B8 still open; v3.2.0/v3.3.0/v3.4.0/v4.0.0 still unpublished — Dat decides the publish order.
> v4.0.0 (2026-12-11, not yet released): a more expressive language — `async fn` / `.await` with `std::future::block_on` (eager thread-backed futures built on the v3.2 thread primitives, one OS thread per live future; no state-machine executor yet), `dyn Trait` trait objects (vtable dispatch, bare `dyn Trait` only, object-safety rules in the type checker), `impl Trait` return types (opaque, one concrete type), associated types and associated constants in traits (`type Item;` / `const N: i32;`, no defaults), default trait method bodies (checked per inheriting impl), generic trait methods, and `std::sync::Condvar` (`new` / `wait` / `notify_one` / `notify_all`, Mesa semantics). See docs/design/V4.0.md and docs/self-hosting/PORT-V4.0.md. B3/B5/B6/B8 still open; v3.2.0/v3.3.0/v3.4.0 still unpublished — Dat decides the publish order.
> v2.0 (2026-12-09): package manager — `ferra.toml` manifests, path dependencies, `ferra.lock` lockfile, workspaces, per-package name mangling (`__ferra__{pkg}__{module}__{item}`), qualified paths `pkg::item`, `ferra new` / `init` / `add`, project-mode `build` / `run` / `check` (§8.1 and docs/design/V2.0.md). Single-file mode is unchanged and unmangled. Formatter (`ferra fmt`, idempotent, 4-space indent, K&R braces) and language server (`ferra lsp`: diagnostics, hover, go-to-definition, completion with snippets — see docs/design/LSP-FMT.md).
> v1.3 (2026-12-09): bounded multi-producer / single-consumer channels — `std::sync::mpsc::channel(cap) -> (Sender<T>, Receiver<T>)`, blocking `send` / `recv() -> Option<T>`, `Sender::clone`, close-on-drop (drain then `None`; `send` on a closed channel panics); tuple destructuring `let (a, b) = expr;` (§8 and docs/design/V1.3.md). Futex-based blocking, no libc, no pthread, in both emitters.
> v1.1 (2026-12-09): floats (`f32`/`f64`), `String` ordering, char arithmetic and case conversion, `HashMap::keys()`, `.lines()`, `.clone()`, `eprintln!`/`eprint!`, flow-sensitive moves across branches, `return` as a match-arm body, generic methods, `impl` on structs/enums/`f64`/`Vec<f64>`, float compound assignment, real traits (`trait` definitions, `impl Trait for Type`, trait bounds on generic functions, static dispatch — §6).
> v1.2 (2026-12-09): multithreading — `std::thread::spawn` / `JoinHandle::join`, `Mutex<T>` / `MutexGuard<T>`, compiler-known `Send`/`Sync` predicates enforced by the type checker and borrow checker (no borrowed values cross threads, no data races in safe code — §8 and docs/design/V1.2.md). Threads run in parallel via raw `clone`/`futex` syscalls; no libc, no pthread. No channels, no async/await, no atomics, no scoped threads.

## 1. Philosophy & Goals

**Goals:**
1. Memory safety without a garbage collector.
2. C/Rust-level performance: compile to native code, no VM, no bytecode.
3. Simpler than Rust: fewer concepts, compiler errors that are short and easy to understand.
4. Self-contained: the final compiler emits machine code itself, with no dependency on LLVM.

**Non-goals (v1):**
- No VM, JIT, or interpreter as the main runtime.
- No Windows/macOS support in v1 — Linux x86-64 only. Windows x86-64 arrived in v1.3, macOS x86-64 (structurally, execution unverified) in v2.0 — see §9 and docs/design/WINDOWS-MACOS.md.
- No package manager, LSP, or formatter in v1 — the package manager, LSP, and formatter arrived in v2.0 (§8.1, docs/design/LSP-FMT.md).
- No multithreading in v1 — added in v1.2 (threads, `Mutex<T>`, `Send`/`Sync` — see §8 and docs/design/V1.2.md).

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
| SIMD vectors | `f32x4 f64x2 i32x4 i64x2` (v4.8, §4.3) |
| Other | `bool`, `char`, `()` (unit) |
| Strings | `str` (borrowed, `&str`), `String` (owned, heap) |
| Collections | `[T; N]` (array, stack), `[T]` (slice, `&[T]`), `Vec<T>` (heap, std) |
| Owning pointer | `Box<T>` (heap, single owner) |
| References | `&T`, `&mut T` |
| Raw pointers | `*const T`, `*mut T` (v3.1.0, §4.2) |
| Tuple | `(T1, T2)` |
| User-defined | `struct`, `enum` |
| Special | `Option<T>`, `Result<T, E>` (builtin enums) |

- Type inference: `let x = 5;` => `i32` by default, `let y = 5u64;` when needed.
- No `null` / `nil`. A value that may be absent is `Option<T>`.
- No implicit conversion between integers and floats. Explicit conversion with `as`.
- `Copy` types: integers, floats, `bool`, `char`, `&T`, `*const T` / `*mut T` (v3.1.0), SIMD vectors (v4.8, §4.3). Assignment copies, it does not move.
- Every other type is `Move` by default.

### 4.2. Raw pointers (`*const T`, `*mut T`) — v3.1.0

- `*const T` / `*mut T` are `Copy`, `Sized` raw pointers: a plain
  64-bit address with no borrow, no bounds check and no lifetime.
  They may appear in structs, enums, tuples, arrays and generics.
  `*mut T` coerces to `*const T` implicitly; there is no other
  pointer coercion. `p as usize` / `addr as *mut T` are no-ops;
  `0 as *mut T` is the null pointer.
- Forming one: `&raw const place` / `&raw mut place` (a place with
  a stable address; `&raw` of a temporary is a compile error).
  Casting `&T` to a raw pointer is a compile error — use `&raw`.
  `raw` is a contextual keyword: `&raw` followed by anything other
  than `const`/`mut` is an ordinary borrow of a variable named
  `raw`.
- Using one requires `unsafe`: dereferencing (`*p`), `p.read()` /
  `p.write(v)`, `p.offset(n: isize)` / `p.add(n: usize)` /
  `p.sub(n: usize)` (byte-scaled by the pointee size, unchecked;
  no `+`/`-` operators, no pointer subtraction), `p.is_null()`,
  `Box::into_raw` / `Box::from_raw` (both `unsafe fn`). Outside
  `unsafe` these are compile errors naming the operation. Naming a
  raw-pointer type, storing one and copying one are safe.
- `*p` loads/stores `size_of::<T>()` bytes (1/2/4/8 directly,
  larger `T` by a per-slot copy). Moving a non-`Copy` value out of
  `*p` is a compile error. A null or misaligned dereference is
  undefined behaviour — the compiler never emits a check.
- `&*p` / `&mut *p` (reborrow) is allowed only inside `unsafe`,
  unchecked. A safe function may not return a borrow derived from
  a raw pointer (compile error). Raw pointers are neither `Send`
  nor `Sync` and may not cross a `spawn` boundary at any depth;
  pass the address as `usize` and re-form the pointer instead.
- Element size follows the pointee type (true byte width for
  scalar types, 8 bytes per slot for composites). Stack arrays lay
  their elements out in **descending** addresses from the base
  slot, so `p.offset(n)` on a pointer derived from a stack array
  does not walk to the next element — use `&raw mut arr[i]` per
  element, or a heap `Vec` (ascending). Integer-cast pointers
  (e.g. `0xB8000 as *mut u16`) are byte-accurate.
- `volatile`: `p.read_volatile()` / `q.write_volatile(v)` on raw
  pointers, inside `unsafe` only, for integer/`bool`/`char`
  pointees. A volatile access is emitted exactly once, never
  folded, never reordered w.r.t. other volatile accesses. The
  same address must be accessed either volatile or non-volatile
  within one function, not both — mixing is a compile error.
  Volatile is not a memory barrier; use `asm!` (`mfence`) for a
  fence. See docs/design/V3.1.md §4.

### 4.1. Floats (`f32`, `f64`) — v1.1

- Literals: `1.5`, `0.1`, `2.0f32`, `3.14159f64`. A float literal without a suffix is `f64`; an annotated `f32` (`let x: f32 = 0.1;`) is `f32`. There are **no exponent literals** (`1e3` is a compile error); write `1000.0` instead.
- Arithmetic: `+ - * /` and unary `-` on `f32`/`f64`, plus `< <= > >= == !=`. Float division by zero follows IEEE 754 (`1.0 / 0.0` is `inf`, `0.0 / 0.0` is `NaN`) and does **not** panic, unlike integer division. `%` and bitwise operators are not defined for floats and are compile errors. NaN comparisons are false (`NaN < 1.0` is false, `NaN == NaN` is false) and `NaN != x` is true.
- Representation: `f32` and `f64` share one runtime representation — f64 bits in a single 64-bit stack slot. An `f32` literal parses as the f64 of its decimal text (it is **not** pre-rounded to single precision), all `f32` arithmetic runs at f64 precision, and only an explicit `as f32` rounds to single precision (and back). `f32` is therefore a distinct type for signatures and annotations, but has f64 precision and f64 printing in v1.1.
- Casts: `3.7 as i32` truncates toward zero (`3`); `-3.7 as i32` is `-3`; `42 as f64` is `42.0`; `0.1f64 as f32` rounds to the nearest `f32` (and prints as `0.10000000149011612`); `x as f64` is the identity. `char as f64` and `f64 as char` are compile errors, as in Rust.
- Printing: `println!`, `eprintln!`, `format!`, `panic!` and `.to_string()` on floats print the shortest decimal that parses back to the same f64, so `3.14159` prints as `3.14159` and `0.1` as `0.1`. Fixed notation is used for exponents from -4 to 16, scientific notation otherwise (`0.00001` prints as `1e-5`, `100000000000000000.0` as `1e+17`). `NaN` prints as `NaN`, infinities as `inf` / `-inf`, and `-0.0` as `-0`.
- Known limitation: the printer is a Ferra prelude function (`__ferra_f64_to_string`, injected into every program), not Grisu/Ryu — values that genuinely need all 17 significant digits can be off by a few units in the last 1-2 digits (a few ulps; e.g. `123456789.0 * 987654321.0` prints `1.2193263111263524e+17` instead of `...3527e+17`) and may not parse back to the same f64. Values with a shorter decimal representation print exactly.
- Floats work in `Vec<f64>` / `Vec<f32>`, `[f64; N]`, `&[f64]`, `HashMap<String, f64>`, `Option<f64>` / `Result<f64, E>`, struct/tuple/enum fields, and generic functions. `Box<f64>` is not supported yet.

### 4.3. SIMD vectors (`f32x4`, `f64x2`, `i32x4`, `i64x2`) — v4.8

Explicit 128-bit SIMD vector types (design: docs/design/V4.8.md).
`f32x4` is 4 lanes of `f32`, `f64x2` is 2 lanes of `f64`, `i32x4`
is 4 lanes of `i32`, `i64x2` is 2 lanes of `i64`. A vector is a
16-byte `Copy` value (two stack slots, lane 0 first), `Send` and
`Sync`. Vectors may be locals, parameters, return values, and
struct/tuple fields. They may **not** be elements of `Vec<T>`,
`Box<T>`, `Option<T>`, `Result<T, E>`, `HashMap`, `Mutex<T>`,
channels, arrays, or raw pointers, and may not cross a thread
boundary — those containers are single-slot, and the compiler
rejects a vector there with a clear error. User `impl` blocks on
vector types are not supported; write free functions. Printing a
vector with `{}` is an error; print its lanes via `extract`.

- **Operators** (both operands the same vector type; no scalar
  broadcast — use `splat`): `+ - * /` lane-wise, unary `-v`,
  bitwise `& | ^` lane-wise (mask algebra for float vectors),
  and compound assignment `+= -= *= /=`. Float arithmetic is
  IEEE (`x / 0.0` lanes are ±inf/NaN, no panic). Integer
  arithmetic wraps per lane; a zero integer divisor lane panics
  (`attempt to divide by zero`, exit 101) like scalar `/`, and
  `MIN / -1` wraps. `%`, `<<`, `>>`, `&&`, `||`, `!v` are compile
  errors. `== != < <= > >=` on vectors are compile errors — use
  the comparison methods.
- **Comparisons** return a mask vector of the same type (all-ones
  lane where the comparison holds, all-zero otherwise; float
  NaN lanes compare false except `cmp_ne`):
  `v.cmp_eq(w)`, `v.cmp_ne(w)`, `v.cmp_lt(w)`, `v.cmp_le(w)`,
  `v.cmp_gt(w)`, `v.cmp_ge(w)`. `mask.any() -> bool` (some lane
  set), `mask.all() -> bool` (every lane set), and
  `mask.select(a, b)` (lane-wise `mask ? a : b`).
- **Construction and lanes**: `f32x4::splat(x: f32)`,
  `f32x4::new(a, b, c, d)` (lane 0 first; arity follows the lane
  count), `v.extract(i) -> lane`, `v.insert(i, x) -> vector`
  (returns a new vector; `v` is unchanged), `v.reduce_add() ->
  lane`. `extract`/`insert` take a runtime index and panic
  (`index out of bounds`, exit 101) when it is out of range.
  Lane types are exact (`f32x4` lanes are `f32`, etc.); an `f32`
  lane is stored at true single precision inside the vector and
  widened back on `extract`. Float `reduce_add` association is
  not lane order (a shuffle tree), so rounding may differ from a
  scalar left-to-right sum.
- **Load/store**: `f32x4::load(data: &[f32], offset: i32)` and
  `v.store(data: &mut [f32], offset: i32)`; `&Vec<lane>` /
  `&mut Vec<lane>` are also accepted. `offset` is an element
  offset, bounds-checked like indexing (panic unless
  `0 <= offset` and `offset + lanes <= data.len()`). Ferra
  slice/Vec elements occupy one 8-byte slot each, so load/store
  gather/scatter lanes from their slots (converting between the
  slot representation and the packed lane); the arithmetic
  between them is fully vectorized.
- **Targets**: x86-64 only (SSE2, part of the x86-64 baseline —
  Linux, Windows, macOS Intel, freestanding, FerOS; both the
  direct emitter and `--emit-asm`). On `macos-aarch64` a program
  using vectors is a compile error (NEON is deferred). There is
  no auto-vectorization and no 256-bit AVX2 type in v4.8.

### 4.4. Data layout guidance — v4.9

No language change; this records the layout the optimiser
(v4.9, docs/design/V4.9.md §9) works with, so hot code can
be written to match it:

- Every value occupies 8-byte slots. Structs/tuples flatten
  fields into consecutive slots in declaration order;
  `Vec<T>` elements are one 8-byte slot each regardless of
  `T` (an `f32` element is stored widened, an `i32`
  sign-extended). There is no packed-element buffer yet, so
  SIMD `load`/`store` (§4.3) gather/scatter lanes from
  slots.
- **AoS vs SoA**: multi-slot elements in a `Vec` are not
  directly supported; the idiomatic layout is
  struct-of-arrays — one `Vec<f32>` per field — which is
  also the layout SIMD `load` wants (one vector per field,
  no shuffles).
- Iterate with a length guard the optimiser can prove,
  e.g. `while j < a.len()` for indexing and
  `while j + 4 <= a.len()` for `f32x4::load`, so bounds
  checks are eliminated under proof (never weakened).
- Keep accumulators in locals, not struct fields, and put
  hot struct fields first (field order is layout order).
  References to a struct field are not supported — pass the
  struct or the field value.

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

Flow-sensitivity (v1.1): a move in one `if`/`else` branch or `match` arm does not poison a use in the other branch — only one branch ever executes. A use *after* the branch still errors when the value may have been moved in either branch (maybe-moved counts as moved, like Rust).

### 5.4. What Does NOT Exist in Safe Code
- No pointer arithmetic with `+`/`-` operators, no pointer
  subtraction, no pointer ordering (`<`) — use `p.offset(n)` /
  `p.add(n)` / `p.sub(n)` (v3.1.0, §4.2), which are unchecked and
  require `unsafe`.
- No hidden `unsafe`: raw-pointer operations (deref, `read` /
  `write`, arithmetic, `read_volatile` / `write_volatile`,
  `Box::into_raw` / `Box::from_raw`, forming a pointer with
  `&raw`) outside an `unsafe { ... }` block or an `unsafe fn`
  are compile errors (v3.1.0). Inside `unsafe`, the programmer
  takes responsibility for whatever it contains: a null or
  misaligned dereference, an out-of-allocation offset, or a
  `&mut *p` aliasing a live safe `&mut` is undefined behaviour
  the compiler does not catch.
- No mutable globals

### 5.5. Lifetimes in v1 — Simplification Decision
- Inside one function: the compiler infers lifetimes, no `'a` annotations.
- Structs holding references: **forbidden in v1** (`struct Foo { r: &i32 }` is an error). To hold a reference, use an owned type (`String`, `Box`, an index, ...) or wait for v2.
- Functions returning a reference: v1 only allows returning a reference to an input parameter, following a simple rule (like Rust's lifetime elision). Complex cases are a compiler error, and the programmer must return an owned value instead.

## 6. Functions, Control Flow, Structs/Enums

- Functions: `fn name(param: Type, ...) -> ReturnType { ... }`, no return type means `()`.
- `fn main` must return `()` or `i32` (an `i32` return becomes the process exit code); `main` returning any other type is a compile error.
- `if` is an expression: `let x = if a > b { a } else { b };`
- `match` must be exhaustive: every variant of an enum (`Some`/`None`, `Ok`/`Err`, every variant of a user enum), both `true` and `false` for a `bool`, or a `_` arm must be present, or the compiler reports a located error naming the missing case. A match on an `i32` (or any other type) always requires a `_` arm — the compiler makes no attempt to prove integer exhaustiveness. A variant counts as covered only if its pattern arguments are all irrefutable (a binding, `_`, or `()`); a literal payload such as `Some(0)` does not cover `Some`. A match arm (or `if` branch) may be a bare `return` (v1.1): a diverging arm does not constrain the match's result type, so `match run() { Ok(code) => return code, Err(_) => 1 }` works in `fn main() -> i32`.
- Loops: `loop { ... }`, `while cond { ... }`, `for i in 0..10 { ... }`, `break`, `continue`.
- `struct` has fields only; methods come from `impl` blocks (v1.0,
  see below) — otherwise use free functions, e.g.
  `fn distance(p: Point) -> f64`.
- `impl` + methods (v1.0, extended in v1.1): `impl i32 / bool / String / f32 / f64 / Vec<i32|bool|String|f64> / Box<i32|bool> / Struct / Enum { fn method(&self / &mut self / self, ...) -> T { ... } }`.
  Method calls `obj.method(args)` auto-borrow the receiver for
  `&self` / `&mut self`. Method names must be unique across all
  `impl` blocks. `impl` on structs/enums works since v1.1: a struct
  method may take `&self`, `&mut self` (field assignment through
  `&mut self` works, e.g. `self.x += dx;`) or `self` by value; an
  enum method takes `&self` (match on `*self`) or `self`. A generic
  `impl` (`impl Pair<T>`) is still a compile error, as is `impl`
  on any other type.
- Generic methods (v1.1): a method may declare its own type
  parameters, e.g. `impl i32 { fn choose<T>(self, a: T, b: T) -> T { ... } }`
  or `impl Point { fn pick<T>(&self, a: T, b: T) -> T { ... } }`.
  They monomorphize like generic free functions: `T` is inferred
  from the call's non-receiver arguments, and the method body may
  only use operations valid for every `T` (same restriction as
  generic free functions).
- Simple generics (v1.0): generic free functions such as
  `fn id<T>(x: T) -> T { x }` are monomorphized per call site, for
  concrete instantiations (`i32`, `bool`, `String`, `Vec<i32>`, …).
  A generic body may only use operations valid for every `T`
  (return it, pass it on); arithmetic on a type parameter is a type
  error at the definition, and every type parameter must be inferable
  from a parameter type (there is no turbofish syntax in v1.0).
  Generic structs (`struct Pair<T> { ... }`) are supported since
  B0a (see `tests/generic_structs.fer`); a generic struct used
  without type arguments is a compile error.
- Real traits (v1.1): `trait Name { fn method(&self / &mut self / self, ...) -> T; }`
  declarations, `impl Trait for Type { ... }`, trait bounds on
  generic functions (`fn show_it<T: Show>(x: T) -> String { x.show() }`,
  multiple bounds with `+`: `fn f<T: Show + Doubled>(x: T) { ... }`),
  and static dispatch — every trait call monomorphizes to a free
  function named `__trait_{Trait}_{Type}_{method}`, so there are no
  vtables and no runtime cost. `Self` in a trait signature means the
  implementing type (`fn doubled(self) -> Self` on `i32` returns
  `i32`). The borrow checker treats a trait call by its self kind:
  by value moves the receiver, `&self` reads it, `&mut self` writes
  it. Two traits may share a method name, resolved by the receiver
  type; if one type implements two traits with the same method name
  the call is ambiguous (a compile error — v1.1 has no
  qualified-call syntax). A trait method name must not collide with
  an inherent method name, and may not be a builtin method name
  (`.len()`, `.to_string()`, …). Two impls of the same trait for
  types sharing a machine representation (`i32` + `i64`, `f32` +
  `f64`, `Vec<i32>` + `Vec<i64>`) are a compile error, because the
  IR erases those distinctions. Not in v1.1: trait objects (`dyn`),
  `impl Trait` argument/return types, associated types or constants,
  default method bodies, generic trait methods, trait methods
  without a `self` parameter, and a generic `impl Trait for
  Pair<T>` (see docs/design/V1.1.md). Example: `tests/traits.fer`.
  (Most of these landed in v4.0, next bullet.)
- Traits in v4.0 (see docs/design/V4.0.md for the full design): `dyn Trait`
  trait objects — a bare `dyn Trait` value is a heap box `[vtable, data]`
  and method calls dispatch through the vtable (one vtable per
  (trait, concrete type) pair actually used, methods in trait-declaration
  order); only object-safe traits may be used as `dyn` (all methods
  `&self` / `&mut self`, not generic, no `Self` except the receiver, no
  associated type in a signature); coercion from a concrete single-slot
  value to `dyn Trait` happens wherever the expected type is `dyn Trait`
  (let annotation, parameter, return, struct field, tuple element).
  `dyn` is never `Send` in v4.0 (no `dyn Trait + Send`, no `&dyn Trait`,
  no `Vec<dyn Trait>`, no downcasting). `impl Trait` return types — a
  function may return `impl Trait` when every return yields one concrete
  single-slot type that implements the trait; the caller sees only the
  trait's methods. Associated types and constants — a trait declares
  `type Item;` / `const N: i32;` (no defaults) and an impl must define
  every one (`type Item = i32;` concrete only, `const N: i32 = 42;`
  integer literal only); `Self::Item` / `Self::N` inside a trait or
  impl, `T::Item` in a generic function bounded by the trait,
  `Concrete::Item` / `Concrete::N` directly. Default trait method bodies
  — a trait may give a method a body and an impl may omit it (the body
  is checked per inheriting impl, with `Self` and associated types
  substituted); an impl may override it. Generic trait methods —
  `fn m<T: Bound>(&self, x: T)` in a trait and in its impls (same type
  parameters, names + bounds + order), monomorphized per call, `T`
  inferred from the arguments (no turbofish), never object-safe.
  Example: `tests/traits_assoc.fer`, `tests/traits_default.fer`,
  `tests/traits_generic_method.fer`, `tests/dyn_basic.fer`,
  `tests/impl_trait_basic.fer`.
- `unsafe` blocks (v1.0): `unsafe { ... }` parses, typechecks and
  runs as an ordinary block; since v3.1.0 it is the boundary for
  raw-pointer operations, `volatile` access and `asm!` (see
  §4.2, §6).
- `unsafe fn` (v3.1.0): `unsafe fn name(...) { ... }` — the whole
  body runs as if inside `unsafe`, and calling it requires an
  `unsafe` block at the call site (or an enclosing `unsafe fn`).
  `Box::into_raw` / `Box::from_raw` are `unsafe fn`s.
- `asm!` (v3.1.0): inline assembly, `unsafe` only, statement- or
  expression-level, returns `()`. Syntax:
  `asm!("mov {0}, {1}", out(reg) x, in(reg) 42)` — `{n}` are
  0-based positional placeholders (`{{`/`}}` escape literal
  braces); operands are `in(reg) expr` | `in("rdi") expr` |
  `out(reg) place` | `inout(reg) place` | `const(expr)` (a
  compile-time integer constant); options are
  `options(nostack, nomem, preserves_flags, readonly)`. Operand
  values are integers, `bool`, `char`, raw pointers or references
  only. `rsp`/`rip` may not be named as operand registers; a
  register named twice is a compile error. The direct emitter
  accepts only the whitelisted instruction set in docs/design/V3.1.md §5.5
  (anything else is a compile error); `--emit-asm` passes the
  template through to GNU `as` verbatim. Before `asm!` every live
  local is spilled to its stack slot. See docs/design/V3.1.md §5.
- Basic optimisation (v1.0): constant folding of integer literals in
  the IR (`1 + 2 * 3` folds to `7`); division/modulo by zero is never
  folded, so it still panics at runtime.
- `const`: `const MAX: i32 = 100;`
- Error handling: `Result<T, E>` + the `?` operator (propagate the error), `panic("...")` for unrecoverable errors.
  - `?` on `Option<T>` requires the enclosing function to return `Option<_>`; `?` on `Result<T, E>` requires it to return `Result<_, E>` with the **same** error type `E`. Using `?` in a function returning `()` (including `main`) is a located compile error. `Option`/`Result` values are **Move**, not Copy.
  - `?` moves its operand (a use after `o?` is a borrow-check error).
  - `Option`/`Result` are represented as a heap box `[tag:8][payload:8]`; `None` = tag 0, `Some` = tag 1, `Ok` = tag 0, `Err` = tag 1. Supported payload types: `i32`, `bool`, `f64`/`f32` (v1.1), `String`, `Box<i32|bool>`, `Vec<i32|bool|String|f64>`, `&[i32|bool|f64]`, nested `Option`/`Result`, `&T`, `()`, user enums, and (multi-slot box `[tag][slot0][slot1]...`) tuples (v4.2) and structs (v4.7) whose elements/fields are each single-slot supported payloads — so `Result<Row, PgError>` works, including `?` propagation and heap fields. Other payloads (arrays, `Vec<Vec<_>>`, structs/tuples with multi-slot fields) are compile errors. Equality on `Option`/`Result` is not supported.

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
- `Vec<T>` (Phase 5b, `T` is `i32`/`bool`/`String`, v1.1 adds `f64`/`f32`) is a heap header `[len][cap]` followed by one 8-byte slot per element; `push` grows it with `realloc`, doubling capacity. Indexing bounds-checks at runtime (panic, exit 101). An unannotated `Vec::new()` defaults to `Vec<i32>`, like an integer literal defaults to `i32`; `Vec<bool>` and `Vec<String>` need an annotation. `Vec<String>` drops its elements before freeing the header.
- A slice `&[T]` (Phase 5b, `T` is `i32`/`bool`, v1.1 adds `f64`/`f32`) is a heap `[ptr, len]` box viewing a Vec's buffer or a stack array (array slices are copied into the box — unobservable, since a borrowed array cannot be mutated). Slices are **Move** in v1, unlike Rust where `&[T]` is Copy: assigning a slice moves it, so its box is freed exactly once. `&v` / `&arr` produce a slice by default; a `&Vec<T>` value type also exists (B0c, G-29): it is a pointer to the Vec value's slot, produced when the context expects it — a `&self` / `&mut self` receiver on `Vec<T>`, a `&Vec<T>` parameter, annotation or return type — and it coerces to `&[T]` at value positions (call arguments, `let` annotations, returns, assignments). Supported slice forms: `&v`, `&arr`, `&v[a..b]`, `&arr[a..b]`, `&s[a..b]`, `&s` (reborrow). Not supported: open-ended ranges (`&v[..]`, `&v[..b]`, `&v[a..]`), inclusive ranges (`a..=b`), `&mut` slices, returning a slice borrowed from an owned Vec/array (it would dangle).
- A `HashMap<String, V>` (B0c, G-10) is a heap value, **Move** like `Vec<T>`. Keys are always `String`; values are integers, `bool`, `String` or (v1.1) `f64`/`f32`. See §8.

## 8. Modules & Minimal Standard Library (v1)

- One file = one module, `mod foo;` loads `foo.fer` from the same directory as the file that declares it (relative to the source file, never the working directory). Nested modules resolve relative to their own file. Each file is loaded at most once; a circular `mod` chain is a compile error naming the files. `pub` exports items; non-`pub` items are visible only inside their own module (a private type can still leak opaquely through a `pub` signature, but it cannot be named from another module). In single-file mode all modules are merged into a single flat namespace, so item names must be unique across the whole program. In project mode (v2.0, §8.1) each package gets its own namespace: items are mangled per package (`__ferra__{pkg}__{module}__{item}`), so two packages may define the same item name and both are usable via qualified paths.

### 8.1 Packages and the package manager (v2.0)

Full design: `docs/design/V2.0.md`. A **package** is a directory with a `ferra.toml` manifest and `src/` sources: a binary package has `src/main.fer` (or `src/bin/<name>.fer` for `[[bin]]` targets), a library package has a `[lib]` section and `src/lib.fer`. A **workspace** is a root manifest with `[workspace] members = [...]` (globs with single-segment `*`), optionally also a root package.

**Manifest (`ferra.toml`).** Hand-written TOML subset; sections `[package]` (`name`, `version` semver `MAJOR.MINOR.PATCH`, `edition`), `[dependencies]` (path dependencies: `name = { path = "../text-utils", version = "^0.1.0" }`; registry dependencies: `name = { version = "^0.2.0" }` or `name = { version = "^0.2.0", registry = "<path-or-file://-URL>" }`; git dependencies: `name = { git = "<url>", tag = "v0.2.0" }` — `rev` for a pinned commit, `tag` or `branch` for a moving ref; exactly one source kind per entry), `[lib]`, `[[bin]]`, `[workspace]`, `[windows]` (`icon = "path/to/app.ico"`, relative to the manifest: embedded as `.rsrc` RT_ICON + RT_GROUP_ICON id 1 in the `windows-x86_64` exe, read at build time and mixed into the incremental fingerprint; ignored on other targets; the Rust compiler only, the self-hosted one emits ELF and does not write PE). Package names are lowercase `a-z0-9` with `-`/`_` separators (`text-utils` and `text_utils` normalize to the same package); `std` is reserved. A version requirement is `^x.y.z` (caret), `=x.y.z` (exact), or absent (any version). A bare `version` is a registry dependency; `version` may also accompany `path` or `git` as a requirement on the resolved version. The default registry is `<ferra-home>/registry` (a local file-based registry: `<registry>/index/<name>` with lines `<version> <checksum> <dirname>`, package trees `<name>-<version>/`); `http(s)://` registry URLs are an error (remote registries are not supported yet). Git dependencies are cloned with the `git` CLI into `<ferra-home>/git/<fnv16(url@ref)>/` (`rev` is never re-fetched; `tag`/`branch` are re-fetched on non-offline builds). `[features]` declares optional features (v4.3.1): `default = [...]` plus named features whose entries enable other features, optional dependencies (`dep:<name>` — the only way an `optional = true` dependency is resolved; there are no implicit features), or dependency features (`dep/feature`, weak `dep?/feature`); dependents request features with `features = [...]` and may opt out of defaults with `default-features = false`; enabled features unify (union) across the graph, are recorded in `ferra.lock`, and gate items/modules with `#[cfg(feature = "...")]` (also `not(...)` / `all(...)` / `any(...)`); `--features` / `--no-default-features` / `--all-features` select root features. Unknown features are errors, never ignored. See docs/design/V4.3.1.md. `ferra` (compiler version) and `edition` compatibility are checked at resolution time.

**Resolution and lockfile.** Dependencies resolve to exactly one version per package (single-version rule); conflicting requirements, cycles, same-name-different-paths, duplicate normalized names, and self-dependencies are errors. Registry dependencies resolve from the registry index (highest version satisfying the requirement); git dependencies resolve from the cached checkout (the checkout's manifest must name the declared package). The resolved graph is recorded in `ferra.lock` (format version 1, sorted, one entry per package with `source = "path+..."` relative to the lockfile directory, `source = "registry+<name>@<version>"` for registry deps, `source = "git+<url>@<ref>"` for git deps, and an optional `checksum = "<hex>"` line for registry/git entries — the FNV-1a 64-bit tree checksum, integrity only, not cryptographic). `ferra build --locked` fails instead of updating a missing or out-of-date lockfile, and compares the checksum when both sides have one.

**Visibility and name resolution (the §5 rules).** Items are addressed as `pkg::item` (package name normalized: `text-utils::double` is written `text_utils::double` in source). Bare names resolve only within the current package; a bare call to a name defined only in a dependency is an error naming the qualified path. A qualified path naming a package that is not a direct dependency is an error ("not a dependency"). Only `pub` items are visible across packages; cross-package use of a non-`pub` item is an error naming the defining package. Two modules of one package defining the same bare name make a bare call ambiguous (error listing both candidates). Generic functions, traits, structs, and enums work across packages; a trait bound may be a qualified path (`fn f<T: text_utils::Printable>(x: T)`), and `impl pkg::Trait for Type` is allowed. Inherent methods on builtin targets (`impl i32`) are renamed per package and are not callable across packages in v2.0 — use a free function instead. Error messages always show qualified names (`text_utils::double`), never mangled internal names.

**CLI.** `ferra new <name> [--lib]` / `ferra init [--lib]` scaffold a package (`ferra.toml`, `src/main.fer` or `src/lib.fer`, `.gitignore` with `/target`); `ferra add <name> --path <dir> [--version <req>]` adds a path dependency (textual insertion, rest of the file byte-preserved); `ferra add <name> --version <req> [--registry <spec>]` adds a registry dependency (verifies it resolves, prints a note with the resolved version); `ferra add <name> --git <url> [--rev <rev> | --tag <tag> | --branch <branch>]` adds a git dependency (verifies with `git ls-remote` unless `--offline`). `ferra publish [--manifest-path <path>] [--registry <spec>] [--token <token>] [--dry-run]` publishes a package to a registry (no path dependencies; no branch git dependencies — pin `rev`/`tag`; the version must not already exist and must exceed the latest published version; `--dry-run` prints `would publish … (checksum <hex>)` and writes nothing). `ferra clean [--cache] [--ferra-home <dir>]` removes `target/` (prints `removed <path>`), `--cache` also removes `<ferra-home>/cache`; prints `nothing to clean` when there is nothing. Project mode: `ferra build` / `run` / `check` with no `.fer` argument walk up from the current directory looking for `ferra.toml`; `--manifest-path` points at a manifest file, `-p <package>` selects a workspace member, `--workspace` builds/checks every member, `--locked` verifies the lockfile, `--bin <name>` selects one binary, `--offline` resolves registry/git dependencies from the populated cache only, `--registry <url>` overrides the default registry, `--ferra-home <dir>` sets the per-user Ferra directory (default `$FERRA_HOME` else `$HOME/.ferra`; the Ferra-written compiler defaults to `./.ferra` under the cwd), `--target windows-x86_64` cross-compiles. Binaries go to `target/<name>` (`.exe` on Windows) next to the discovered manifest. Incremental builds (v3.4): a fingerprint file `<target>/.fingerprints/<normalized-name>.fp` (one line `<hex> <compiler-version> <target-triple>`, FNV-1a over the source set `ferra.toml` + `*.fer` mixed with the compiler version and target) decides staleness per package; a build whose every package is current and whose binaries all exist prints `fresh <path>` per binary and skips compilation entirely, otherwise it prints `stale: <names>` and builds, then writes fingerprints. `ferra build foo.fer` remains single-file mode: unchanged v1.3 behaviour, no manifest lookup, no mangling.

**Not in v2.0:** version ranges beyond caret/exact, `[dev-dependencies]` / `[build-dependencies]`, features, build scripts (a package cannot run code at build time — deliberate, for security), or loading projects in the Ferra-written compiler — that port is done (P0–P8, verified 2026-12-09: the Ferra-written compiler loads v2.0 projects, port-stage2 vs port-stage3 byte-identical; see docs/self-hosting/PORT-V2.0.md). Registry/git dependencies, `ferra publish`, `ferra clean`, and incremental builds landed in v3.4 (see above and docs/design/V3.4.md); `[features]` landed in v4.3.1 (docs/design/V4.3.1.md).
- v1 stdlib (implemented as compiler builtins / runtime helpers, not Ferra source):
  - `println!`, `print!`, `eprintln!`, `eprint!` (v1.1: the `e` variants print to stderr), `panic!`
  - `format!` (B0b, see below)
  - `String`, `Vec`, `Box`, `Option`, `Result`, `HashMap<String, V>`
    (B0c, see below)
  - `std::env::args() -> Vec<String>` — the OS argv (program name first, then the arguments; arguments passed to the program follow `--` on the `ferra run` command line, e.g. `ferra run examples/wc.fer -- input.txt`).
  - `std::fs::read_to_string(path: &str) -> Result<String, String>` — reads a whole file as a `String`; on failure returns `Err("cannot open file")` or `Err("cannot read file")`.
  - `std::fs::write(path: &str, content: &str) -> Result<(), String>` (B0b) — creates or truncates the file and writes the whole content; on failure returns `Err("cannot open file")` or `Err("cannot write file")`. The content is only borrowed.
  - `std::fs::write_bytes(path: &str, bytes) -> Result<(), String>` (B0b) — writes raw bytes, where `bytes` is a `Vec<u8>` (any `Vec` of integers works — each element's low byte is written) or a `&[u8]` slice (`&v`, `&v[a..b]`). This is the form a compiler uses to write ELF output. Same `Err` messages as `write`.
  - `std::fs::set_executable(path: &str) -> Result<(), String>` (B0b) — marks a file executable (mode `0o755`); on failure returns `Err("cannot set executable")`. A compiler writes its output with `write_bytes` and then calls this.
  - `std::fs::append(path: &str, content: &str) -> Result<(), String>` and `std::fs::append_bytes(path: &str, bytes) -> Result<(), String>` (v4.6) — the `write` / `write_bytes` shapes (content may also be `String`; `bytes` is a `Vec<u8>` or `&[u8]`; both arguments only borrowed) with append semantics: the file is created (mode `0o644`) if missing, never truncated, and every write lands at the then-current end of file (`O_APPEND` on Linux/macOS, `FILE_APPEND_DATA` + `OPEN_ALWAYS` on Windows). Same `Err` messages as `write`. Available on every hosted target (Linux, Windows, macOS x86-64/ARM64 — Windows/macOS structural verification only); a compile error in freestanding mode like the rest of `std::fs`.
  - Time (v4.2 + v4.6, see docs/design/V4.6.md): `std::time::unix_now() -> i64` (whole Unix epoch seconds, since v4.2), `std::time::unix_now_parts() -> (i64, i32)` (epoch seconds + nanoseconds `0..=999999999`, from one wall-clock read so the parts always belong to the same instant), `std::time::unix_now_millis() -> i64` (epoch milliseconds), `std::time::monotonic_nanos() -> i64` (a monotonic instant value: nanoseconds from `CLOCK_MONOTONIC`, unspecified origin, never goes backwards, unaffected by wall-clock adjustments — instants are only meaningful relative to each other, and duration arithmetic is subtraction: `later - earlier` is a duration in nanoseconds), `std::time::elapsed_nanos(start: i64) -> i64` (`monotonic_nanos() - start`), `std::time::elapsed_millis(start: i64) -> i64`. There is no `Instant`/`Duration`/`SystemTime` builtin type and no `std::time::sleep` — sleeping is `std::thread::sleep(ms: i32)` (v3.2) / `std::future::sleep` (v4.0). Runtime: `clock_gettime` (Linux raw syscall 228, no libc; macOS x86-64 and ARM64 via libSystem; `CLOCK_MONOTONIC` is 1 on Linux, 6 on Darwin); Windows (v4.11) uses `GetSystemTimeAsFileTime` for the wall clock (100 ns resolution — the nanosecond part is a multiple of 100) and `QueryPerformanceCounter`/`QueryPerformanceFrequency` for the monotonic clock. On clock failure the value is 0. Nanosecond totals are `i64` (wall-clock total overflows in April 2262; monotonic after ~292 years of uptime; `unix_now` seconds have no practical limit). **Target support: every hosted target** (Linux, Windows x86-64, macOS x86-64, macOS ARM64; macOS structural verification only, Windows verified under Wine when available); `std::time` is a compile error in freestanding mode.
  - Path (v4.7, see docs/design/V4.7.md): pure string functions, `/`-separated on every target (`\` is an ordinary character), implemented in the Ferra prelude (no libc, every target including freestanding): `std::path::join(a: &str, b: &str) -> String` (absolute `b` wins; exactly one separator; empty `a` yields `b`, empty `b` yields `a`), `std::path::parent(path: &str) -> String` (`""` if none; `parent("/a")` is `"/"`), `std::path::file_name(path: &str) -> String` (`""` for `"/"` / `""`), `std::path::stem(path: &str) -> String` (file name minus extension; a leading-dot name like `.hidden` is all stem), `std::path::extension(path: &str) -> String` (`""` if none, no dot), `std::path::split(path: &str) -> Vec<String>` (non-empty components), `std::path::is_absolute(path: &str) -> bool`. Trailing slashes are ignored by parent/file_name/stem/extension except root `/`.
  - Float math (v4.7): methods on `f64`/`f32` — `x.sqrt()`, `x.pow(y)`, `x.exp()`, `x.log()` (natural), `x.sin()`, `x.cos()`, `x.tan()`, `x.floor()`, `x.ceil()`, `x.round()` (half away from zero), `x.abs()` — and the same set as free functions `std::math::sqrt(x)` etc., plus `std::math::pi() -> f64` and `std::math::e() -> f64`. Implemented in Ferra in the prelude (no libc anywhere, every target including freestanding; an inherent method of the same name wins over the builtin, trait methods with these names are rejected as builtin names). Relative error < 1e-12 for well-conditioned inputs in the tested ranges; this is not a correctly-rounded libm and last-ulp differences from C libm are expected. Edge cases: `sqrt(negative)` is NaN, `log(0)` is -inf, `log(negative)` is NaN, exp overflow is inf, `sin`/`cos`/`tan` of ±inf is NaN, `pow(x, 0)` and `pow(1, y)` are 1.
  - `Vec` sort (v4.7): `v.sort()` — stable merge sort, ascending, in place, for `Vec<i32|i64|f64|f32|String|bool>` (`String` lexicographic byte order, `bool` false < true, floats by `<` with NaN greater than every number so the order is total). Works on fields (`s.v.sort()`); the Vec must be a mutable place or behind `&mut`. Prelude implementation, every target.
  - IO (v4.7): existing `std::io::read_stdin_line() -> Result<String, String>` / `read_stdin_bytes(n: i32)`, plus `std::io::read_all() -> Result<String, String>` (stdin to EOF), `std::io::read_fd(fd: i32, n: i32) -> Result<String, String>` (one read of up to `n` bytes; short reads returned as-is; `Ok("")` at EOF or `n == 0`; `n < 0` is `Err("invalid read size")`; failure `Err("cannot read fd")`), `std::io::write_fd(fd: i32, s: &str) -> Result<(), String>` (write-all; `Err("cannot write fd")`), `std::io::close_fd(fd: i32) -> Result<(), String>` (`Err("cannot close fd")`). Buffered (8192-byte buffer, prelude structs `BufReader`/`BufWriter`, fields are an implementation detail): `std::io::buf_reader_stdin() -> BufReader`, `std::io::buf_reader_file(path: &str) -> Result<BufReader, String>`, `r.read_line(&mut self) -> Result<String, String>` (no `\n`; `""` at EOF; final partial line returned; `\r` not stripped), `r.read_bytes(&mut self, n: i32) -> Result<String, String>` (accumulates to `n` or EOF), `std::io::buf_writer_stdout() -> BufWriter`, `std::io::buf_writer_stderr() -> BufWriter`, `std::io::buf_writer_file(path: &str) -> Result<BufWriter, String>` (truncate), `std::io::buf_writer_append(path: &str) -> Result<BufWriter, String>`, `w.write(&mut self, s: &str)`, `w.write_line(&mut self, s: &str)`, `w.flush(&mut self)` (all `-> Result<(), String>`). **No drop-flush** (Ferra has no `Drop` trait): call `flush()` explicitly or buffered data is lost. A program that defines an inherent `write` method may shadow `BufWriter.write`. Target support: every hosted target (Linux, Windows x86-64, macOS x86-64, macOS ARM64; macOS structural only); compile error in freestanding mode. On Windows (v4.11) fds 0/1/2 are the standard handles and a buffered file's fd is the Win32 `HANDLE` itself (truncated to `i32`); `close_fd(0|1|2)` is `Ok` without closing the process's standard handle, and pipe EOF (`ERROR_BROKEN_PIPE`) reads as `Ok("")` like Linux.
  - Process (v4.5 `run_capture`, v4.7 full API; **Linux x86-64 only**, compile error elsewhere/freestanding): `std::process::spawn(path: &str, arg: &str) -> Result<i64, String>` (pid), `std::process::wait(pid: i64) -> Result<i32, String>` (exit code, or `128 + signal`), `std::process::spawn_pipe(path: &str, arg: &str) -> Result<(i64, i32), String>` ((pid, stdout read fd); read with `std::io::read_fd`, then `close_fd`, then `wait` — the caller owns the fd), `std::process::id() -> i64`, `std::process::exit(code: i32) -> i32` (never returns). One argument only (argv arrays are future work); exec failure in the child exits 127, so `spawn` succeeds and `wait` returns 127. Errors: `Err("cannot spawn process")`, `Err("cannot wait for process")`.
  - Vec batch (v4.10): `v.pop() -> Option<T>` (`None` on empty),
    `v.insert(i, x)` (`0 <= i <= len`), `v.remove(i) -> T`,
    `v.swap_remove(i) -> T` (out of bounds panics, exit 101),
    `v.truncate(n)` (negative panics; `n >= len` is a no-op; keeps
    capacity; `Vec<String>` elements past `n` are freed, other heap
    element types may leak inner buffers), `v.clear()` (truncate
    to 0, keeps capacity), `v.capacity() -> i32`,
    `v.reserve(additional)` (geometric, negative panics), and
    `v.sort_by(cmp)` where `cmp` is a bare fn name, a closure, or a
    `fn(&T, &T) -> i32` value (negative = first argument sorts
    earlier; stable merge sort). Mutating ops need a mutable
    place or `&mut Vec<T>`, like `push`.
  - Iterator adapters (v4.7, closures v4.11): `xs.map(f) -> Vec<U>` (`f: fn(T) -> U`), `xs.filter(f) -> Vec<T>` (`f: fn(T) -> bool`), `xs.fold(init, f) -> A` (`f: fn(A, T) -> A`), `xs.collect() -> Vec<T>` (a copy; `String` elements cloned), for `T`/`U`/`A` in `{i32, i64, f64, String, bool}`. `f` is a bare top-level/module `fn` name, a closure literal (parameters inferred from the element type), or any `fn`-typed value; generic/async adapter functions are compile errors. Adapters are eager; `collect()` exists for API parity and does not make them lazy. The source Vec is borrowed, not consumed; `String` elements are cloned into `f`. A closure passed to an adapter on `xs` may not capture `xs` itself.
  - Closures (v4.11, see docs/design/V4.11.md): lambda literals `|x, y| expr`, `|x: i64| -> i64 { ... }`, `|| expr`; the value type is `fn(T, U) -> R` (`fn(T)` for unit return), usable in annotations, parameters, returns, struct fields, tuples, `Vec<fn(..) -> ..>`, `Option`/`Result` payloads, `HashMap` values, and `Box<fn(..) -> ..>` (dropping the `Box` frees the box only and leaks the environment, like other heap payloads in a `Box`). Capture is **by value only**: Copy captures are copied (the original stays usable), heap captures are moved into the environment (later use is use-after-move); captures are read-only inside the body (no assignment, no `&mut` borrow, no moving out — clone for an owned copy) and every closure is `Fn`-like (callable repeatedly; no `FnMut`/`FnOnce`, no `move` keyword, no capture by reference, capturing a borrowed local such as an `&str` is rejected). Parameter/return types come from annotations or the expected `fn` type at the use site, otherwise a compile error asks for an annotation. A bare top-level/module fn name coerces to a matching `fn` type where one is expected (generic/async/unsafe fns are rejected as values). Closures may escape (returned, stored, passed), nest (Copy capture-of-capture only), and be called through variables, struct fields, `Vec` indices, and `(*box)(args)`. Parameters, returns, and captures must be single-slot types (integers, floats, bool, char, `String`, `Vec`, `HashMap`, `Box`, `&str` as parameter/return, `dyn Trait`, `fn(..) -> ..`, `Option`/`Result` and other single-slot handles); structs, tuples, arrays, slices, SIMD vectors, and user enums are rejected there. A closure inside a generic function must have concrete parameter/return/capture types (not mentioning the enclosing type parameters), but `fn apply<T>(f: fn(T) -> T, x: T) -> T` works. Closures are not `Copy`, not printable/comparable, never `Send`/`Sync`, and cannot be passed to `std::thread::spawn`/`scope` (bare fn names only there). Recursive closures, `dyn Fn`, generic `F: Fn(..)` bounds, and async closures are not supported.
  - Multithreading (v1.2, see docs/design/V1.2.md for the full design):
    - `std::thread::spawn(f, arg) -> JoinHandle<T>` — spawns a thread running the named free function `f` (one owned argument, no closures, no generic thread functions); `h.join() -> T` consumes the handle and returns the thread's value. Dropping a handle without joining detaches the thread. A panic in any thread, or `main` returning, ends the whole process (exit 101 on panic).
    - `Mutex<T>` (`Mutex::new(v)`, `Copy` handle to a heap box) and `MutexGuard<T>` (`m.lock() -> MutexGuard<T>`; `*g` is the protected value, unlocked when the guard drops). `Mutex` can only protect an integer, `bool`, `char`, `f32`/`f64` or `String` in v1.2. Only one guard per mutex may be live per function (borrow checker).
    - `Send`/`Sync` are compiler-known predicates, not traits: only owned, single-slot values cross a thread boundary — no `&T`, `&mut T` or `&[T]` at any depth, no `MutexGuard`, no struct/tuple/array/user-enum argument or return value. Violations are compile errors (exact messages in docs/design/V1.2.md §2.4).
    - Not in v1.2: channels, `async`/`await`, user-facing atomics, thread-local storage, scoped threads, `try_lock`, poisoning, `sleep`/`yield`. (All but `async`/`await` and thread-local storage landed in v3.2, below.)
  - Concurrency, complete (v3.2, see docs/design/V3.2.md for the full design):
    - Atomics — `std::sync::atomic::AtomicBool` / `AtomicI32` / `AtomicUsize` (`AtomicUsize` holds an `i64`; there is no `usize` type). `AtomicBool::new(b)` / `AtomicI32::new(n)` / `AtomicUsize::new(n)`, `load()`, `store(v)`, `compare_exchange(expected, desired) -> bool`. Sequential consistency only; no `fetch_add`, no weaker orderings, no generic `Atomic<T>`. Atomics are `Copy`, `Send` and `Sync`.
    - `std::thread::sleep(ms: i32)` (at-least-ms, `ms <= 0` returns at once) and `std::thread::yield_now()`. On Linux/macOS x86-64 backed by `nanosleep` / `sched_yield`; on Windows by `Sleep`. Not supported on macOS ARM64 yet (compile error).
    - Scoped threads — `std::thread::scope(f, &x)` / `(&mut x)`: spawns the thread and joins it inside the call, so the thread function may borrow from the parent scope. The thread function takes exactly one borrowed argument (`&A` / `&mut A`, single-slot `A`) and must not return a borrowed value. An owned argument, an owned-param function, a borrowed return, or a borrow that dies before the join are compile errors (exact messages in docs/design/V3.2.md §3.4).
    - Channel upgrades — `tx.try_send(v) -> bool` (false = full; the value is not consumed at runtime, but the checker conservatively treats it as moved), `rx.try_recv() -> Option<T>` (`None` = empty OR closed-and-drained), `std::sync::mpsc::select(rx1, rx2) -> (i32, Option<T>)` (exactly 2 receivers, same `T`, borrowed; first wins on a tie or on close), `std::sync::mpsc::unbounded_channel() -> (Sender<T>, Receiver<T>)` (linked-list queue; the bounded channel stays the default with exact semantics).
    - `Mutex` upgrades — `m.try_lock() -> Option<MutexGuard<T>>` (`None` if contended or poisoned) and `m.is_poisoned() -> bool`. Poisoning rule: `lock()` on a poisoned mutex panics (`mutex is poisoned`, exit 101). **Honest limitation: in v3.2 no path can poison a mutex**, because any panic exits the whole process (no unwinding) — the word, the checks, and the API exist, but the state is currently unreachable. The Linux `Mutex` now blocks on a futex instead of spinning (a thread blocked on a contended mutex consumes ~0 CPU, measured); Windows (SRWLOCK) and macOS (pthread_mutex) behaviour is unchanged.
    - Send-on-closed is unchanged: `send` / `try_send` on a closed channel still panic (`send on closed channel`, exit 101). Whether to keep the panic or return `Result<(), T>` is open decision Q7/B8, pending Dat (§12).
    - Not in v3.2: `async`/`await`, `Condvar`, thread pools, `fetch_add`, weaker atomic orderings, multi-thread scopes, `select` over 3+ receivers or with timeouts. (`async`/`await` and `Condvar` landed in v4.0, next bullet.)
  - Async/await + Condvar (v4.0, see docs/design/V4.0.md for the full design):
    - `async fn name(params) -> T { ... }` — calling it returns a `Future<T>` at once (eager: the body starts running on a new OS thread immediately, via the v3.2 `spawn` machinery); `expr.await` inside an `async fn` consumes the future and joins it (an `await` outside an `async fn` is a compile error); `std::future::block_on(fut) -> T` is the synchronous entry point from `fn main`; `std::future::sleep(ms: i32) -> Future<()>` awaits a sleep. Async parameters and returns must be single-slot, `Send`, reference-free values; no generic async fns, no `async main`, no async methods or trait methods, no `unsafe async fn`. A dropped future detaches its thread (like dropping a `JoinHandle`). Async is not available in freestanding mode. **Honest limitation: v4.0 futures are thread-backed, not a state-machine/cooperative executor** — each live future costs one OS thread; the state-machine transform is deferred future work.
    - `std::sync::Condvar` — `Condvar::new()`, `cv.wait(guard: MutexGuard<T>) -> MutexGuard<T>` (atomically unlocks and waits, re-locks before returning; Mesa semantics — always re-check the condition in a loop, spurious wakeups are possible), `cv.notify_one()`, `cv.notify_all()`. `Condvar` is a `Copy` handle like `Mutex`. Implemented on Linux (futex), Windows (`SleepConditionVariableSRW`) and macOS x86-64 (`pthread_cond_*`); a compile error on macOS ARM64 and in freestanding mode.
    - Not in v4.0: generators/coroutines, multiple executors, `select!` / `join!`, `Future` combinators, `Condvar::wait_timeout`, thread pools, `fetch_add`.
  - Channels (v1.3, see docs/design/V1.3.md for the full design):
    - `std::sync::mpsc::channel(cap: i32) -> (Sender<T>, Receiver<T>)` — a bounded multi-producer, single-consumer channel (one heap box, futex-based blocking, no libc, no pthread). `T` must be an owned, single-slot, `Send` value (no `&T`, no `MutexGuard`, no struct/tuple/array/user-enum); `T` is inferred from the context or from the first `send`, and defaults to `i32` when unknowable. `cap` must be positive — `channel(0)` or a negative capacity panics (`channel capacity must be positive`, exit 101).
    - `tx.send(v)` blocks when the channel is full and moves `v` into the channel; `rx.recv() -> Option<T>` blocks when the channel is empty and returns `Some(v)`, or `None` once all senders have dropped and the channel is drained. `tx.clone()` returns another `Sender<T>`; `Receiver` cannot be cloned. `Sender` and `Receiver` are `Move` (not `Copy`); `Sender` is `Send` when `T` is `Send`, neither is `Sync`.
    - Close semantics: dropping the `Receiver` closes the channel — a later `send` panics (`send on closed channel`, exit 101). Dropping all `Sender`s makes a drained `recv` return `None`. Sender/receiver handles may be held in structs and drop with them, but they may not cross a thread boundary (multi-slot).
    - Not in v1.3: unbounded channels, `try_send`/`try_recv`, `select`, channels of borrowed/multi-slot values, destructuring-free field moves out of tuples (use `let (tx, rx) = ...`).
  - Networking (docs/design/NET.md §1; Linux + Windows, see docs/design/NET.md for the full design):
    - `std::net::TcpListener::bind(addr: &str) -> Result<TcpListener, String>` — binds and listens (backlog 128); `listener.accept() -> Result<TcpStream, String>` blocks until a connection arrives.
    - `std::net::TcpStream::connect(addr: &str) -> Result<TcpStream, String>`; `stream.read_up_to(max: i32) -> Result<Vec<u8>, String>` reads once (empty `Vec` = EOF; `max <= 0` is `Err("invalid read size")`); `stream.write_all(bytes) -> Result<(), String>` and `stream.write_all_str(s: &str) -> Result<(), String>` loop internally until all bytes are written.
    - `std::net::UdpSocket::bind(addr: &str) -> Result<UdpSocket, String>`; `sock.send_to(bytes, addr: &str) -> Result<i32, String>`; `sock.recv_from(max: i32) -> Result<(Vec<u8>, String), String>` returns the datagram and the sender as `"a.b.c.d:port"` (a datagram longer than `max` is truncated).
    - `String::from_utf8(bytes: Vec<u8>) -> Result<String, String>` — full UTF-8 validation (`Err("invalid utf-8")` on overlong forms, surrogates, or code points above U+10FFFF).
    - Addresses are literal IPv4 `"a.b.c.d:port"` only, plus `"localhost"` for 127.0.0.1 — no DNS, no IPv6. All three socket types are `Move`, single-slot heap-box handles (the fd closes on drop), `Send` (usable as a `spawn` argument), not `Sync`/`Copy`. Errors are fixed `Result<String>` messages (`"invalid address"`, `"cannot bind address"`, `"cannot connect"`, `"accept failed"`, `"read failed"`, `"write failed"`, `"send failed"`, `"recv failed"`). Runtime: raw `socket`/`connect`/`accept`/`sendto`/`recvfrom`/`bind`/`listen`/`read`/`write`/`close` syscalls, no libc, in both emitters; SIGPIPE is ignored in `_start` so a write to a closed socket returns `Err("write failed")` instead of killing the process. On Windows (`--target windows-x86_64`, since 2026-12-17, docs/design/NET.md §1.9) the same API runs over Winsock 2 (`ws2_32.dll`, lazy `WSAStartup`) with the same error strings, including the v4.2 extensions below; verification there is structural/disassembly only so far (no Wine/real-Windows execution yet). `std::net` is a compile error on macOS and FerOS.
    - Not in v1, added in v4.2 (docs/design/V4.2.md §1): IPv6 (`"[ipv6]:port"`), `shutdown(how)`, `try_clone()`, `set_read_timeout(ms)` / `set_write_timeout(ms)` (`Err("timed out")`), `set_nonblocking(bool)` (`Err("would block")`), `local_addr()`; DNS is the `packages/dns` library over UDP, TLS the `packages/tls` library. The Windows runtime implements all of these (§1.9); one platform difference: an oversized UDP datagram is truncated on Linux but fails with `Err("recv failed")` on Windows (`WSAEMSGSIZE`).
  - HTTP library (docs/design/NET.md §2 + §3, 2026-12-10, unreleased) — a Ferra package, not a compiler builtin (`packages/http/`, with the example server in `packages/hello-server/`):
    - `Request` / `Response` structs (`HashMap<String, String>` headers, lower-cased keys); `http::empty_request() -> Request`; `http::read_request(stream: &mut TcpStream, req: &mut Request) -> Result<(), String>` (8 KiB header cap, 1 MiB body cap → 413, chunked → 400) and the string-level `http::parse_request(raw: &str, req: &mut Request) -> Result<(), String>` (same caps and error strings); `http::write_response(stream: &mut TcpStream, resp: &Response)` emits one `String` with fixed header order, always `Content-Length` + `Connection: close`. Response constructors are free functions (`http::response_text` / `response_html` / `response_json` / `response_status`) — associated functions do not exist in v1.0. Minimal JSON: fragment-composing encode helpers (`json_escape`, `json_int`, `json_bool`, `json_field`, `json_object`, `json_array`) + flat-object-only `json_get_string` / `json_get_int` (i32 only). Routing is a hand-written `if`/`else` chain; threading is one thread per connection; handlers are stateless in v1.
    - The out-parameter shape (`read_request` / `parse_request` taking `&mut Request`) is as-built: user structs cannot be `Result` payloads in codegen v0.1 (see docs/design/NET.md §7 Q12). String range slicing (`&s[a..b]`, owned copy since v4.10); `mut` parameters do not parse (Q11); never take `&` of a struct field (Q13).
    - Example server: binds `127.0.0.1:18080`; `GET /` → 200 HTML (166 bytes total), `GET /api/hello` → 200 JSON `{"message":"hello, ferra"}` (116 bytes), unknown path → 404 (116 bytes), wrong method on a known path → 405 (134 bytes); golden files in `packages/hello-server/golden/`.
    - Not in v1: TLS, WebSocket, HTTP/2, chunked transfer encoding, keep-alive, DNS, IPv6, timeouts, static files, full JSON, router/middleware, Windows/macOS. The §5.2 smoke gate (docs/design/NET.md §7 Q15 + Q16) was blocked under both emitters by pre-existing compiler bugs — concurrent heap allocation in spawned threads corrupted memory — and was fixed on 2026-12-10 (allocator lock: `ferra_alloc`/`ferra_free` under a futex lock in the direct emitter; the asm emitter now uses the same `ferra_alloc` instead of libc `malloc`; the Ferra-written compiler ported the same lock the same day, `ferra-src-clean/codegen_runtime.fer`, re-bootstrapped with port-stage2 vs port-stage3 byte-identical); the smoke test runs un-ignored in both emitters, while the hello-server `curl` tests (sequential requests, external client) pass reliably.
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
  floats (v1.1, printed as in §4.1), `bool`, `String`/`&str`, or a
  `char` literal (which formats as the character itself). A `char`
  *variable* formats as its numeric code, exactly like `println!`
  — a `char` is an integer at IR level — so build a one-character
  string with `String::push(c)` instead.
  `format!` with no placeholders and no arguments returns a copy of
  the literal.
- `s.push_str(x: &str)` / `s.push_str(x: String)` appends in place
  (the `String` must be in a mutable place); `s.push(c: char)`
  appends one character. Both also work on a struct field
  (`p.name.push_str("…")`). Since v4.10 appends are amortized:
  spare capacity is used in place, growth is geometric
  (`max(2*len, len+additional, 16)`), and `+=` / `format!`
  accumulation share the same path. `String::new() -> String`,
  `String::with_capacity(n: i32) -> String` (negative `n` panics,
  exit 101), `s.capacity() -> i32` (usable byte capacity; also on
  `&String`, not on `&str`), `s.reserve(additional: i32)` (mutable
  place; negative panics), `s.push_byte(b: i32)` (low byte).
  String slicing (v4.10): `s[a..b]` and `&s[a..b]` on `String` /
  `&str` produce an owned `String` copy of the byte range,
  bounds-checked (`0 <= a <= b <= len`, else panic exit 101); the
  range may split UTF-8, like `s[i]` byte indexing. This deviates
  from Rust borrowing slices because `&str` has no offset field.
  Open-ended and inclusive ranges remain unsupported.
- `x.to_string() -> String` on integers, floats (v1.1, as in §4.1),
  `bool`, `String` and `&str` (decimal for integers,
  `"true"`/`"false"` for `bool`). On a `char` *literal* it gives the
  one-character string; on a `char` variable it gives the numeric
  code, as with `format!`.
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
  `"".split("")` gives an empty `Vec` rather than Rust's `["", ""]`),
  `.lines() -> Vec<String>` (v1.1; splits on `\n`, strips a trailing
  `\r` per line, and a trailing newline produces no extra empty line
  — `"a\nb\n".lines()` is `["a", "b"]`), `.to_lowercase()` /
  `.to_uppercase() -> String` (v1.1; ASCII only, non-ASCII bytes pass
  through unchanged), `.clone() -> String` (v1.1; a copy of the string).
- `String` ordering (v1.1): `< <= > >=` on `String`/`&str` in any
  combination compare lexicographically, byte-wise (shorter-is-less
  on a common prefix), like `==`/`!=` already do.
- `char` arithmetic (v1.1): `+ - * / %` on `char` values is integer
  arithmetic on code points and returns a `char`, so `'a' + 1` is
  `'b'` and `c - '0'` is the digit value; an integer literal where a
  `char` is expected is a `char` literal (`let c: char = 65;`).
  `c.to_ascii_lowercase()` / `c.to_ascii_uppercase() -> char`
  (v1.1) map ASCII letters, leaving other characters unchanged.
  Compound assignment (`+=` etc.) works on `char`.
- `String == &str` and `String != &str` compare by contents in
  either order (previously both were rejected).
- Known limitations (B0b): `push_str`/`push` on a `Vec<String>`
  element stores the new string but leaks the old element's buffer
  (no double free, just a leak); `.chars()` is not provided — iterate
  with `for i in 0..s.len() { let c = s[i]; … }`; `.join()`,
  `.replace()` are not provided — both are expressible in Ferra with
  `+`/`push_str` and a loop. (v4.10 removed the old no-capacity
  limitation; binary `+` still allocates a fresh buffer.)
- No networking, regex, or JSON library in v1.

### HashMap (B0c)

- `HashMap<String, V>` is a string-keyed map with `V` an integer,
  `bool`, `String` or (v1.1) `f64`/`f32` (a single 64-bit slot per
  value). It is the builtin the Ferra compiler itself needs for its
  symbol tables (G-10). Iteration order is insertion order of live
  entries.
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
  - `m.keys() -> Vec<String>` (v1.1) — the live keys, in insertion
    order (removed keys are skipped).
  - `m.values() -> Vec<V>` (v4.7) — the live values, in the same
    insertion order, so `m.keys()[i]` pairs with `m.values()[i]`
    (`String` values are cloned).
  - `m.entries() -> Vec<(String, V)>` (v4.11) — the live
    key/value pairs, in the same insertion order (removed
    entries are skipped); keys are cloned and `String` values
    are cloned, so the result is independent of the map.
    `Vec<(...)>` is supported when every tuple field is
    single-slot (integer, `bool`, `String`, float); elements
    are stored boxed. Indexing clones the tuple, `v[i].0` /
    `v[i].1` read and write the element's fields in place,
    and `push` / `insert` / `pop` / `remove` / `swap_remove` /
    `truncate` / `clear` / `for` / `vec![(...), ...]` work as
    for other Vecs. `sort()`, `sort_by()`, `map` / `filter` /
    `fold` and slices of tuple elements are not supported.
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
  integers / `bool` / `String` / `f64` / `f32` (no `Vec` or struct
  values); no `HashSet`.

### 8.2. Freestanding mode (v3.1.0)

- Target `--target freestanding-x86_64` (`freestanding = true` in
  the `[package]` section of `ferra.toml` implies the target
  unless an explicit `--target` is given; a mismatch is an
  error). `ferra new <name> --freestanding` scaffolds a kernel
  project. `ferra run` refuses a freestanding binary.
- Entry: exactly one of `fn main()` (the compiler generates
  `_start`, which sets up the stack and calls `main`; `main`
  must return `()`) or `fn kernel_main()` (no generated `_start`;
  the ELF entry is `kernel_main` itself). A `kernel_main`
  program warns that the bootloader's stack must be set up with
  `asm!` before using locals.
- Runtime: a single `PT_LOAD` (RWE) ELF, no `INTERP`, no dynamic
  section, sections `.text` (at `0x100000` by default),
  `.rodata`, `.data`, `.bss` (a 64 KiB stack reservation).
  `--boot multiboot2` puts a Multiboot2 header at the start of
  `.text` (60 bytes: magic `0xE85250D6`, address tag, entry-address
  tag, end tag). `--linker-script <file>` accepts the subset in
  docs/design/V3.1.md §1.6 (`ENTRY`, `.text` address, `__ferra_heap_start` /
  `__ferra_heap_end` / `__ferra_stack_top`). `ferra_boot_info()
  -> usize` returns the saved Multiboot2 info pointer, or `0`
  with no boot method; it is a compile error in hosted mode.
- Allocator: a bump allocator over a 16 MiB heap after the image
  (`ferra_alloc` aligns to 8, `ferra_free` is a no-op,
  `ferra_realloc` allocates fresh and leaks the old block).
  Out of memory halts. No `mmap`/`brk`, no lock.
- Panic: a panic records the message pointer and length into the
  `__ferra_panic_info` slot and halts (`hlt` loop) — nothing is
  printed, there is no exit code. **No Linux syscall is ever
  emitted in freestanding mode.**
- Availability (compile errors in freestanding mode):

  | Item | Error |
  |---|---|
  | `println!` / `print!` / `eprintln!` / `eprint!` | no stdout exists; write to the serial port or VGA buffer with volatile raw pointers |
  | `std::fs` | no filesystem yet (FerOS F4) |
  | `std::env::args()` | no argv; use `ferra_boot_info()` |
  | `std::thread` / `Mutex` | no scheduler yet (FerOS F2) |
  | `std::sync::mpsc` | channels need threads (FerOS F2) |
  | `std::net` | no network stack yet (FerOS F6) |
  | `std::time` | no clock exists yet |

  `format!`, `String` / `Vec` / `Box`, traits and generics stay
  available. Full design: docs/design/V3.1.md §1, §6.

### 8.3. Unit tests (v4.5)

Full design: `docs/design/V4.5.md`. A **test** is a free function
marked `#[test]` (exact spelling, no arguments; may sit in any
order with `#[cfg(feature = "...")]` before `pub`). It must be
parameterless, unit-returning (`-> ()` or no return type),
non-generic, and neither `async` nor `unsafe`; `#[test]` on any
other item kind (struct/enum/const/impl/trait/mod, methods) is a
parse error, as are duplicate `#[test]`, `#[test(...)]`, unknown
attributes, a same-file name collision involving a test (except a
`#[test] fn main()` beside a normal `fn main`), and any function
name starting with the reserved prefix `__ferra_test__`.

`ferra test` discovers tests in a package (library target first,
then every binary target, including their `mod` trees after cfg
filtering; dependency-package tests never run; `--bin <name>`
restricts to that binary; `-p`/`--workspace`, `--manifest-path`,
`--locked`, `--offline`, `--registry`, `--ferra-home` and the
feature flags `--features`/`--no-default-features`/
`--all-features` behave as for `build`/`check`) or in one file
(`ferra test <file.fer> [filter]`, `--features` is the cfg enabled
set). The optional filter is a substring of the display name
(`adds`, `util::adds`, `pkg::util::adds`); non-matching tests are
counted as filtered out and are not run, but the whole target
must still compile. The whole target is checked with tests
included first; then each selected test is compiled into its own
harness binary (normal `main` and other tests removed, the test
renamed to `main`) and run sequentially in its own process with
stdout+stderr captured merged. The report is deterministic:

```console
running 2 tests in target `app`
test adds ... ok
test fails ... FAILED

failures:
---- fails ----
assertion failed: left == right
  left: 1
 right: 2

test result: FAILED. 1 passed; 1 failed; 0 filtered out
```

Exit codes: 0 when every selected test passes (including zero
tests), 1 on any test failure or compile error, 2 on usage error
(including a non-Linux target or freestanding package; harnesses
execute on the host, so `ferra test` is Linux x86-64 only).
Signal deaths report `128 + signal` and an `exit code:` line
unless the code is 101 (panic/assert). There is no timeout, no
parallelism, and no structured output in v4.5.

**Exclusion.** `#[test]` functions are excluded from normal
`build`/`run`/`check` — not type-checked, not in the binary, not
callable from normal code, helpers, or other tests. `ferra test`
is the checker for tests; `ferra fmt` preserves them; the LSP
includes them for diagnostics and document/workspace symbols
(under their source name) but completion never offers them;
`ferra publish` ships sources as-is. Helpers are ordinary
functions (no attribute; there is no `#[cfg(test)]` — `test` is
not a cfg predicate), callable from tests and included in normal
builds even if only tests use them.

**Assertions.** `assert!(cond)` and `assert!(cond, "fmt", args...)`
evaluate `cond: bool` once; the message (a string-literal format
with `{}` placeholders, like `panic!`) is evaluated only on
failure, which panics with `assertion failed` /
`assertion failed: <message>` (exit 101).
`assert_eq!(left, right[, "fmt", args...])` evaluates each operand
once, left first, borrowing both; comparability is exactly the
`==` rule (including `String`/`&str` in either order) and codegen
supports integers, `bool`, `char`, `f32`/`f64`, `String`, `&str`
— aggregates (Vec, arrays, slices, structs, enums, tuples,
Option/Result, Box) are rejected like `==`. Failure prints
`assertion failed: left == right` (plus `: <message>` when given)
and the `left:`/`right:` values with `println!` `{}` rules. Both
macros return `()`, work in any function and in freestanding mode
(freestanding `assert_eq!` records/halts with the template only,
without values), and carry no file/line in v4.5 (expressions have
no span; the test name is the location).

**`std::process::run_capture(path, arg, capture) -> i32`**
(Linux x86-64 only) forks and execs `path` with argv
`[path, arg]`, inherited environment, stdout+stderr merged into
the capture file (created/truncated, mode 0644), waits, and
returns the child exit code, `128 + signal`, `-1` when the
capture open/fork/wait fails, or 127 when exec fails. Arguments
are borrowed (`&str` or `String`). It is a compile error in
freestanding mode and on Windows/macOS targets. It is deliberately
minimal — one path, one argument, capture to a file; there is no
general process API in v4.5, and `ferra run` behaviour is
unchanged.

Not in v4.5: `#[should_panic]`, `#[ignore]`, `#[bench]`,
`#[cfg(test)]`, async/parameterized tests, fixtures, doctests,
coverage, benchmarks, a `tests/` integration directory,
dependency-package tests, parallel execution, timeouts,
JUnit/JSON output.

### Diagnostics — codegen error locations (B0c)

- Errors from the codegen stage (IR lowering) now carry the source
  location of the enclosing statement, like type errors do:
  `error: codegen: <message> at <file>:<line>:<col>`. Errors with
  no source construct (for example a missing `fn main`) still
  print without a location. See `tests/codegen_error_loc.fer`.

## 9. ABI & Output Format

- First and only v1 target: **Linux x86-64, ELF64, System V ABI**.
- Second target (Step 3, 2026-12-09): **Windows x86-64, PE32+**
  (`--target windows-x86_64`; default output `<stem>.exe`). The
  internal Ferra-to-Ferra ABI stays System V on every target;
  only calls out to the OS use the Windows x64 convention
  (arguments in `rcx, rdx, r8, r9`, 32-byte shadow space). Linux
  stays the primary target: the `--emit-asm` emitter and the
  Ferra-written compiler are Linux-only. See docs/design/WINDOWS-MACOS.md.
- Third target (2026-12-09): **macOS x86-64, Mach-O**
  (`--target macos-x86_64`; default output bare `<stem>`, Intel
  only). The internal ABI stays System V; OS calls go through
  dyld lazy-bind stubs to libSystem (`_mmap`, `_write`,
  `_pthread_*`, …). **Structural verification only:** the
  Mach-O writer, runtime helpers (allocator, file IO, threads,
  mutexes/channels) and Rust structural tests pass on the Linux
  host (`cargo test` 338/338), but no binary has been executed
  on a real Mac — execution is unverified and is Dat's manual
  step (docs/design/WINDOWS-MACOS.md §7.5). Known v1 limits: no
  `__unwind_info`, `create_dir_all` /
  `read_dir` / `current_dir` return `Err` on macOS, ad-hoc
  code signature not yet validated with `codesign --verify`.
  See docs/design/WINDOWS-MACOS.md §2.5.
- Fourth target (2026-12-10): **macOS aarch64, Mach-O**
  (`--target macos-aarch64`; default output bare `<stem>`,
  Apple Silicon only). The internal ABI is AAPCS64 (args in
  `x0`–`x7`, hidden struct-return out-pointer in `x8`, SP
  16-byte aligned, no red zone, `x18` reserved); OS calls go
  through 12-byte `adrp`/`ldr`/`br` dyld lazy-bind stubs to
  libSystem (same 21 imports as Intel). **Structural
  verification only:** the Mach-O arm64 writer
  (`src/arm64_macho.rs`, 16 KiB pages, `LC_BUILD_VERSION`
  min 11.0, deterministic `LC_UUID`, CodeDirectory `0x20400`
  ad-hoc signature) and Rust structural tests pass on the
  Linux host, but no binary has been executed on a real Mac —
  execution is unverified and is Dat's manual step
  (docs/design/WINDOWS-MACOS.md §7.7). Linux stays the primary target.
  Known v1 limits: no `__unwind_info`, `create_dir_all` /
  `read_dir` / `current_dir` return `Err` on macOS, ad-hoc
  code signature not yet validated with `codesign --verify`.
  See docs/design/WINDOWS-MACOS.md §2.6.
- Calling convention: arguments in `rdi, rsi, rdx, rcx, r8, r9`, the rest on the stack; return value in `rax`.
- Small structs (<= 16 bytes) may be passed in registers under System V; larger structs are passed by pointer.
- `main` is the entry point; the compiler generates `_start` itself, calls `main`, then exits via syscall.
- Runtime errors: panic prints the file + line + message, then exits with code 101 (like Rust). In freestanding mode a panic records the message into `__ferra_panic_info` and halts instead (§8.2).
- Fifth target (v3.1.0): **freestanding x86-64, ELF** (`--target
  freestanding-x86_64`; `--boot multiboot2`, `--linker-script
  <file>`; `--emit-asm` supported). One `PT_LOAD` (RWE) ELF, no
  `INTERP`, no dynamic section, generated `_start` (or
  `kernel_main` as the entry), `.bss` with a 64 KiB stack, a
  16 MiB bump-allocated heap, panic-to-halt, and no Linux
  syscall anywhere in the output. QEMU boot is the acceptance
  gate (docs/design/V3.1.md §9) and is unverified on the Linux host (QEMU
  is not installed there) — structural ELF checks, the hosted
  dual-build and the disassembly audit are the gates run on
  this host. See §8.2 and docs/design/V3.1.md.

- Sixth target (2026-12-14, Stages 1 and 3 of
  compiler-on-FerOS): **FerOS x86-64, ELF64 user program**
  (`--target feros-x86_64`; default output bare `<stem>`).
  One `PT_LOAD` (RWE) at `0x2000000` with a 256 KiB stack
  reservation in `p_memsz`, a `PT_NOTE` requesting a heap
  above the image (16 MiB default, `--feros-heap <MiB>`
  up to the loader's 56 MiB cap), generated `_start`
  (stack switch, heap init, argc/argv from the FerOS argv
  page), and the hosted runtime with every OS primitive
  translated to the FerOS `int 0x80` syscall ABI by one
  trampoline. `println!`, args, heap types, `std::fs`
  read/write, `read_dir` (over `SYS_LIST`) and
  `current_dir` (always `"/"`) work;
  `std::process::run_capture` is a failure stub;
  `std::net` and thread spawn/`async` are compile errors,
  as are `--emit-asm` and `ferra run` for this target.
  Both compilers implement the target; since Stage 3 the
  Ferra-written compiler itself runs on FerOS and compiles
  programs on-device (gate: FerOS repo
  `tests/qemu/stage3-compiler.sh`). See
  docs/design/FEROS-TARGET.md.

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

**v1.1:**
Floats (`f32`/`f64`, §4.1), `String` ordering, char arithmetic and
case conversion, `HashMap::keys()`, `String::lines()` / `.clone()`,
`eprintln!` / `eprint!`, flow-sensitive moves across branches (§5.3),
`return` as a match-arm body, generic methods, `impl` on structs /
enums / `f64` / `Vec<f64>`, float compound assignment (`+=` etc. on
`f64`), real traits (§6). What is still missing is listed in
docs/design/V1.1.md.

**v1.2:**
Multithreading: `std::thread::spawn` / `JoinHandle::join`,
`Mutex<T>` / `MutexGuard<T>`, `Send`/`Sync` enforced by the type
checker and borrow checker (no borrowed values cross threads, no
data races in safe code). Runtime: raw `clone`/`futex` syscalls,
8 MiB stack per thread, no libc, no pthread. What is still
missing is listed in docs/design/V1.2.md (channels first in v1.3).

**v1.3:**
Bounded channels: `std::sync::mpsc::channel(cap) ->
(Sender<T>, Receiver<T>)`, blocking `send` / `recv() ->
Option<T>`, `Sender::clone`, close/disconnect semantics
(drain then `None`; `send` on a closed channel panics).
`Sender`/`Receiver` are `Move`, `Sender` is `Send` when `T`
is `Send`, neither is `Sync`; `T` is limited to owned,
single-slot, `Send` values. Runtime: one heap box per channel,
futex-based blocking, no libc, no pthread, in both emitters.
Tuple destructuring `let (a, b) = expr;` is also supported.
What is still missing is listed in docs/design/V1.3.md (unbounded
channels, `try_send`/`try_recv`, `select` first).

**v2.0:**
Package manager: `ferra.toml` manifests, path dependencies,
`ferra.lock`, workspaces, per-package name mangling, qualified
paths `pkg::item`, `ferra new` / `init` / `add`, project-mode
`build` / `run` / `check` (§8.1). Design and test plan in
docs/design/V2.0.md; example packages in `packages/` (Phase 8 dogfood),
fixtures in `tests/packages/`. What is still missing is listed
in docs/design/V2.0.md §11 (registry/git dependencies, features, publish,
incremental compilation, project support in the Ferra-written
compiler).

**v3.0.0 (2026-12-10, released):**
Networking (`std::net`, docs/design/NET.md §1): `TcpListener` /
`TcpStream` / `UdpSocket` as `Move`, single-slot, `Send` heap-box
handles over raw Linux syscalls, plus `String::from_utf8` with full
UTF-8 validation. Linux-only in v1 — a program using `std::net`
fails to build for Windows or macOS. The HTTP library and example
server (docs/design/NET.md §2 + §3) are also done:
`packages/http/` + `packages/hello-server/` (127.0.0.1:18080,
byte-exact `curl -i` responses). macOS ARM64 target
(`--target macos-aarch64`, structural verification only).
`ferra fmt` + `ferra lsp` ported to the Ferra-written compiler.
Allocator lock fix for multithreaded allocation (smoke-parity
gates under both emitters fixed, docs/design/NET.md §7 Q15 +
Q16). What is still missing is listed in docs/design/NET.md
§7 (TLS, WebSocket, HTTP/2, chunked, keep-alive, DNS, IPv6,
timeouts, static files, full JSON, router/middleware,
Windows/macOS, Ferra-compiler port).

**v3.1.0 (2026-12-10):**
Freestanding mode (`--target freestanding-x86_64`,
`freestanding = true`, `--boot multiboot2`, `--linker-script`
subset), raw pointers (`*const T` / `*mut T`, `&raw`,
`Box::into_raw` / `Box::from_raw`, `unsafe fn`), inline asm
(`asm!`, placeholders, in/out/inout operands, options,
direct-emitter whitelist), `volatile` (`read_volatile` /
`write_volatile`), OS-free runtime (single `PT_LOAD` ELF,
`.bss`, generated `_start`, `ferra_boot_info()`, bump
allocator, panic-to-halt, no-syscall audit). Full design in
docs/design/V3.1.md (as-built deviations in docs/design/V3.1.md
§14); Ferra-written compiler port done and verified 2026-12-10
(docs/self-hosting/PORT-V3.1.md). QEMU boot unverified
(no QEMU on the host); closed by FerOS F0 (boots on QEMU 8.2.2).
Released 2026-12-10 (docs/releases/RELEASE-v3.1.0.md).

**v3.2.0 (2026-12-10, not yet released):**
Concurrency, complete (docs/design/V3.2.md): atomics
(`std::sync::atomic`), `std::thread::sleep` / `yield_now`,
scoped threads (`std::thread::scope`), channel `try_send` /
`try_recv` / `select` / unbounded channels, `Mutex::try_lock` +
poisoning rule (poisoned state currently unreachable — no
unwinding), futex-based blocking Mutex on Linux (contended
mutex: 0% CPU measured). `std::net` ported to the Ferra-written
compiler (TCP only; UDP remains). Ferra-written compiler port
done and verified 2026-12-10 (docs/self-hosting/PORT-V3.2.md):
re-bootstrap stage-2 vs stage-3 byte-identical (4,231,583
bytes), all gates green under port-stage3, `cargo test` 474/474.
Send-on-closed (Q7/B8) still open pending Dat.

**v3.3.0 (2026-12-10, not yet released):**
Verification & distribution (docs/VERIFICATION.md): no language
changes. Intel macOS `ferra_argc` bug fixed (B1 — 48-byte quad
tail for seven quads; now `MAC_DATA_QUADS_BYTES = 56`,
`__data` 64 bytes, `mac_data_quads_layout` regression test).
Re-bootstrap stage-2 vs stage-3 byte-identical (see
docs/releases/RELEASE-v3.3.0.md for the measured sizes),
all gates green, `cargo test` 475/475. B3/B5/B6 still open
(real-hardware execution, UDP `send_to`, Windows/VS Code).

**v3.4.0 (2026-12-10, not yet released):**
Packages that scale (docs/design/V3.4.md): registry dependencies
(versioned deps from a local file-based registry, FNV-1a checksum
verified, exact version in `ferra.lock`) and git dependencies
(git URL + `rev`/`tag`/`branch`); `ferra publish` (version rules,
`ferra.toml` validation, `--dry-run`), `ferra clean` (removes
`target/` and cached builds), incremental builds (fingerprint =
source hash + compiler version; unchanged packages are a no-op),
caching under `~/.ferra/` with `--offline` use from a populated
cache; `std::fs::remove_file` / `remove_dir` (new language
addition, so the Ferra-written compiler can implement `ferra
clean`). `[features]` deferred to v4.x (implemented as the v4.3.1
follow-up, docs/design/V4.3.1.md). Ported to the
Ferra-written compiler and verified 2026-12-10
(docs/self-hosting/PORT-V3.4.md): re-bootstrap stage-2 vs
stage-3 byte-identical (see docs/releases/RELEASE-v3.4.0.md
for the measured sizes), all gates green under port-stage3,
`cargo test` 497/497. B3/B5/B6 still open (real-hardware
execution, UDP `send_to`, Windows/VS Code).

## 11. Branding

- Name: Ferra.
- File extension: `.fer` (e.g. `main.fer`).
- Official logo: the PNG version Dat made — `ferra-logo-final.png` (geometric faceted F, steel blue-grey stem, rust-orange bars, dark navy background, white "Ferra" wordmark). Use the PNG, do not redraw it as SVG.

## 12. Open Decisions — Dat to Confirm

1. **Name:** confirmed — `Ferra`.
2. **Syntax:** keep the Rust-like syntax in this spec, or switch to a simpler Go/C-like syntax?
3. **Borrow checker v1:** agree to the simplified version (no lifetime annotations, no struct holding `&`) in section 5.5?
4. **Compiler written in Rust**, first target Linux x86-64 — ok?
