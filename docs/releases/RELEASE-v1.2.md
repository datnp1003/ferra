# Ferra v1.2.0 — Release Notes

> **Status: ready to publish.** Everything in this file was verified on
> Luna's server on 2026-12-09 (Rust 1.100.1, `PATH` includes
> `$HOME/.cargo/bin`). Nothing in this file has been published yet —
> publishing is Dat's step (see §4). Do not edit `ferra-logo-final.png`;
> it is the official logo.
>
> **Why v1.2.0 and not v1.0.0:** no v1.0.0 or v1.1.0 release was ever
> published. The `main` branch has already moved past v1.0 (v1.1 traits
> and floats, v1.2 multithreading), so tagging the current code as
> v1.0.0 would mislabel it. This release is cut from the latest code
> and numbered **1.2.0**. The crate version was bumped `1.0.0` →
> `1.2.0` in `Cargo.toml` / `Cargo.lock` for this release; `docs/SPEC.md`
> is v1.2 and `README.md` now shows `ferra 1.2.0`.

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
- **Multithreaded (new in v1.2):** `std::thread::spawn` / `join` and
  `Mutex<T>`, with `Send`/`Sync` enforced by the compiler — no data
  races in safe code.

Repository: https://github.com/datnp1003/ferra

## 2. Changelog — v1.0 → v1.1 → v1.2

### v1.0 (2026-12-08)

Phases 0–8, all in one day:

- **Phase 0–1 — CLI, lexer, parser:** `ferra build` / `run` / `check`,
  recursive-descent parser + AST, located `file:line:col` errors.
- **Phase 2 — Type checker:** scopes, `let` inference (default `i32`),
  no implicit conversions, `as` casts, `Option` / `Result`.
- **Phase 3 — Codegen v0.1 (assembly):** 3-address IR, x86-64 assembly
  emitter (System V ABI), assembled with `as`, linked with `ld`.
  `fib(10)` = 55, fizzbuzz 1..100.
- **Phase 4 — Borrow checker v1:** single owner, move by default,
  `Copy` for numbers/`bool`/`char`/`&T`; `&T` (many) vs `&mut T`
  (one, exclusive); rejects use-after-move, dangling refs, double
  `&mut` with located errors.
- **Phase 5 — Heap types:** `String`, `Vec<T>`, `Box<T>`, slices
  `&[T]`, stack arrays `[T; N]`; `mmap`-based allocator; RAII drops;
  runtime bounds checks → panic, exit 101.
- **Phase 6 — Codegen v0.2 (direct machine code):** the compiler now
  encodes x86-64 opcodes itself and writes the ELF64 header + one
  `PT_LOAD` segment — no `as`, no `ld`, no libc link. The v0.1
  assembly path is kept behind `--emit-asm`.
- **Phase 7 — Real programs:** exhaustive `match`, `Result<T, E>` +
  `?`, modules (`mod foo;`, `pub`, circular-mod error), stdlib
  `std::env::args()` and `std::fs::read_to_string()`. Example:
  `examples/wc.fer`, a word counter written entirely in Ferra —
  output `4 13 75`, identical to system `wc`.
- **Phase 8 — v1.0 polish:** `unsafe { ... }` blocks (raw pointers
  still unsupported), `impl` methods on `i32`/`bool`/`String`/`Vec<T>`/
  `Box<T>`, simple generic functions (monomorphized per call site),
  constant folding of integer literals in the IR.

### v1.0 + bootstrap gap-fill (B0, 2026-12-08/09)

The Rust compiler gained the features the Ferra rewrite needs
(struct/enum/tuple/generic-struct codegen, `HashMap`, string
concatenation / `format!`, file writing), and the compiler was
rewritten in Ferra (`ferra-src/`, ~33,500 lines) and cleanly rebuilt
(`ferra-src-clean/`, `REBUILD.md`, `CLEAN_BOOTSTRAP.md`):
Rust-built stage-1 → Ferra-built stage-2 → stage-3, with stage-2 and
stage-3 byte-identical.

### v1.1 (2026-12-09)

- **Real traits:** `trait` definitions, `impl Trait for Type`, trait
  bounds on generic functions (`T: Trait`, `T: A + B`), `Self`
  substitution, static dispatch via monomorphization (no vtables).
  `tests/traits.fer` outputs `21, (3, 4), 42, (6, 8), 42, (2, 4),
  HELLO, 2, 10`.
- **Floats:** `f32`/`f64` literals, arithmetic, comparisons, printing,
  casts; IEEE 754 division by zero (`inf`, `NaN`), `eprintln!`.
- **Generic methods + `impl` on structs/enums**, flow-sensitive
  borrow checking across branches, `String` ordering, char arithmetic
  and case conversion, `HashMap::keys()`, `.lines()`, `.clone()`.
- **Dogfooding:** two real CLI tools written in Ferra —
  `examples/grep.fer` (fixed-string search, `-i`/`-c`/`-n`) and
  `examples/wordfreq.fer` (word frequencies, top 3: `5 is, 4 and,
  3 ferra`). See `docs/DOGFOOD.md` for the 10 limitations actually hit.
- **Ported to the Ferra-written compiler** (`docs/self-hosting/PORT-V1.1.md`): the
  Ferra compiler now compiles traits and floats itself; port-stage2
  vs port-stage3 byte-identical (2,076,145 bytes each); test drivers
  308 passed + 2 documented differences, 0 failed.

### v1.2 (2026-12-09) — this release

- **Multithreading** (`docs/design/V1.2.md`, `docs/SPEC.md` §8): `std::thread::spawn(f,
  arg) -> JoinHandle<T>` (bare function name, one owned argument) and
  `h.join() -> T`; `Mutex<T>` / `MutexGuard<T>`.
- **Send/Sync, stricter than Rust:** no borrowed value crosses a
  thread at all (`&T` / `&mut T` / `&[T]` rejected); only owned
  single-slot values cross. Data-race freedom by construction — the
  only shared mutable state is inside a `Mutex`.
- **Runtime, no libc/pthread:** raw `clone` (56) + `futex` (202)
  syscalls, 8 MiB stack per thread, in both emitters (direct ELF and
  `--emit-asm`). Panic in any thread, or `main` returning, ends the
  whole process.
- **Not in v1.2:** channels (deferred to v1.3), async/await, atomics,
  TLS, scoped threads, `try_lock` / poisoning / `sleep` / `yield`,
  generic thread functions, `Mutex` only over int/bool/char/float/
  `String`, no thread support in the Ferra-written compiler (port
  deferred).

## 3. Verified numbers (2026-12-09, release build)

Built and checked on Luna's server with Rust 1.100.1:

| Check | Command | Result |
|---|---|---|
| Test suite | `cargo test` | **197 passed, 0 failed** |
| Release build | `cargo build --release` | `target/release/ferra`, 2,344,944 bytes, 28.58 s |
| Release binary SHA-256 | `sha256sum release/ferra-1.2.0-linux-x86_64` | `dd499d067b65d7ed3d573f1612fda20a70475fc666782143dc76b496655db632` |
| Version | `./release/ferra-1.2.0-linux-x86_64 --version` | `ferra 1.2.0` |
| fib | `ferra run tests/fib.fer` | `55` |
| hello | `ferra run examples/hello.fer` | `hello, ferra` |
| wc | `ferra run examples/wc.fer -- examples/wc_input.txt` | `4 13 75` (matches system `wc`) |
| traits | `ferra run tests/traits.fer` | `21, (3, 4), 42, (6, 8), 42, (2, 4), HELLO, 2, 10` |
| floats | `ferra run tests/floats.fer` | `3.75`, `pi=3.14159`, `NaN`, `inf` |
| threads spawn | `ferra run tests/threads_spawn.fer` | `5050` |
| threads mutex | `ferra run tests/threads_mutex.fer` | `4000` (4 threads × 1000) |
| threads parallel | `ferra run tests/threads_parallel.fer` | `5050` (4 threads) |
| ELF output | `file` on binaries built by the release binary | `ELF 64-bit LSB executable, x86-64, statically linked, no section header` |
| Ferra compiler, fresh stage-1 | release binary builds `ferra-src-clean/main.fer` | reports `ferra 1.2.0`; fib `55`; `test_driver` **56 passed, 0 failed** |
| Port-stage binaries | `cmp ferra-src-clean/port-stage2 ferra-src-clean/port-stage3` | exit 0 — **byte-identical**, 2,076,145 bytes each |
| Test drivers (Ferra compiler) | port-stage2 | **308 passed + 2 documented differences, 0 failed** |

Note: the `port-stage2` / `port-stage3` binaries kept on disk were
built before the version bump, so they still report `ferra 1.0.0`.
The version bump was verified end-to-end with a fresh stage-1 built
from the v1.2.0 source (see the "fresh stage-1" row above).

Known limits (all fail with a clear `error:` instead of
miscompiling): no raw pointers even in `unsafe`, no `dyn`, no
associated types/consts, no default trait bodies, no channels/async,
no Windows/macOS, no package manager / LSP / formatter, no GUI / web /
networking. Compiling very large files uses ~2 GB RAM (the 1 GB aim
is not met — correct, RAM-heavy only; see `ferra-src/STAGE1.md`).
See `README.md` and `docs/SPEC.md` for the full lists.

## 4. How to publish this release (for Dat)

No publishing has been done. The GitHub connector Luna uses has **no
`create_release`, `create_tag`, or release-asset upload tool**
(verified 2026-12-09: the v1.0.0 release attempt was blocked on this
exact gap), so the tag and the release must be created by Dat — either
with the commands below or in the GitHub web UI. Run these steps from
the repo root (`workspace/work/ferra-lang`), with the GitHub account
`datnp1003` already authenticated. The local commit hash for the
version bump is filled in by Luna when the release is prepared (see
the report that accompanies this file); the tag must point at that
commit.

```sh
# 1. Make sure the working tree is clean and on the release commit
git status --short          # expect empty output
git log --oneline -1        # expect the v1.2.0 version-bump commit

# 2. Push the release commit to GitHub (if not already pushed)
git push origin main

# 3. Tag the release (annotated tag, pointing at the release commit)
git tag -a v1.2.0 -m "Ferra v1.2.0 — real traits, floats, multithreading, self-hosting"
git push origin v1.2.0

# 4. Create the GitHub release (tag v1.2.0, title "Ferra v1.2.0")
#    Release body: copy sections 1–3 of this file (everything above
#    this section). Attach the release binary:
#    release/ferra-1.2.0-linux-x86_64
#    (or with gh:)
gh release create v1.2.0 release/ferra-1.2.0-linux-x86_64 \
  --title "Ferra v1.2.0" \
  --notes-file docs/releases/RELEASE-v1.2.md
```

Or web UI: Releases → Draft a new release → tag `v1.2.0`, title
`Ferra v1.2.0`, paste sections 1–3 of this file as the body, upload
`release/ferra-1.2.0-linux-x86_64` as the asset.
Expected URL: https://github.com/datnp1003/ferra/releases/tag/v1.2.0

Notes:

- The release binary is **not** committed to the repo
  (`release/` is git-ignored); it is a release asset only. It lives
  at `workspace/work/ferra-lang/release/ferra-1.2.0-linux-x86_64`
  (2,344,944 bytes, SHA-256 in §3 above).
- Stage binaries (`ferra-src-clean/clean-stage1/2/3`,
  `ferra-src-clean/port-stage1/2/3`, `ferra-src/stage1-ferra`,
  `stage2-ferra`) are also git-ignored and are **not** part of the
  release — they are kept on Luna's server for re-verification.
- The logo PNG/ICO files are git-ignored (`*.png`, `*.ico`) and were
  **not** pushed to GitHub — upload `ferra-logo-final.png` manually
  if the release page should show it.
- After publishing, the next step is v1.3 (channels first, per
  `docs/design/V1.2.md`), then Windows/macOS, package manager + LSP/formatter
  (v2.0), GUI/web/network via libraries (after v2.0).

## 5. Intro post — draft

### Vietnamese

> **Ferra v1.2.0 — ngôn ngữ lập trình biên dịch thẳng ra mã máy.**
>
> Nhanh như C, an toàn như Rust: không VM, không GC, không LLVM —
> code Ferra biên dịch thẳng thành file ELF chạy được ngay. Có
> ownership với borrow checker, trait thật, float, và từ v1.2 có cả
> đa luồng với `Mutex` mà không sợ data race.
>
> Đặc biệt: compiler Ferra viết bằng chính Ferra, tự biên dịch chính
> nó — stage-2 với stage-3 byte-identical. Mã nguồn mở tại
> https://github.com/datnp1003/ferra — tải binary v1.2.0 về chạy thử:
> `ferra run tests/fib.fer` → `55`.

### English

> **Ferra v1.2.0 — a programming language that compiles straight to
> machine code.**
>
> Fast like C, safe like Rust: no VM, no GC, no LLVM — Ferra code
> compiles straight to a runnable ELF binary. Ownership with a borrow
> checker, real traits, floats, and since v1.2, multithreading with
> `Mutex` and no data races.
>
> Best of all: the Ferra compiler is written in Ferra itself and
> compiles itself — stage-2 and stage-3 are byte-identical. Open
> source at https://github.com/datnp1003/ferra — grab the v1.2.0
> binary and try it: `ferra run tests/fib.fer` → `55`.
