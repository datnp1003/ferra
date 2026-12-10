# Ferra v3.1.0 — Release Notes

> **Status: ready to publish.** Everything in this file was verified on
> Luna's server on 2026-12-10 (Rust 1.100.1, `PATH` includes
> `$HOME/.cargo/bin`). Nothing in this file has been published yet —
> publishing is Dat's step (see §4). Do not edit `ferra-logo-final.png`;
> it is the official logo.
>
> **Why v3.1.0:** this release is cut from the latest code and numbered
> **3.1.0**. It is the FerOS prerequisite release: freestanding mode,
> raw pointers, inline asm and `volatile` (docs/design/V3.1.md), implemented in the
> Rust compiler and ported to the Ferra-written compiler (docs/self-hosting/PORT-V3.1.md).
> `docs/SPEC.md` is v3.1 final and `README.md` shows `ferra 3.1.0`. The
> v3.0.0 release was published by Dat on 2026-12-10
> (https://github.com/datnp1003/ferra/releases/tag/v3.0.0); this 3.1.0
> release adds the FerOS prerequisites on top of v3.0.0.
>
> **QEMU boot is NOT verified.** QEMU is not installed on the build
> host, so no freestanding binary has ever booted — the structural
> gates in §3 are the substitute, and the QEMU gate is Dat's manual
> step (see §3). The F0 32-bit Multiboot stub / long-mode switch is
> still open (docs/design/V3.1.md §10 Q1): v3.1.0 gives you a compiler that emits a
> bootable ELF, the stub itself is F0 work written in Ferra + `asm!`.

## 1. What Ferra is

Ferra is a memory-safe programming language that compiles **straight to
x86-64 machine code** — a Linux ELF executable (and a Windows PE
executable too), with no LLVM, no external assembler or linker, and no
garbage collector. It is written in Rust, has Rust-like syntax and
ownership (moves, borrows, no null), and is deliberately simpler than
Rust: no lifetime annotations, no struct holding a reference.

- **Fast like C:** native machine code, direct ELF/PE emission, no VM,
  no bytecode, no interpreter.
- **Safe like Rust:** ownership + a borrow checker that rejects
  use-after-move, dangling references and double mutable borrows at
  compile time; bounds checks panic at runtime (exit 101).
- **Self-hosting:** the Ferra compiler is itself written in Ferra and
  compiles itself — stage-2 and stage-3 binaries are byte-identical
  (see §3). The Ferra-written compiler now supports v3.1.0 projects and
  freestanding output, and reports `ferra 3.1.0`, the same as the Rust
  compiler.
- **Multithreaded:** `std::thread::spawn` / `join` and `Mutex<T>` (v1.2),
  bounded multi-producer channels (v1.3), with `Send`/`Sync` enforced
  by the compiler — no data races in safe code.
- **Packages (v2.0):** projects with `ferra.toml` manifests,
  path dependencies, a `ferra.lock` lockfile and workspaces — the
  foundation for grouping GUI / web / network / game libraries.
- **Editor support (v2.0):** `ferra fmt` formats code
  (idempotent, comment-preserving) and `ferra lsp` is a stdio
  language server with diagnostics, hover, go-to-definition and
  completion with 12 snippet templates. A VS Code extension
  (`editors/vscode/`) ships the language, grammar, snippets and an
  LSP client.
- **Freestanding (v3.1.0):** Ferra programs can now run with no Linux
  underneath — raw pointers, inline asm and `volatile` for hardware
  access, an OS-free runtime with a bump allocator — so an operating
  system can be written in Ferra. That is the FerOS prerequisite
  (docs/design/FEROS.md §3.5, F0).

Repository: https://github.com/datnp1003/ferra

## 2. Changelog — v2.1 → v3.1.0

### v3.1.0 — freestanding mode, raw pointers, inline asm, `volatile` (2026-12-10, `docs/design/V3.1.md`, `docs/SPEC.md` v3.1.0)

- **Freestanding mode:** `--target freestanding-x86_64` (or
  `freestanding = true` in `ferra.toml`, or `ferra new
  --freestanding` to scaffold a kernel project). `--boot
  multiboot2` emits a 60-byte Multiboot2 header so GRUB / QEMU
  `-kernel` can load the image; `--linker-script` accepts a small
  subset (default layout: `.text` at `0x100000`, 64 KiB stack,
  16 MiB heap). Hosted-only items are compile errors naming the
  item, never silent miscompiles: `println!`, `std::fs`,
  `std::env::args`, `std::thread` / `Mutex`, `std::sync::mpsc`,
  `std::net`. `ferra run` refuses freestanding binaries with a
  clear error — boot them under QEMU.
- **Raw pointers:** `*const T` / `*mut T` types, `&raw const` /
  `&raw mut` address-of without a borrow, `*p` dereference,
  `p.offset(n)` / `p.add(n)` / `p.sub(n)`, `p.is_null()`,
  pointer↔integer `as` casts, `Box::into_raw` / `Box::from_raw`,
  `unsafe fn`. All use is confined to `unsafe`; raw pointers are
  `Copy` but neither `Send` nor `Sync`, so they cannot cross a
  `spawn` boundary. A safe `fn` may not return a borrow derived
  from a raw pointer — it must be `unsafe fn`.
- **Inline asm:** `asm!` as a builtin macro (`in` / `out` /
  `inout` / `const` operands, positional `{0}` placeholders,
  `options(nostack, nomem, preserves_flags, readonly)`),
  `unsafe`-only. The direct emitter encodes a fixed whitelist
  (§5.5 of docs/design/V3.1.md); `--emit-asm` passes any template through to
  GNU `as`. The compiler spills all live locals around every
  `asm!`, so a clobbered register costs performance, never
  correctness.
- **`volatile`:** `p.read_volatile()` / `p.write_volatile(v)`
  methods on raw pointers — exactly one load/store each, never
  elided, folded or reordered past another volatile access.
  Mixing `*p` and `p.read_volatile()` on one pointer in one
  function is a compile error. Volatile is for memory-mapped
  hardware registers (VGA text buffer at `0xB8000`, virtio/APIC);
  port-mapped I/O uses `asm!` (`in`/`out`).
- **OS-free runtime:** a freestanding binary is a single `PT_LOAD`
  `RWE` ELF with a `.bss` (64 KiB stack), a 16 MiB bump heap
  (`ferra_alloc` / `ferra_free` no-op / `ferra_realloc`),
  a generated `_start` (sets the stack, saves the boot info,
  calls `main`, then halts), `ferra_boot_info()` for the
  Multiboot2 info pointer, and panic-to-halt with the message
  recorded in `__ferra_panic_info`. **No Linux syscall is emitted:**
  the `.text` contains no `syscall` opcode and no `int 0x80`
  (checked structurally, §3). `kernel_main()` is the full-control
  entry point: no generated `_start` at all, the program owns the
  machine from the first instruction.
- **As-built deviations** from the docs/design/V3.1.md design are recorded in
  docs/design/V3.1.md §14 (IR `RawPtr` spelling, 60-byte Multiboot2 header,
  asm-path `load_addr`, stack-array layout, `as` precedence,
  contextual `&raw`, asm whitelist subset, freestanding panic-info
  recording msg pointer/length only, `kernel_main` CLI warning).
- **Not in v3.1.0:** no FerOS kernel code itself, no bootloader, no
  interrupts/IDT, no threads/channels/`Mutex` in freestanding
  mode, no `std::fs`/`std::env`/`std::net`/`println!` there, no
  32-bit entry stub or long-mode switch emitted by the compiler
  (docs/design/V3.1.md §10 Q1 — F0 work), no guard pages, no W^X segments,
  no floating-point/SIMD asm operands, no atomics, no
  `Box::leak`, no pointer subtraction or comparison ordering.

### v3.1.0 — ported to the Ferra-written compiler (2026-12-10, `docs/self-hosting/PORT-V3.1.md`)

- The Ferra-written compiler (`ferra-src-clean/`) now parses and
  emits all of v3.1.0: raw pointers, `asm!` (whitelist encoder),
  volatile, the freestanding runtime, `--boot` / `--linker-script`
  (restricted form) / `freestanding = true` / `ferra new
  --freestanding`. Re-bootstrapped: port-stage2 vs port-stage3
  byte-identical (3,991,701 bytes), both `ferra 3.1.0`.
  Freestanding hello/VGA/heap ELFs are byte-identical under the
  Rust compiler and port-stage3 (13,219 / 12,987 / 13,531 bytes);
  all 17 negative fixtures produce the same error text under both
  compilers.
- **Two bugs fixed in the port** (both with regression tests):
  `IR_PRINTLIT` not remapped by `ir_split_asm_strs` (a `println!`
  after an `asm!` printed the wrong string), and a pre-existing
  AST/IR binop-code confusion in the lowering const fold
  (`1792 | 65` folded as `1792 << 65` = 3584).
- **Left Rust-only by design** (docs/design/V3.1.md §10.2): the full
  linker-script parser (the Ferra compiler accepts only the
  built-in default layout + `ENTRY` override), `--emit-asm`
  passthrough for `asm!` (the Ferra compiler has no `--emit-asm`
  emitter), QEMU harness tooling.
- **Not ported yet:** the `write_all` slice-box leak fix (Rust
  commit `b47d5f7`) is still not in the Ferra compiler's lowering
  — recorded open in `.agents/plan.md`, needs a separate port +
  re-bootstrap.

### Also new since v2.1.0

These landed after the v2.1.0 release notes were written and ship
for the first time in v3.1.0:

- **`std::net` (docs/design/NET.md §1, Linux-only v1):** `TcpListener` /
  `TcpStream` / `UdpSocket` + `String::from_utf8`, raw syscalls in
  both emitters, SIGPIPE ignored in `_start`; loopback echo,
  bind-fail, connect-refused, UDP recv and from_utf8 valid/invalid
  verified in both emitters. No DNS/IPv6, no `shutdown` /
  `try_clone` / timeouts / non-blocking / `local_addr`, no TLS;
  `std::net` is a compile error on Windows/macOS. UDP `send_to`
  could not be verified end-to-end in the sandbox (EPERM on
  `sendto` with a destination — sandbox restriction, not a Ferra
  bug; emitted syscall arguments verified via strace).
- **HTTP library + example server (docs/design/NET.md §2 + §3):** Ferra
  package `packages/http/` (`Request` / `Response`,
  `read_request` / `parse_request`, `write_response`, minimal
  JSON) + `packages/hello-server/` (127.0.0.1:18080; `GET /` →
  200 HTML, `GET /api/hello` → 200 JSON
  `{"message":"hello, ferra"}`, unknown → 404, wrong method →
  405). Live `curl -i` diffs byte-identical to the golden files
  (166 / 116 / 116 / 134 bytes); survival gates pass (malformed
  input + client disconnect + SIGPIPE leave the server answering
  200). As-built API differs from the docs/design/NET.md §2 contract where
  the language does not support the design's spelling — see docs/design/NET.md
  §7 Q9–Q14. **Fixed:** the allocator-lock phases 1–2 — the
  pre-existing compiler bug that corrupted the heap when spawned
  threads allocated concurrently is fixed (direct emitter:
  `ferra_alloc` / `ferra_free` under a `ferra_alloc_lock` futex
  lock; `--emit-asm` uses the same locked allocator instead of
  libc `malloc`). The repro `tests/threads_alloc.fer`
  (`22000 22000`) passes under both emitters (it crashed before).
- **macOS ARM64 (docs/design/WINDOWS-MACOS.md §7.7):** `--target
  macos-aarch64` — AArch64 encoder + IR emitter + runtime +
  Mach-O arm64 writer (16 KiB pages, `__text` at file offset
  0x4000, `LC_BUILD_VERSION` min 11.0, deterministic `LC_UUID`,
  CodeDirectory ad-hoc signature). `file` recognises the fib
  Mach-O (`Mach-O 64-bit arm64 executable`, 51,104 bytes).
  Structural fixtures pass; **no binary has been executed on a
  real Mac** — execution is Dat's manual step. Known limits: same
  as Intel (no `__unwind_info`, `create_dir_all` / `read_dir` /
  `current_dir` return `Err`, signature not validated with
  `codesign --verify`).
- **LSP + formatter ported to the Ferra-written compiler
  (docs/self-hosting/PORT-LSP-FMT.md):** `ferra lsp` server in
  `ferra-src-clean/lsp_lsp.fer`, session harness `check_lsp.sh`
  60/60, stage-2 vs stage-3 byte-identical (3,513,845 bytes at
  the time).
- **FAQ** (`docs/FAQ.md`) updated to the v3.1.0 verified state.

### Carried over from v2.1 (unchanged in this release)

- Package manager, LSP + formatter, VS Code extension, macOS
  Intel target (structurally), bounded mpsc channels, tuple
  destructuring, RAM optimisation (213 MB), Windows PE32+ target,
  `srep` / `sortuniq` tools, `.agents/` docs — see
  `docs/releases/RELEASE-v2.1.0.md`.

## 3. Verified numbers (2026-12-10, release build)

Built and checked on Luna's server with Rust 1.100.1, all measured
in this release-prep run (debug compiler for `cargo test`, release
binary for the release-binary rows, port-stage3 for the Ferra-compiler
rows):

| Check | Command | Result |
|---|---|---|
| Test suite | `cargo test` | **454 passed, 0 failed** (438 unit + 7 http_e2e + 9 lsp_sessions) |
| Release build | `cargo build --release` | `target/release/ferra`, 4,548,616 bytes, 1m 45s |
| Release binary SHA-256 | `sha256sum release/ferra-3.1.0-linux-x86_64` | `8468905a61ae7ee5372c30025f4bb8dc997cf599f778eacfb8805756d6ea7fd8` |
| Version | `./release/ferra-3.1.0-linux-x86_64 --version` | `ferra 3.1.0` |
| fib | `ferra run tests/fib.fer` | `55` |
| hello | `ferra run examples/hello.fer` | `hello, ferra` |
| wc | `ferra run examples/wc.fer -- examples/wc_input.txt` | `4 13 75` (matches system `wc`) |
| traits | `ferra run tests/traits.fer` | `21, (3, 4), 42, (6, 8), 42, (2, 4), HELLO, 2, 10` |
| floats | `ferra run tests/floats.fer` | `3.75`, `pi=3.14159`, `NaN`, `inf` (among others) |
| threads_alloc | `ferra run tests/threads_alloc.fer` | `22000 22000` |
| threads spawn | `ferra run tests/threads_spawn.fer` | `5050` |
| threads mutex | `ferra run tests/threads_mutex.fer` | `4000` (4 threads × 1000) |
| channels basic | `ferra run tests/channels_basic.fer` | `15` |
| channels mpsc | `ferra run tests/channels_mpsc.fer` | `1000` (4 senders × 250) |
| channels pipeline | `ferra run tests/channels_pipeline.fer` | `110` |
| Package wc (project mode) | `ferra build -p wc --manifest-path packages/wc/ferra.toml`, then `./packages/wc/target/wc examples/wc_input.txt` | `4 13 75` (byte-identical to `examples/wc.fer`) |
| ELF output | `file` on binaries built by the release binary | `ELF 64-bit LSB executable, x86-64, statically linked, no section header` |
| Freestanding hello | `ferra build tests/freestanding_hello.fer --target freestanding-x86_64 --boot multiboot2` | 13,219 bytes; Multiboot2 magic `0xE85250D6`, 60-byte header, checksum ≡ 0 mod 2³², entry tag `0x10003c` == `e_entry`, `.text` at `0x100000`, `.bss` NOBITS, single `PT_LOAD` RWE, no `syscall`/`int 0x80` in `.text`, all six runtime symbols present |
| Freestanding VGA | `ferra build tests/freestanding_vga.fer --target freestanding-x86_64 --boot multiboot2` | 12,987 bytes; same structural checks pass |
| Freestanding heap | `ferra build tests/freestanding_heap.fer --target freestanding-x86_64 --boot multiboot2` | 13,531 bytes; same structural checks pass |
| Freestanding ELFs, Rust vs port-stage3 | `cmp` of the three ELFs built by each compiler | **byte-identical, all three** |
| v3.1.0 hosted fixtures | `rawptr_basic`, `volatile_basic`, `asm_basic`, `freestanding_heap_hosted` under Rust and port-stage3 | byte-identical stdout (`42`, `done`, `619500`, …) |
| Formatter | `ferra fmt --check` on all v3.1.0 fixtures | clean |
| Bootstrap | release binary builds `port-stage1` (3,994,460 bytes, 0.91 s) → `port-stage2` (27.1 s) → `port-stage3` (27.6 s); `cmp port-stage2 port-stage3` | exit 0 — **byte-identical**, 3,991,701 bytes; both report `ferra 3.1.0`; stage-3 kept |
| Ferra compiler gates (port-stage3) | fib / wc / threads_alloc / spawn / mutex / mpsc / pipeline / package wc | `55` / `4 13 75` / `22000 22000` / `5050` / `4000` / `1000` / `110` / `4 13 75` |
| Ferra compiler drivers (port-stage3) | test driver, e2e harness, LSP harness | **94/94**, **59/59**, **60/60** |

Notes:

- **QEMU boot is NOT verified** — `qemu-system-x86_64` is not
  installed on the build host (`which qemu-system-x86_64` finds
  nothing), so no freestanding binary has ever booted. The
  freestanding rows above are structural verification + hosted
  dual-build only (docs/design/V3.1.md §9.2). The QEMU gate
  (`qemu-system-x86_64 -kernel hello.elf -serial stdio -display
  none -device isa-debug-exit,iobase=0xf4,iosize=0x04`, expecting
  `hello, feros` and exit code `0x21`) is Dat's manual step, or a
  CI runner with QEMU installed. **Do not claim v3.1.0 "boots on
  QEMU" until that gate has actually run.**
- **The F0 32-bit Multiboot stub / long-mode switch is still
  open** (docs/design/V3.1.md §10 Q1): v3.1.0 does not emit the stub — GRUB
  enters in 32-bit protected mode and the kernel must switch to
  long mode itself, in Ferra + `asm!`. The generated `_start`
  is the 64-bit half, entered after the switch. That decision
  must be recorded in docs/design/FEROS.md §3.2.3 before F0 code is written.
- **Windows execution was not re-verified in this release-prep
  run** — `wine` is not installed in this session, so the `.exe`
  was verified structurally only. Execution under Wine 9.0 was
  verified during the Windows step on 2026-12-09; see
  `docs/design/WINDOWS-MACOS.md`. Real-Windows execution is still unverified.
- **macOS execution is unverified** (Intel and ARM64) — no macOS
  runner on the Linux build host. Run the Mach-O binaries on a
  real Mac and `codesign --verify` them (docs/design/WINDOWS-MACOS.md §7.5,
  §7.7).
- **Open bugs carried over, not fixed in this release:** the
  Intel macOS `ferra_argc` bug (`.agents/plan.md` — points into
  read-only `__const` instead of `__data`) and the Ferra-written
  compiler's `write_all` slice-box leak (Rust fix `b47d5f7` not
  ported).
- The release binary itself is a `cargo build --release` product
  (dynamically linked Rust binary, 4,548,616 bytes); Ferra programs
  it builds are static ELF executables, as the ELF row above shows.

Known limits (all fail with a clear `error:` instead of
miscompiling): no `dyn`, no associated types/consts, no default
trait bodies, no unbounded channels / `try_send` / `try_recv` /
`select`, no async, no atomics, no registry/git dependencies, no
GUI / web / networking in core (networking is `std::net` + the
HTTP package, Linux-only). LSP has no references / rename /
signature help (see §2). Freestanding limits: no guard pages, no
W^X, bump heap never reclaims (16 MiB then halt on OOM), no
floating-point/SIMD asm operands. See `README.md` and `docs/SPEC.md`
for the full lists.

## 4. How to publish this release (for Dat)

No publishing has been done. The GitHub connector Luna uses has **no
`create_release`, `create_tag`, or release-asset upload tool**, so
the tag and the release must be created by Dat — either with the
commands below or in the GitHub web UI. Run these steps from the
repo root (`workspace/work/ferra-lang`), with the GitHub account
`datnp1003` already authenticated. The local commit hash for this
release prep is filled in by Luna in the report that accompanies
this file. The v2.1.0 code is already pushed to GitHub `main`
(`cd46c8f`); this release-prep commit only adds the v3.1.0 work
(version bump, `docs/releases/RELEASE-v3.1.0.md`, plan update), so push it first
(step 2) — or create the tag from the already-pushed `cd46c8f` head
if the release-prep commit is not pushed yet (but then the tag
would not contain the v3.1.0 version bump — push first).

```sh
# 1. Make sure the working tree is clean and on the release commit
git status --short          # expect empty output
git log --oneline -1        # expect the v3.1.0 release-prep commit

# 2. Push the release-prep commit to GitHub
git push origin main

# 3. Tag the release (annotated tag, pointing at the release commit)
git tag -a v3.1.0 -m "Ferra v3.1.0 — freestanding mode, raw pointers, inline asm, volatile (FerOS prerequisites)"
git push origin v3.1.0

# 4. Create the GitHub release (tag v3.1.0, title "Ferra v3.1.0")
#    Release body: copy sections 1–3 of this file (everything above
#    this section). Attach the release binary and a SHA256SUMS file:
#    release/ferra-3.1.0-linux-x86_64
#    (or with gh:)
sha256sum release/ferra-3.1.0-linux-x86_64 > release/ferra-3.1.0-SHA256SUMS
gh release create v3.1.0 release/ferra-3.1.0-linux-x86_64 release/ferra-3.1.0-SHA256SUMS \
  --title "Ferra v3.1.0" \
  --notes-file docs/releases/RELEASE-v3.1.0.md
```

Or web UI: Releases → Draft a new release → tag `v3.1.0`, title
`Ferra v3.1.0`, paste sections 1–3 of this file as the body, upload
`release/ferra-3.1.0-linux-x86_64` and the SHA256SUMS file as assets.
Expected URL: https://github.com/datnp1003/ferra/releases/tag/v3.1.0

Notes:

- The release binary is **not** committed to the repo
  (`release/` is git-ignored); it is a release asset only. It lives
  at `workspace/work/ferra-lang/release/ferra-3.1.0-linux-x86_64`
  (4,548,616 bytes, SHA-256 in §3 above). **As with v2.1.0, a clone
  of the repo will not contain this binary** — download it from
  Luna's link (ask Luna for a fresh upload link) and place it in
  `release/` before running `gh release create`, or upload it
  through the web UI. **Use this new binary, not the v2.1.0 binary**
  (3,633,328 bytes, SHA-256 starting `cd1b3ce4…`).
- **Upload the SHA256SUMS file too** — the installer
  (`tooling/install.sh`) verifies the binary against
  `ferra-<version>-SHA256SUMS` when it exists, and cannot install
  from GitHub at all until the release has the binary asset.
- Stage binaries (`ferra-src-clean/port-stage1/2/3`,
  `ferra-src-clean/clean-stage1/2/3`, `ferra-src/stage1-ferra`,
  `stage2-ferra`) are also git-ignored and are **not** part of the
  release — they are kept on Luna's server for re-verification.
- The logo PNG/ICO files are git-ignored (`*.png`, `*.ico`) and were
  **not** pushed to GitHub — upload `ferra-logo-final.png` manually
  if the release page should show it.
- The VS Code extension source is versioned 3.1.0
  (`editors/vscode/package.json`); the packaged `.vsix` on disk is
  still an older build — repackage it for 3.1.0 before publishing
  to the marketplace.
- After publishing, the next step is FerOS F0: the 32-bit
  Multiboot stub + long-mode switch (docs/design/V3.1.md §10 Q1), then the
  freestanding "hello" kernel printing to serial on QEMU — the
  gate v3.1.0 could not run here.

## 5. Intro post — draft

### Vietnamese

> **Ferra v3.1.0 — chạy không cần hệ điều hành: freestanding mode, raw pointer, inline asm, volatile.**
>
> Ngôn ngữ lập trình biên dịch thẳng ra mã máy, nhanh như C, an
> toàn như Rust: không VM, không GC, không LLVM. Ferra giờ biên
> dịch được chương trình chạy trần trên phần cứng — không Linux,
> không libc, không syscall: `--target freestanding-x86_64` với
> Multiboot2 header, heap bump 16 MiB, `_start` tự sinh rồi halt.
> Muốn chạm phần cứng thì có raw pointer `*mut u8`, `&raw`,
> `asm!("out dx, al", ...)` và `read_volatile` /
> `write_volatile` — tất cả gói trong `unsafe`, code an toàn thì
> vẫn an toàn như cũ.
>
> Đây là bước chuẩn bị cho FerOS — hệ điều hành viết bằng chính
> Ferra. Cùng lúc đó: `std::net` với TCP/UDP socket, thư viện HTTP
> và example server, target macOS ARM64, và compiler Ferra tự biên
> dịch chính nó — stage-2 với stage-3 byte-identical, binary
> freestanding cũng byte-identical giữa hai compiler. Mã nguồn mở
> tại https://github.com/datnp1003/ferra — tải binary v3.1.0 về
> chạy thử: `ferra run tests/fib.fer` → `55`. (Lưu ý: boot trên
> QEMU vẫn chưa được kiểm chứng — máy build không có QEMU.)

### English

> **Ferra v3.1.0 — runs with no OS underneath: freestanding mode, raw pointers, inline asm, volatile.**
>
> A programming language that compiles straight to machine code —
> fast like C, safe like Rust: no VM, no GC, no LLVM. Ferra now
> compiles programs that run bare on the hardware — no Linux, no
> libc, no syscalls: `--target freestanding-x86_64` with a
> Multiboot2 header, a 16 MiB bump heap, a generated `_start` that
> halts. To touch hardware there are raw pointers `*mut u8`,
> `&raw`, `asm!("out dx, al", ...)` and `read_volatile` /
> `write_volatile` — all confined to `unsafe`, while safe code
> stays exactly as safe as before.
>
> This is the prerequisite step for FerOS — an operating system
> written in Ferra itself. Alongside it: `std::net` with TCP/UDP
> sockets, an HTTP library and example server, a macOS ARM64
> target, and the Ferra compiler compiling itself — stage-2 and
> stage-3 byte-identical, and freestanding binaries byte-identical
> between the two compilers. Open source at
> https://github.com/datnp1003/ferra — grab the v3.1.0 binary and
> try it: `ferra run tests/fib.fer` → `55`. (Note: booting on QEMU
> is still unverified — the build machine has no QEMU.)
