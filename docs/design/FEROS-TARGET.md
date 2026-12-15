# FerOS target (`--target feros-x86_64`) — Stages 1, 3 and 4

Status: Stage 1 of compiler-on-FerOS, approved by Dat
2026-12-14, implemented in the Rust compiler (direct
emitter). Stage 3 (also approved 2026-12-14) ported the
target into the Ferra-written compiler
(`ferra-src-clean/`), so the compiler itself runs on FerOS
and compiles programs on-device (§9). The `--emit-asm`
emitter still does not know the target (see §7).

## 1. Goal

`ferra build prog.fer --target feros-x86_64` on a Linux host
emits an ELF64 user program that runs in ring 3 on FerOS,
using the FerOS syscall ABI (`int 0x80`, number in `rax`,
args in `rdi`/`rsi`/`rdx`, result in `rax`, negative errno
on failure — FerOS `kernel/src/syscall-abi.fer`) instead of
Linux syscalls. This is step 1 of packaging the Ferra
compiler itself for FerOS (FerOS `docs/SELFBUILD.md`): first
the target, then compiler size, then an on-device
assembler/linker story.

## 2. ELF layout (the FerOS loader convention)

The FerOS ELF loader (`fs/vfs/src/elf.fer`) accepts
ET_EXEC/ET_DYN, EM_X86_64, at most 9 program headers,
page-aligned `PT_LOAD` vaddrs inside
`[0x2000000, 0x2000000 + 64 MiB)`, entry inside the load
range. It maps `[base, image_top + heap_size)` as fresh
zeroed user pages, where `image_top` is the top of the
highest `PT_LOAD` (`p_vaddr + p_memsz`) and `heap_size`
defaults to 1 MiB, or the value in a `PT_NOTE` named
`FerOS` type 1 (u64 bytes, capped at 56 MiB by the kernel).

The FerOS target emits exactly that shape:

- one `PT_LOAD` (R+W+X) at `0x2000000`, `p_offset = 0`,
  `.text` at file offset `0x100` (ELF header + 2 program
  headers + the note), then `.rodata` with the writable
  runtime quads at its tail (same layout as Linux);
- `p_filesz` = file size, `p_memsz = p_filesz + 2 MiB`.
  The extra 2 MiB is the program stack: the kernel gives
  a task only an 8 KiB user stack, so `_start` switches
  `rsp` to the top of this reserved region before calling
  `main`. (It was 256 KiB until Stage 4, §10: compiler
  codegen recursion overflowed it on FerOS and silently
  corrupted the writable `.rodata` tail below the stack.
  There is no guard page; a program that recurses past
  2 MiB still corrupts its own image instead of
  faulting.)
- one `PT_NOTE` (`FerOS`, type 1) requesting a heap,
  16 MiB by default, settable with `--feros-heap <MiB>`
  (1..56, the loader cap; Stage 3, §9). The heap is the
  region the loader maps above `image_top`; `_start`
  initialises the bump pointer to
  `align_up(image_top, 4096)` and the heap end to that plus
  the requested size minus one page of slack. The loader
  eagerly zeroes image + heap, so a large request is paid
  on every exec — hence the flag instead of a larger
  default.

Entry is `_start` (first byte of `.text`). It sets up the
stack and heap, copies `argc`/`argv` from the FerOS argv
page at `0x6000000` (u64 argc, then argc u64 pointers to
NUL-terminated strings) into `ferra_argc`/`ferra_argv`,
initialises `dyn Trait` vtables, calls `main`, and exits
with its return value via `SYS_EXIT` (0).

## 3. Runtime: one translation trampoline

The hosted runtime helpers in `src/elf.rs` issue Linux
syscalls through a single emitter method, `Emitter::syscall`.
On the FerOS target that method emits a `call` to
`ferra_feros_syscall`, a runtime trampoline that translates
the Linux syscall number/arguments the helper set up into
the FerOS ABI and executes `int 0x80`. The trampoline
preserves every register except `rax` (result), `rcx` and
`r11` (the two registers a Linux `syscall` clobbers), so
helper code is unchanged.

| Linux (helper) | FerOS | Notes |
| --- | --- | --- |
| `read` 0 | `SYS_READ` 2 | chunked to 64 KiB (kernel `user_ptr_ok` cap); `EAGAIN` retried after `SYS_SLEEP` 10 ms; a 0 return on fd 0 (non-blocking console, no input yet) is retried after sleep so stdin reads block like Linux; fd ≥ 3 returns 0 at EOF as-is |
| `write` 1 | `SYS_WRITE` 1 | chunked to 64 KiB, partial writes and `EAGAIN` (pipe/log ring full) retried; returns total written |
| `open` 2 | `SYS_OPEN` 8 | flags masked to access mode + `O_CREAT`/`O_TRUNC`/`O_APPEND`, whose values FerOS deliberately shares with Linux (64/512/1024); other bits (e.g. `O_DIRECTORY`, `O_CLOEXEC`) dropped; mode passed through |
| `close` 3 | `SYS_CLOSE` 9 | FerOS fds ≥ 3 are files; closing 0/1/2 returns `-EBADF` |
| `mmap` 9 | bump heap | anonymous mappings only (the allocator and thread stacks); page-rounded bump allocation from the §2 heap, `-ENOMEM` when exhausted (allocator panics `out of memory`, exit 101) |
| `munmap` 11 | — | no-op returning 0; freed regions leak until exit (the 4 KiB freelist still recycles) |
| `rt_sigaction` 13 | — | no-op returning 0 (no signals on FerOS; the SIGPIPE ignore in `_start` is skipped entirely on this target) |
| `sched_yield` 24 | `SYS_YIELD` 4 | |
| `nanosleep` 35 | `SYS_SLEEP` 5 | `timespec` converted to milliseconds (FerOS sleep granularity is 10 ms ticks) |
| `getpid` 39 | — | returns 1 (no pid syscall yet; `std::process` is gated off anyway) |
| `exit` 60 / `exit_group` 231 | `SYS_EXIT` 0 | never returns |
| `mkdir` 83 | `SYS_MKDIR` 10 | mode argument dropped (FerOS ignores it) |
| `rmdir` 84 | `SYS_UNLINK` 26 | FerOS unlink removes empty directories too (same VFS op the shell `rmdir` uses) |
| `chmod` 90 | `SYS_CHMOD` 24 | |
| `futex` 202 | yield | `FUTEX_WAIT`: if the word no longer equals the expected value return 0 at once, else `SYS_YIELD` and return 0 (spurious wakeup — every caller loops and re-checks); `FUTEX_WAKE`: return 0. Single-threaded only (see §5), so this is a correct, if busy, wait |
| `clock_gettime` 228 | `SYS_TIME` 30 / `SYS_TICKS` 21 | realtime: epoch seconds from `SYS_TIME`, nanoseconds 0; monotonic: ticks (100 Hz) × 10 ms. Resolution is therefore 1 s / 10 ms |
| `newfstatat` 262 | `SYS_STAT` 34 | only the existence check `create_dir_all` performs is emulated: FerOS stat words are written to a scratch, the Linux `struct stat` is zeroed, 0/`-ENOENT` returned |
| `unlinkat` 263 | `SYS_UNLINK` 26 | `AT_FDCWD` + path; flags dropped |
| `getrandom` 318 | `SYS_GETRANDOM` 37 | chunked to the kernel's 1024-byte cap |
| `getcwd` 79 | — | writes `"/"` and returns the buffer (Stage 3): FerOS has no per-process cwd and resolves relative paths from the root, so `/` is the honest answer; `-ERANGE` if the buffer is under 2 bytes |
| anything else | — | `-ENOSYS` (-38) |

The allocator lock uses the macOS-style spinlock
(`xchg` + `pause`) on FerOS instead of the futex lock in
the Rust emitter, and `ferra_futex_wait`/`ferra_futex_wake`
use the yield semantics above, so `Mutex`, channels and
`Condvar` work single-threaded. The Ferra-written runtime
keeps its futex lock on FerOS; uncontended, the yield
semantics make it behave identically single-threaded.

## 4. What works

- `println!`/`eprintln!`, panic messages (exit 101),
  `std::env::args()`
- heap types: `String`, `Vec`, `Box`, slices, enums,
  `HashMap` — everything built on `ferra_alloc`
- `std::fs::read_to_string` / `read_bytes` / `read_up_to`,
  `write` / `write_bytes` / `append` / `append_bytes`,
  `create_dir_all`, `remove_file`, `remove_dir`,
  `set_executable` (chmod)
- stdin: `std::io::read_line` / `read_stdin_bytes` and the
  `std::io` fd helpers (`open`/`read_fd`/`write_fd`/
  `close_fd`) over FerOS fds
- `std::time::unix_now` and friends at FerOS resolution
  (§3), `std::thread::sleep` / `yield_now`, atomics,
  `Mutex`, channels, `Condvar` (single-threaded)
- relative paths are passed to the VFS unchanged; FerOS
  resolves them from the root (there is no per-process cwd
  yet), so prefer absolute paths
- (Stage 3) `std::fs::read_dir` over `SYS_LIST` (11): the
  runtime lists into a 64 KiB buffer (FerFS caps a volume
  at 120 inodes, so it cannot truncate in practice),
  retries on `-EAGAIN`, and splits the newline-separated
  names into the same `Vec<String>` shape as Linux.
  `std::env::current_dir` / `std::fs::current_dir` return
  `"/"` (see the `getcwd` row in §3)
- (Stage 3) `std::process::run_capture` builds but is a
  stub returning failure, like Windows/macOS — the
  Ferra-written compiler calls it only for the `ferra test`
  harness, which cannot execute test binaries on FerOS yet

## 5. Compile-time gates (not supported yet)

`build_program` rejects, with a clear error, programs whose
IR uses:

- `std::net` (`ferra_net_*`) — FerOS sockets exist
  (`SYS_SOCKET` …) but with a different ABI; a later stage
- `std::process` beyond `run_capture` — already Linux-only
  on every target
- thread spawn (`ferra_thread_spawn`), which also covers
  `async fn` futures (thread-backed) — FerOS has
  `SYS_SPAWN` for a bare entry point in the same address
  space, but no clone-with-stack/arg ABI yet
Everything else that reaches an unmapped Linux syscall
number at runtime gets `-ENOSYS` from the trampoline, never
a raw Linux syscall instruction: the emitter never emits
the `syscall` opcode on this target (the byte pair `0F 05`
can still occur inside immediates). User `asm!` blocks are
the programmer's own responsibility, as on every target.

## 6. CLI behaviour

- `ferra build prog.fer --target feros-x86_64 [--output x]`
  and project mode (`ferra build --target feros-x86_64`)
  emit the ELF; the output name is bare (no extension),
  like Linux/macOS.
- `ferra run --target feros-x86_64` is an error (exit 2):
  build it and run it on FerOS.
- `ferra test --target feros-x86_64` is an error, like
  every non-Linux target.
- `--emit-asm --target feros-x86_64` is an error (direct
  emitter only, §7).
- `--feros-heap <MiB>` (or `--feros-heap=<MiB>`, 1..56)
  sets the PT_NOTE heap request; without the FerOS target
  it is an error. Both compilers accept it.
- `--boot` / `--linker-script` remain freestanding-only
  errors.

## 7. Not done yet

- The `--emit-asm` emitter (`src/codegen.rs`) does not
  know the target.
- `std::net`, threads/async (§5); `run_capture` is a stub.
- A manifest key (like `freestanding = true`) — use
  `--target` explicitly.
- The compiler cannot compile *itself* on FerOS: checking
  `ferra-src-clean/main.fer` peaks at ~913 MiB RSS on the
  host, far above the 56 MiB heap cap. On-device
  compilation is for ordinary single-file programs.

## 8. Gate

Compile on the Linux host and run on FerOS under QEMU
(FerOS repo, `tests/qemu/feros-target.sh`): hello
(`println!`), fib(10) = 55, and a program that reads a file
named by `args[1]` and prints it — plus an args echo.
Serial-log evidence is kept in the FerOS repo under
`build/screenshots/stage1-*`.

## 9. Stage 3: the compiler on FerOS

The Ferra-written compiler knows `--target feros-x86_64`
and `--feros-heap`: `driver.fer` target plumbing, an
explicit `feros` flag threaded through
`codegen_codegen.fer`/`codegen_runtime.fer` (syscall sites
emit `call ferra_feros_syscall` instead of the `syscall`
opcode), the trampoline and the `read_dir`/`run_capture`
branches in `codegen_runtime.fer`, and
`elf_write_feros` in `codegen_elf.fer` — mirroring the
Rust emitter. The Rust compiler gained the same
`read_dir`/`current_dir`/`run_capture` support and the
`--feros-heap` flag, so both compilers accept the same
programs for this target. Bootstrap stays byte-identical:
stage2 == stage3 on Linux after the port.

`/bin/ferra` for FerOS is built by stage-1 of the
Ferra-written compiler with `--feros-heap 48` and shipped
in a 53,280-sector FerFS image (Stage 2). The gate
(FerOS repo, `tests/qemu/stage3-compiler.sh`) boots the
minimal edition, runs `ferra --version`, compiles
`tests/feros-target/stage3.fer` (fib + file IO +
`read_dir`/`current_dir`) on-device, runs the output, and
as a stretch compiles `examples/wordfreq.fer` on-device
and runs it. Serial evidence:
FerOS `build/screenshots/stage3-serial.log`; measured
numbers are recorded in FerOS `docs/SELFBUILD.md`.

## 10. Stage 4: rebuilding a real FerOS package on FerOS

Stage 4 (approved by Dat 2026-12-14) rebuilds a shipped
FerOS user package from its source on FerOS itself. The
package is `/bin/top` (`user/top/top.fer` in the FerOS
repo, the generated single file = `tools/prelude.fer` +
`src/top.body.fer`, exactly what the host build compiles).
Three compiler gaps blocked it; all are fixed in both
compilers where they apply:

- The FerOS prelude issues every syscall as
  `asm!("int 128...")` (there is no stdlib equivalent for
  e.g. `SYS_STATS`), and the direct emitter rejected
  `int`. `int imm8` (CD ib) is now in the `asm!` whitelist
  (docs/design/V3.1.md §5.5); out-of-range or register
  operands are errors. `top.fer` then compiles unchanged.
- The prelude defines `read_line`, and the Ferra-written
  compiler injected the std::io buffered prelude into any
  program whose interned strings contained that name —
  every FerOS user program — then faulted typechecking
  the injected `__ferra_buf_read_bytes` on FerOS
  (rip = heap-end page, exit 142). The Rust trigger is
  AST-based (a `BufReader`/`BufWriter` type or literal, a
  rewritten `__ferra_buf_*`/`__ferra_io_read_all`
  identifier, or a `.read_line()`/`.read_bytes()`/
  `.write_line()`/`.flush()` method call); the
  Ferra-written trigger now scans the AST arena the same
  way, so `top.fer` checks as 127 items in both compilers
  (was 143 in the Ferra-written one) and a genuine
  buffered-io program still gets the prelude (18 items
  for a minimal `buf_reader_stdin` + `.read_line()`
  program, both compilers; that program also checks and
  builds on FerOS).
- Building `top.fer` on-device then died with a spurious
  "out of memory" in runtime emission, at any heap size
  up to the 56 MiB cap, while host cumulative `mmap` for
  the same build is 22.7 MB. Root cause: codegen
  recursion overflowed the 256 KiB FerOS program stack;
  the stack sits directly above the image, so the
  overflow silently corrupted the allocator state in the
  writable `.rodata` tail instead of faulting. The stack
  reservation is now 2 MiB in both compilers (§2; still
  no guard page). The driver also no longer runs the
  Linux emitter before overwriting its result for
  freestanding/FerOS targets.

The gate (FerOS repo, `tests/qemu/stage4-rebuild.sh`)
ships `top.fer` in the large-volume image, compiles it
on FerOS with `/bin/ferra`, installs the output as
`/bin/top`, verifies `top --once` behaviour before and
after, and then has `mkimage` (raised to the Stage 2
FerFS limits) assemble a 20,000-sector image embedding
the 5.8 MB compiler as a package; that self-built image
boots with the rebuilt `top` inside. Measured numbers
are recorded in FerOS `docs/SELFBUILD.md`. The compiler
still cannot compile itself or the kernel on FerOS; the
blockers with numbers are assessed there too.
