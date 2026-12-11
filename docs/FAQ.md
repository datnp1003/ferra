# Ferra — Frequently Asked Questions

> Status: 2026-12-11, Ferra **4.3.1**, `cargo test` **607**.
> This page answers questions from the verified state of the project
> only. Every section has a **Shipped / Not yet** table: "shipped"
> means it is implemented and measured in this repository; "not yet"
> means it is planned, in progress, or explicitly out of scope.
> Numbers come from `.agents/plan.md` and the version docs linked
> under each section. Where something has not been measured, this
> page says so instead of guessing.
>
> See also: `README.md` (quick start), `docs/SPEC.md` (the language
> specification, current: v4.3), `.agents/plan.md` (living project
> status), `docs/INDEX.md` (full doc map).

---

## 1. What is Ferra?

Ferra is a memory-safe programming language that compiles **straight
to x86-64 machine code** — a static Linux ELF executable — with no
LLVM, no external assembler or linker, and no garbage collector.
It has Rust-like syntax and ownership (moves, borrows, no null),
and is deliberately simpler than Rust: no lifetime annotations, no
`unsafe` escape hatch that actually works yet.

- Source files use the `.fer` extension; the entry point is
  `fn main()`.
- The compiler is written in Rust first, then self-hosted in Ferra
  (see §8).
- `Cargo.toml` has no dependencies: the Rust compiler uses only the
  Rust standard library, and Ferra programs link no Rust crates.

| Area | Status |
|---|---|
| Compiles straight to machine code (direct ELF, no LLVM/`as`/`ld`) | shipped |
| Memory-safe, no GC, no null | shipped |
| Ownership + simplified borrow checker | shipped |
| Rust-like syntax | shipped |

---

## 2. Who is Ferra for?

Ferra is for developers who:

- Want native performance without C/C++ complexity, and without a
  garbage collector.
- Like Rust's ownership model but want fewer concepts and shorter
  compiler errors.
- Build CLI tools, file/text processors, and multithreaded programs
  on Linux (and, since v1.3, Windows x86-64).
- Want to follow a language growing toward self-hosting, and
  eventually toward writing an OS in it (see §10).

Ferra now has library packages for HTTP servers (`packages/http/`)
and software-rendered GUI programs (`packages/ui/`), but it is not
yet a mobile/game platform, and the GUI desktop cannot boot on
FerOS/QEMU until FerOS gains a display server and framebuffer
driver (see §6).

---

## 3. How do I install Ferra?

There are two ways. The prebuilt binary needs **no Rust** and no
other toolchain: it is a static ELF, so download it and run it.

### Prebuilt binary (recommended)

1. Download the release binary from the GitHub releases page:
   `https://github.com/datnp1003/ferra/releases`
   (v1.3.0 is published; v2.0.0 is prepared, not yet published —
   see §9).
2. Put it on your `PATH`, for example `~/.local/bin/ferra` or
   `/usr/local/bin/ferra`, and make it executable (`chmod +x`).
3. Check it works:

```sh
ferra --version   # ferra 4.3.1
ferra --help
```

The binary is git-ignored in the repository (`release/`), so it is
**not** in a `git clone` — download it from the release page.

### Build from source

You need a Rust toolchain (stable) and a Linux x86-64 machine.
No other dependencies: the default codegen path emits machine code
+ ELF directly and spawns no external tools.

```sh
git clone https://github.com/datnp1003/ferra
cd ferra
cargo build --release
```

This produces `./target/release/ferra`. Put it on your `PATH`, or
call it by that path. There is no `cargo install` package published
yet; building from this repo is the install.

| Area | Status |
|---|---|
| Prebuilt Linux x86-64 binary (static ELF, no Rust needed to run it) | shipped (v1.3.0 release) |
| Build from source with `cargo build --release` | shipped |
| Installer script (`curl … \| sh`) | not yet |
| `cargo install` package | not yet |
| Windows binary in the release | not yet (cross-compile with `--target windows-x86_64`, see §5) |

---

## 4. Hello, Ferra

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

Or build and run in one step, or only check without codegen:

```sh
ferra run hello.fer     # hello, ferra
ferra check hello.fer   # lex + parse + typecheck + borrowcheck, no binary
```

A bigger example, `fib` (verified: `fib(10)` = **55**):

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

---

## 5. What can Ferra do now?

### 5.1 Language features

| Feature | Status |
|---|---|
| Types: `i32`/`i64`/friends, `bool`, `char`, `String`, `&str`, `&T`/`&mut T`, `Vec<T>`, `Box<T>`, slices, arrays, `Option<T>`, `Result<T, E>`, tuples, structs, enums | shipped |
| Ownership, moves, `Copy` for numbers/`bool`/`char`/`&T`, borrow checker | shipped |
| `fn`, `let`/`let mut`, `const`, `if`/`else`, `loop`/`while`/`for`, `match` (exhaustive), `?` operator | shipped |
| Real traits (static dispatch, no vtables), trait bounds on generics | shipped (v1.1) |
| Floats `f32`/`f64` | shipped (v1.1) |
| Generic functions, generic methods, `impl` on structs/enums | shipped (v1.1) |
| `HashMap`, `String` ordering, `.lines()`, `.clone()`, `eprintln!` | shipped (v1.1) |
| Modules (`mod`, `pub`), `std::fs`, `std::env::args` | shipped |
| Multithreading: `std::thread::spawn`/`join`, `Mutex<T>`, `Send`/`Sync` | shipped (v1.2) |
| Bounded mpsc channels: `channel(cap)`, blocking `send`, `recv() -> Option<T>` | shipped (v1.3) |
| Tuple destructuring `let (a, b) = expr;` | shipped (v1.3) |
| `dyn Trait` trait objects, `impl Trait` types | not yet |
| Associated types / associated constants, default trait bodies, generic trait methods | not yet |
| Raw pointers (`*const T` / `*mut T`), even in `unsafe` blocks | not yet |
| `async`/`await`, atomics, scoped threads | not yet |
| Unbounded channels, `try_send`/`try_recv`, `select` | not yet |
| Regex | not yet (deliberate v1 scope) |

Notes on the shipped multithreading model (`docs/design/V1.2.md`, `docs/design/V1.3.md`):
threads are spawned from a **bare function name** plus one owned
argument (no closures, no function pointers); `Send`/`Sync` are
stricter than Rust's — no borrowed value crosses a thread, only
owned single-slot values. Channels are **bounded** with a mandatory
capacity; `recv` drains queued values after close, then returns
`None`; sending on a closed channel **panics** (it does not return
`Result`). Threads use raw `clone`/`futex` syscalls — no
libc/pthread.

Verified outputs: `threads_spawn` = **5050**, `threads_mutex`
(4×1000) = **4000**, `channels_mpsc` (4×250) = **1000**,
`channels_pipeline` = **110**.

### 5.2 Real programs written in Ferra

Ferra has been dogfooded on real CLI tools (see `docs/DOGFOOD.md`).
All of these are in `examples/` and run correctly:

| Tool | What it does | Verified result |
|---|---|---|
| `wc` | word/line/byte counter | `4 13 75`, same as system `wc` |
| `grep` | fixed-string line search | `grep -c ferra` = 1 |
| `wordfreq` | word frequency | top 3: `5 is`, `4 and`, `3 ferra` |
| `srep` | search & replace | 4 replacements on the fixture |
| `sortuniq` | line sort | byte-identical to system `sort` |

### 5.3 Platforms

| Target | Status |
|---|---|
| Linux x86-64 (ELF64, System V ABI) — primary target | shipped |
| Windows x86-64 (`--target windows-x86_64`, PE32+) | shipped (v1.3), verified under Wine 9.0: `fib` = 55, `hello, ferra`, `wc` = 4 13 75, threads 5050/4000, channels mpsc 1000 |
| macOS (Mach-O) | implemented (Intel x86-64 + ARM64), **structural verification only** — no binary executed on a real Mac yet; see `docs/VERIFICATION.md` §§3–4 for the exact manual steps. The Intel `ferra_argc` bug (B1) is fixed in code + regression test in v3.3, execution still unproven |
| Real-Windows execution (not Wine) | not verified |
| Windows: console subsystem only, unsigned `.exe`, no `--emit-asm`, no `ferra run` for Windows binaries on Linux | known limits |

### 5.4 Package manager (v2.0)

| Feature | Status |
|---|---|
| `ferra.toml` manifest, `ferra new` / `init` / `add` | shipped |
| Path dependencies, `ferra.lock` lockfile, `--locked` | shipped |
| Workspaces (`[workspace] members`, `-p`, `--workspace`) | shipped |
| Qualified paths `pkg::item`, per-package mangling, `pub` visibility | shipped |
| Registry / git dependencies | shipped (v3.4, local file-based registry) |
| `ferra publish`, `ferra clean`, incremental builds, caching | shipped (v3.4) |
| `[features]`, optional dependencies, `#[cfg(feature = "...")]` | shipped (v4.3.1, docs/design/V4.3.1.md) |
| `ferra install` | not yet |
| Project support in the Ferra-written compiler | shipped (ported, re-bootstrap byte-identical) |

Example: a package `wc` using a `text-utils` library builds and
runs in project mode and prints `4 13 75`. Cross-package inherent
methods on builtin targets are not callable — use a free function.

### 5.5 Formatter, LSP, and the VS Code extension (v2.0)

| Feature | Status |
|---|---|
| `ferra fmt` — token-stream formatter, idempotent, `--check` / `--diff`, comment-preserving | shipped |
| `ferra lsp` — stdio JSON-RPC: diagnostics, hover, go-to-definition | shipped |
| LSP completion with 12 snippet templates (`fn`, `struct`, `enum`, `impl`, `trait`, `match`, `println!`, `eprintln!`, `let`, `for`, `while`, `if`) | shipped |
| Symbol + method completion (after `.` when the receiver type is known) | shipped |
| VS Code extension (`editors/vscode/`): `.fer` language, TextMate grammar, the same 12 snippets, LSP client, Format/Run/Check commands | shipped (packaged as `ferra-2.0.0.vsix`, **not** published to the marketplace) |
| LSP: references, rename, signature help, code actions, document/workspace symbols, semantic tokens, incremental sync, `completionItem/resolve` | not yet |
| LSP: hover/definition/completion need a successful check (a file that never checked clean has no analysis; snippets still work) | known limit |
| VS Code extension run inside real VS Code | not verified — install the `.vsix` on a machine with VS Code + the Ferra binary and confirm (see `docs/VERIFICATION.md` §7 for what was checked without real VS Code: typecheck, compile, activation under a stub, grammar/snippets validity). The `.vsix` on disk is version 4.1.0, repackaged from the 4.1.0 source — real-VS-Code run still open |

Use the LSP with any stdio JSON-RPC client: point it at the
command `ferra lsp` for `.fer` files. In Neovim, for example:
`vim.lsp.start({ cmd = {"/path/to/ferra", "lsp"},
filetypes = {"ferra"}, root_dir = ... })`. The server reads files
from disk during checks, so a file must exist on disk (unsaved-
buffer-only workflows show a "cannot read" diagnostic until saved).

---

## 6. What can Ferra NOT do yet?

| Area | Status |
|---|---|
| GUI library | shipped as `packages/ui/` (software rendering, PNG/themes/widgets/desktop shell); FerOS display-server/QEMU desktop not yet — blocked on FerOS framebuffer driver, input, shared memory, and display server |
| Web server / network libraries | shipped as packages (`packages/http/`, `packages/hello-server/`) on `std::net` |
| Post-quantum crypto | shipped in `packages/crypto/` (v4.4.0): SHA3/SHAKE, ML-KEM-768, ML-DSA-65, hybrid X25519+ML-KEM combiner API; hybrid TLS negotiation not yet |
| Unit tests | shipped (v4.5.0): `#[test]` + `ferra test` (package/single-file, filter, feature flags, per-test process isolation), `assert!`/`assert_eq!`; no `#[should_panic]`/`#[ignore]`/`#[cfg(test)]`, no `tests/` directory, no parallel runner/timeouts yet |
| Game library | not yet |
| macOS target | implemented (Intel + ARM64), not yet executed on a real Mac |
| Package registry / publishing | not yet |
| Writing an OS (freestanding mode, raw pointers, inline asm, drivers) | not yet — long-term goal, see §10 |
| Windows/macOS `.exe`/`.app` distribution, signed binaries | not yet |

---

## 7. How fast is Ferra? (measured numbers only)

There is a formal benchmark pack (`./bench/run.sh`, raw record
`bench/results.json`, full tables in `docs/BENCHMARK.md`). Latest
run 2026-12-10, commit `e9110d7`, Linux x86-64 shared VM
(AMD EPYC 9D25, 4 CPUs, 7,997 MB RAM), medians (p50): CLI startup
**1.44 ms**, tiny build **4.01 ms**, native runtime fib(30) =
832040 **11.87 ms**, `wc` on a 968,000-byte fixture **10.80 ms**.
Re-run `./bench/run.sh` before quoting numbers — the older
scattered measurements below are kept for history only.

| Measurement | Result |
|---|---|
| Release build of the compiler (v1.3 tree) | **28.58 s** |
| Release build of the compiler (v2.0 tree, with LSP) | **68 s** |
| `cargo test` (326 tests) | **~1 s** |
| Test-driver `check`, Ferra-written compiler (1162 items) | **213 MB max RSS, 3.29–3.62 s** (was 2055 MB before the RAM optimisation, see `docs/design/RAM-OPT.md`) |
| Test-driver `check`, Rust compiler (1198 items) | **~70 MB max RSS, 1.7 s** |
| Stage-1 builds stage-2 (Ferra compiler) | **13.22 s** (was 116.92 s) |
| Correctness gates | `fib` = 55, `wc` = 4 13 75 (runtime not timed) |

The RAM optimisation (slab/arena allocator, `docs/design/RAM-OPT.md`) cut
compiling large files from ~2.05 GB RSS to 213 MB — a 5× margin
under the 1 GB target. Further optimisation (token-text interning)
was not needed and was not done.

---

## 8. Is Ferra self-hosting? Do I still need Rust?

**Partly — and honestly, not fully yet.**

- The compiler has been rewritten in Ferra (`ferra-src-clean/`,
  23 files, ~33,500 lines in the Ferra-written compiler overall).
  It compiles itself: stage-1 builds stage-2, stage-2 builds
  stage-3, and clean-stage2 vs clean-stage3 are **byte-identical**
  (2,081,489 bytes). The port lineage (v1.2 threads + v1.3
  channels) is also byte-identical (2,236,272 bytes), with test
  drivers at 308 passed + 2 documented differences, 0 failed.
- The two compilers are now at the same version: both report
  `ferra 2.1.0` (the v2.0 package manager was ported to the
  Ferra-written compiler, P0–P8, and re-bootstrapped byte-identical).
  New features are still implemented in the Rust compiler first,
  then ported to the Ferra compiler.
- **Rust is still needed in two places:** (1) as the seed to build
  stage-1 on a clean machine, and (2) to implement new language
  features before they are ported. Ordinary users do **not** need
  Rust — the prebuilt binary is enough.
- When the v2.0 port is done and a prebuilt Ferra compiler binary
  is distributed as the seed, Rust will only be history: the first
  build ever needed Rust, and from then on Ferra builds itself.
  After that, new features and compiler upgrades are written in
  Ferra — with one exception during transition: a feature the
  current Ferra compiler cannot yet express still needs one Rust
  implementation first, then a port.

| Area | Status |
|---|---|
| Self-hosting bootstrap (stage-1 → 2 → 3, byte-identical) | shipped |
| Ferra-written compiler supports v1.2 threads + v1.3 channels | shipped |
| Ferra-written compiler supports v2.0 projects | not yet (port deferred) |
| Build the compiler without Rust (Ferra seed binary) | not yet |
| Rust crates used by the compiler | none — `Cargo.toml` has no dependencies |

---

## 9. Releases

| Release | Status |
|---|---|
| v1.3.0 | **published** by Dat on 2026-12-09 — https://github.com/datnp1003/ferra/releases/tag/v1.3.0 |
| v1.2.0 | prepared, **not published** (superseded by v1.3.0) |
| v2.0.0 | re-prepared from HEAD `cd7ac61` **including LSP + formatter** (326 tests, binary 3,493,152 bytes, SHA-256 `868692f82dec848566fb05e02fdd4c5adbc8476c813b286633bd64c7472d528f`), **not published** — Dat must tag v2.0.0 at the new head and create the release manually |

Notes: the GitHub connector has no `create_release` / `create_tag`
/ upload tool, so releases are created manually. The earlier
v2.0.0 prep (commit `658118f`, 274 tests, binary SHA-256 starting
`b6663f7f…`) did **not** include LSP and is superseded — do not
use that binary or tag `658118f`. The release binary lives in
`release/` (git-ignored), so it is not in a `git clone` — download
it from the release page or from Luna's link.

---

## 10. What is next? (roadmap)

1. **v2.0 port** — package manager in the Ferra-written compiler
   (in progress).
2. **macOS** — Mach-O target, after Windows.
3. **Libraries** — GUI, web server, network, game as separate
   libraries, grouped in a monorepo; package registry later.
4. **FerOS (long term, ~v3.0)** — freestanding mode, raw pointers,
   inline asm, and drivers, so an OS can be written in Ferra.
   Planned as a server OS first: small kernel + virtio drivers
   (network, block, serial) + TCP/IP stack, no GUI. Writing an OS
   needs a bootloader, page tables, a scheduler, interrupts, and
   syscalls — none of which exists yet.
5. **Formal benchmark pack** — CLI startup / tiny build / runtime
   p50 numbers, published with the benchmark commit.
6. **Grants / funding** — deferred until the language is standard
   (stable toolchain, published releases, presentable repo).

---

## 11. Where do I ask questions or report problems?

- Repository: https://github.com/datnp1003/ferra
- Language specification: `docs/SPEC.md`
- Living project status: `.agents/plan.md`
- Known limitations actually hit while writing real tools:
  `docs/DOGFOOD.md`
- This FAQ is versioned with the repo: if an answer here disagrees
  with `docs/SPEC.md` or `.agents/plan.md`, the spec and the plan win,
  and the FAQ should be corrected.
