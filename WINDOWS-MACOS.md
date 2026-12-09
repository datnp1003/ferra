# Ferra on Windows and macOS — design

> Status: design written 2026-12-09, before any implementation.
> Scope: one platform first — **Windows x86-64 (PE32+)** — then macOS
> (Mach-O) as a follow-up using the same shape. The Ferra language
> itself does not change: same syntax, same type system, same stdlib
> surface. What changes is the backend: the object format, the
> runtime's OS interface, and the calling convention at the OS
> boundary. The internal Ferra-to-Ferra ABI stays System V throughout
> on every target (see §3).
>
> How to read this file: §1 is the platform choice and why; §2–§4
> are the contract (target flag, file format, runtime mapping — the
> implementer must not redesign these silently); §5 is the runtime
> design (helpers, layouts, both emitters); §6 is what is explicitly
> NOT in this step; §7 is the acceptance test plan; §8 is the
> implementation order; §9 lists the open questions.

## 1. Platform choice: Windows first, macOS second

### 1.1 Decision: PE/Windows x86-64 first

Windows is the first non-Linux target. macOS follows with the same
structure (a second object writer + a second set of runtime helpers),
and §2.5 sketches how.

Reasons, in order:

1. **The PE format is fully documented and loader-simple.** A PE32+
   executable needs a DOS header, a COFF header, an optional header,
   section headers, and an import directory. The Windows loader does
   all the work: it maps sections, resolves the import address table
   (IAT) from `kernel32.dll` / `shell32.dll`, and jumps to the entry
   point. No codesigning, no entitlements, no notarisation is needed
   to run a local console executable.
2. **The Windows API surface maps 1:1 onto the Linux syscalls Ferra
   uses.** Every Linux primitive in the current runtime has a direct
   `kernel32.dll` equivalent with the same semantics (see §4):
   `mmap` → `VirtualAlloc`, `write` → `WriteFile`,
   `clone` → `CreateThread`, `futex` → `WaitOnAddress`,
   `exit_group` → `ExitProcess`. There is no new concept to invent.
3. **Verification is possible on this machine.** Wine (and the MinGW
   cross toolchain, for header inspection) can be installed on the
   Linux build host, so a Windows binary can be executed and its
   output checked without a Windows machine. macOS has no equivalent:
   there is no usable macOS emulator on Linux, and a Mach-O binary
   cannot be executed here at all — its verification would be
   structural only.
4. **Windows is the larger user base** for a console developer tool
   aimed at Dat's audience (Windows-first .NET developers).

### 1.2 What "Windows support" means in this step

- `ferra build file.fer --target windows-x86_64` cross-compiles from
  Linux and writes a real PE32+ console `.exe` (no `as`/`ld`, no
  MinGW, no linker — the compiler writes the PE file itself, exactly
  as it writes the ELF file today).
- The `.exe` runs on Windows 10/11 x86-64 (and under Wine 8+), and
  prints, reads files, takes arguments, allocates heap values,
  spawns threads, uses `Mutex` and channels — the same programs
  (`fib`, `wc`, threads, channels) with the same outputs.
- Linux x86-64 stays the primary target and must keep working
  throughout: `cargo test` green, all previous gates unchanged.

## 2. Targets and CLI

### 2.1 The `--target` flag

```console
ferra build file.fer [--target <name>] [--output <path>]
ferra run   file.fer [--target <name>] [-- <args...>]
ferra check file.fer [--target <name>]
```

| Target string | Meaning |
|---|---|
| `linux-x86_64` (default) | Current behaviour: direct ELF64, System V. |
| `windows-x86_64` | PE32+ console executable, Windows API runtime. |

- An unknown `--target` value is an error naming the valid targets
  (`error: unknown target 'foo' (valid targets: linux-x86_64, windows-x86_64)`).
- `--target` and `--emit-asm` do not combine: `--emit-asm` emits GNU
  `as` syntax for Linux only, so `ferra build --emit-asm --target
  windows-x86_64` is an error (`error: --emit-asm is only supported
  for the linux-x86_64 target`). The Windows port is direct-emitter
  only, like the Linux v0.2 path.
- `ferra run --target windows-x86_64` on a Linux host cannot execute
  the `.exe`: it is an error telling the user to run the file on
  Windows or under Wine (`error: cannot run a windows-x86_64 binary
  on this host; build it and run it on Windows or under Wine`).
  `ferra build` is the way to produce the file.
- The default output name for a Windows build is the source stem
  with `.exe` appended (`tests/fib.fer` → `tests/fib.exe`); an
  explicit `--output` is used as given.
- `ferra check --target windows-x86_64` runs the same parse +
  typecheck + borrowcheck as Linux (the target does not change the
  language), and additionally runs the IR lowering to catch
  target-independent codegen errors. It does not emit a binary.

### 2.2 No target-dependent language changes

The Ferra language, type checker, borrow checker and IR are
identical on both targets. There is no `#[cfg(windows)]`, no
target-conditional stdlib, no Windows-only syntax. A program that
compiles for Linux compiles for Windows, and vice versa. Any
behaviour difference is a bug, except where §4 documents one
(argv encoding, file paths, `set_executable`, panic exit path —
all runtime-level, none language-level).

### 2.3 Versioning

This step does **not** bump the Ferra version: it is a backend
addition to v1.3, not a language version. `Cargo.toml` stays at
1.3.0; SPEC.md gains a §9 note (see §8 step 6). A version bump
happens with the next language change, per `.agents/AGENTS.md` §6.

### 2.4 Host compiler requirements

The Rust compiler cross-compiles: it runs on Linux x86-64 and
emits PE files. No Windows SDK, no MinGW, no Wine is needed to
*build*. Wine is needed only to *execute* the result on the build
host (see §7.3).

### 2.5 How macOS follows

macOS is the same shape a second time, and this design keeps its
cost visible rather than paying it now:

- **Format:** Mach-O 64-bit, `MH_EXECUTE`, `LC_MAIN` (entry point)
  instead of `_start`/`mainCRTStartup`, `__TEXT,__text` +
  `__DATA,__data` segments, `LC_DYLD_INFO_ONLY` with lazy/non-lazy
  symbol pointers for `libSystem.dylib` (`_malloc`, `_free`,
  `_write`, `_read`, `_open`, `_close`, `_pthread_create`,
  `_pthread_join`, `_exit`, `_getenv` / `__NSGetArgv` for argv).
  macOS has no stable syscall numbers (they are not a public ABI),
  so the macOS runtime must call libSystem functions — the
  equivalent of the Windows import table, but with dyld stubs
  instead of an IAT.
- **Calling convention:** macOS uses the System V ABI like Linux
  (arguments in `rdi, rsi, rdx, rcx, r8, r9`), so the internal ABI
  stays identical *and* the OS boundary needs no register shuffling
  — only the function names change (`_malloc` vs `malloc`). This
  makes macOS strictly easier than Windows at the boundary, and
  harder only in the object format (Mach-O load commands, dyld info,
  code signature slot for `LC_CODE_SIGNATURE` — ad-hoc signing is
  required to run on Apple Silicon; on Intel macOS an unsigned
  binary runs, on arm64 it does not, and Ferra is x86-64 only in
  this step, so macOS support means Intel macOS first).
- **Runtime differences:** threads via `pthread_create` (not
  `clone`); waiting via `pthread_join` / condition variables or a
  `__ulock_wait`/`__ulock_wake` futex equivalent (private API —
  prefer `pthread_cond_t`); heap via `malloc`/`free` (the macOS
  `mmap` path could stay, but `malloc` is simpler and matches the
  `--emit-asm` precedent); argv via `__NSGetArgv` (libSystem) or
  the `LC_MAIN` stack layout (`_main(argc, argv, envp, ...)` —
  `LC_MAIN` passes argc/argv on the stack like a Unix entry point).
- **Verification problem (the real blocker):** a Mach-O binary
  cannot be executed on the Linux build host. Verification would
  need a macOS machine (or a macOS VM) — structural checks
  (`otool -l`, `file`, load-command parsing) only. That is why
  macOS is second: the Windows step first proves the *pattern*
  (second object writer + second runtime, one flag, one test shape),
  and the macOS step then reuses it where the only new risk is the
  format itself.
- **Not in this step:** no Mach-O writer, no macOS runtime, no
  `--target macos-x86_64` flag (passing it is the unknown-target
  error in §2.1).

## 3. Code generation: what changes and what does not

### 3.1 The internal ABI does not change

Ferra functions keep the System V calling convention on every
target: arguments in `rdi, rsi, rdx, rcx, r8, r9`, the rest on the
stack; return value in `rax`; callee-saved registers are the
caller's problem exactly as today. The runtime helpers keep their
System V signatures (`ferra_alloc(size in %rdi) -> %rax`, ...).
Only the calls **out to the OS** use the Windows x64 calling
convention (arguments in `rcx, rdx, r8, r9`, 32 bytes of shadow
space, 16-byte stack alignment before the call).

This is the key simplification of the whole port: ~90% of `elf.rs`
— the instruction encoder, `emit_fn`, `emit_instr`, `emit_bin`,
string/hashmap/enum helpers — is OS-independent and is reused
unchanged. Only three things are target-dependent:

1. The **entry point** (`_start` vs the PE entry point).
2. The **runtime helpers that touch the OS** (alloc, write, file
   IO, threads, futex, exit, args).
3. The **object writer** (`write_elf` vs `write_pe`).

### 3.2 Calling Windows APIs from a System V helper

A runtime helper that calls a Windows API must switch conventions
at the boundary. The rule, implemented once as a shared sequence
in the emitter:

```
; Args are already in rcx, rdx, r8, r9 (Win64 order).
; rsp parity at this point is UNKNOWN (the helper may have pushed
; any number of registers), so the sequence normalises it:
push rbp
mov rbp, rsp
and rsp, -16        ; force 16-byte alignment
sub rsp, 48         ; 32 bytes shadow space + 16 bytes guard, so the
                    ; shadow space never overlaps saved registers
                    ; or rbp-frame locals above rbp
call qword ptr [rip + IAT(slot)]   ; FF 15 <rel32>
mov rsp, rbp
pop rbp
; rax holds the API return value; all other registers preserved
; except the Win64 caller-saved ones (rax, rcx, rdx, r8-r11).
```

Why 48 and not 32: after `and rsp,-16`, `rsp` can sit up to 15
bytes below `rbp`; the 32-byte shadow space starts at `rsp`, so
with only `sub rsp,32` it could extend up to 17 bytes *above*
`rbp` — into the saved registers / frame locals. Reserving 48
keeps the shadow space entirely below `rbp - 16`. This sequence
is emitted by one emitter method (`win_call`), never hand-written
per site, so no call site can get the alignment wrong.

Import calls are `call [rip+disp32]` (`FF 15`) through the IAT,
resolved by a new fixup kind (`Target::Import(name)`) that points
at the IAT slot's virtual address — the same rel32 arithmetic as
every other fixup.

### 3.3 The PE writer

`write_pe(code, rodata, imports)` builds a complete PE32+ file
from the same `.text` + `.rodata` buffers the ELF writer consumes:

| Piece | Value |
|---|---|
| DOS header | `MZ`, `e_lfanew = 0x80` (PE header offset) |
| DOS stub | Minimal stub (zeros + the standard "cannot be run in DOS mode" message) |
| PE signature | `PE\0\0` |
| COFF header | Machine `0x8664` (x86-64), 3 sections, Characteristics `0x0022` (executable, large-address-aware) |
| Optional header | PE32+ (`0x20B`), entry point = RVA of the PE entry point, ImageBase `0x140000000`, SectionAlignment `0x1000`, FileAlignment `0x200`, Subsystem `3` (console), DllCharacteristics `0x8160` (NX + ASLR + ...), 16 data directories, entry [1] = the import directory |
| Sections | `.text` (code, `R-X`), `.rdata` (rodata + writable quads, `R-W` — writable because the `ferra_argc`/`ferra_argv`/arena quads live at its tail, exactly as the single R+W+X ELF segment does today), `.idata` (import directory, ILT, IAT, hint/name entries, DLL names, `R`) |
| Imports | `kernel32.dll` + `shell32.dll` only (see §4.1) |

The writable quads stay in `.rdata` (marked writable) rather than
gaining a fourth section: it keeps the emitter's single `data`
symbol map unchanged, and mirrors the ELF layout where the same
quads already live in a writable segment.

The import list is fixed (a constant in the emitter), and every
import is emitted whether or not a given program uses it — unused
IAT entries are resolved by the loader and cost nothing. The
fixed list is §4.1.

## 4. Runtime mapping: Linux syscall → Windows API

### 4.1 Imported functions

All from `kernel32.dll`, except `CommandLineToArgvW` from
`shell32.dll`:

| Linux primitive (today) | Windows replacement | Notes |
|---|---|---|
| `mmap` (anon, RW) | `VirtualAlloc(NULL, size, MEM_COMMIT\|MEM_RESERVE, PAGE_READWRITE)` | Page-rounded already; returns NULL (not a negative errno) on failure → null check, not a sign check |
| `munmap` | `VirtualFree(base, 0, MEM_RELEASE)` | `MEM_RELEASE` frees the whole region; size must be 0 |
| `write(fd, buf, len)` | `GetStdHandle(STD_OUTPUT_HANDLE/-11 or STD_ERROR_HANDLE/-12)` + `WriteFile(handle, buf, len, &written, NULL)` | `WriteFile`'s `lpNumberOfBytesWritten` needs a writable scratch dword (a stack slot); partial writes are ignored, as today |
| `open` / `read` / `close` | `CreateFileA(path, GENERIC_READ/WRITE, 0, NULL, OPEN_EXISTING/CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL)` + `ReadFile` / `WriteFile` + `CloseHandle` | `CreateFileA` returns `INVALID_HANDLE_VALUE` (-1) on failure; `ReadFile` returning 0 bytes = EOF |
| `chmod(path, 0755)` | — (no-op) | Windows has no executable bit; `set_executable` returns `Ok(())` unconditionally |
| `clone` (+ 8 MiB stack) | `CreateThread(NULL, 0, trampoline, param_block, 0, NULL)` | Windows manages the thread stack (default 1 MiB, grows on demand); the param block is one `ferra_alloc` holding `[fn_ptr][arg][handle]`, freed by the trampoline |
| spinlock (`lock xchg`) | `AcquireSRWLockExclusive` / `ReleaseSRWLockExclusive` | The lock word IS an SRWLOCK (8 bytes, zero-initialised — the same layout as the spinlock word), so a contended mutex blocks in the OS instead of spinning. The channel boxes share this lock because `SleepConditionVariableSRW` needs an SRWLOCK |
| `futex(FUTEX_WAIT)` | `SleepConditionVariableSRW(cond, lock, INFINITE, 0)` | The caller MUST hold the SRWLOCK when calling it — it releases the lock atomically, waits, and re-acquires it on wake. The channel code therefore holds the box lock across the wait on Windows (and resumes at a `cs_check` / `cr_check` label, not the loop head, which would re-lock). The caller loops and re-checks under the lock, exactly as with `EAGAIN` |
| `futex(FUTEX_WAKE, 1)` | `WakeConditionVariable(cond)` | |
| `futex(FUTEX_WAKE, INT_MAX)` | `WakeAllConditionVariable(cond)` | Used on receiver drop: several senders may be blocked, and no further `recv` will ever wake them |
| `exit_group(code)` | `ExitProcess(code)` | Ends the whole process including all threads, same policy as `exit_group` |
| `exit(code)` (thread) | `ExitThread(0)` | Ends just the calling thread |
| argv from the initial stack | `GetCommandLineW()` + `CommandLineToArgvW(cmdline, &argc)` + `WideCharToMultiByte(CP_UTF8, ...)` per argument | Parses exactly per MSVC rules (quotes, backslashes); UTF-16 → UTF-8 so `std::env::args()` returns UTF-8 strings. The `argvW` array is freed with `LocalFree` |

`SleepConditionVariableSRW` / `WakeConditionVariable` /
`WakeAllConditionVariable` and the SRWLOCK functions need
Windows Vista+ — below the Windows 10/11 target. They were
chosen over `WaitOnAddress` / `WakeByAddressSingle` /
`WakeByAddressAll` (the first design) because Wine 9.0 does not
implement the `WaitOnAddress` family at all, while condition
variables work on real Windows and under Wine. No other DLL is
imported.

### 4.2 What stays identical

- **Heap layouts:** every box layout is unchanged — the arena /
  freelist allocator (`ferra_alloc` / `ferra_free` /
  `ferra_realloc`), String / Vec / Box / HashMap / Option / Result
  boxes, mutex boxes `[lock][value]`, thread handle boxes
  `[done][handle][result]`, channel boxes (72-byte header + ring).
  Only the page-mapping primitive underneath changes.
- **Locks:** `ferra_mutex_lock` / `ferra_mutex_unlock` are an
  SRWLOCK on Windows (`AcquireSRWLockExclusive` /
  `ReleaseSRWLockExclusive`) and the `lock xchg` + `pause` spin
  on Linux. The lock word is 8 bytes, zero-initialised, on both
  targets — the same box layout, a blocking lock on Windows
  instead of a spinning one. The channel boxes share this lock
  because `SleepConditionVariableSRW` needs an SRWLOCK.
- **Thread model:** spawn moves one owned argument, join consumes
  the handle and returns the value, dropping a handle detaches,
  a panic in any thread ends the whole process (exit 101 via
  `ExitProcess`), `main` returning ends the whole process. The
  handle box keeps its layout; offset 8 holds the Windows thread
  `HANDLE` (closed by `join`) instead of the Linux stack pointer.
- **Channel model:** one heap box, same check orders (close
  before enqueue, drain before close-check), same wake counts,
  same documented leak of queued values on abandon (V1.3.md
  §5.4). The wait primitive differs: Linux waits on the two
  generation counters with `futex`; Windows waits on the two
  CONDITION_VARIABLEs that live at the same offsets (56/64) —
  the sequence counters are Linux-only and are not incremented
  on Windows (writing a counter into a CV would corrupt it).
  The Windows wait holds the box lock across the sleep (see
  §4.1); the Linux wait releases it first.
- **Panic policy:** message to stderr + exit 101, process-wide.
- **Exit codes:** `main() -> i32` becomes the process exit code;
  `main() -> ()` exits 0.

### 4.3 Documented behaviour differences (Windows vs Linux)

1. **argv encoding:** arguments are converted from UTF-16 with
   `WideCharToMultiByte(CP_UTF8)`, so non-ASCII arguments arrive
   as UTF-8. On Linux they arrive as raw bytes. A program passing
   invalid UTF-8 on the command line behaves differently — this is
   inherent to the Windows command-line model, not a Ferra bug.
2. **File paths:** Windows paths (`C:\...`, `\` separators) are
   accepted as-is; Ferra programs using `/` separators work on
   both. There is no path translation: a Linux path in a Ferra
   program will not find the file on Windows, and vice versa.
3. **`std::fs::set_executable` is a no-op returning `Ok(())`.**
   Windows executables need no permission bit.
4. **Thread stack:** the Linux 8 MiB fixed stack becomes the
   Windows default (1 MiB, grows on demand). A program that
   recursed 7 MiB deep on Linux will stack-overflow on Windows.
   Deep recursion is a known Ferra limitation on every target;
   the Windows default is the honest platform behaviour.
5. **Console output:** `WriteFile` to a console handle writes
   bytes as-is (no UTF-8 → UTF-16 translation). Non-ASCII output
   displays according to the console code page, as with any native
   Windows console program. `println!` output is byte-identical
   when redirected to a file or pipe.
6. **Signals:** there is no Unix signal model; `ferra run`'s
   SIGPIPE handling does not apply to the `.exe` itself.

### 4.4 What the PE entry point does

The PE entry point (the analogue of `_start`) is a small
hand-written sequence, not a Ferra function:

```
; rsp is 16-byte aligned at process entry (Windows guarantee).
call ferra_init_args     ; GetCommandLineW + CommandLineToArgvW +
                         ; WideCharToMultiByte per arg; stores the
                         ; argc count and the argv pointer array into
                         ; the ferra_argc / ferra_argv quads
call main                ; System V call, as on Linux
mov rcx, rax             ; exit code -> Win64 arg 1
call ExitProcess (via the win_call sequence)
; never returns
```

`ferra_init_args` allocates the argv pointer array with
`ferra_alloc` (so it lives as long as the process) and each
argument string with `ferra_alloc` too (a Ferra `String`-style
allocation is not needed here — the entries are plain
NUL-terminated UTF-8 buffers, which is exactly what
`ferra_args` expects: it calls `ferra_string_from_cstr` on each
one, like the Linux path does with the kernel's argv array).
`CommandLineToArgvW`'s own array is freed with `LocalFree`
after conversion.

## 5. Runtime design

No libc, no MinGW import library, no linker — the same constraint
as the Linux backend. All OS interaction is the import table in
§4.1. The helpers below are named `ferra_*` and exist in the
direct emitter (`elf.rs`, extended with the target switch); the
`--emit-asm` emitter (`codegen.rs`) is Linux-only and unchanged
(see §2.1).

### 5.1 Emitter changes (the shape)

- `Emitter` gains a `target: Target` field (`Linux` | `Windows`)
  and the entry points `elf::emit(prog)` (Linux, unchanged
  behaviour) and `elf::emit_windows(prog)` (Windows).
- A new fixup kind, `Target::Import(name)`, resolves to the IAT
  slot's virtual address. One emitter method, `win_call(name)`,
  emits the §3.2 sequence + `call [IAT]`.
- The `finish()` step branches: Linux resolves fixups against
  `BASE + TEXT_OFF` and calls `write_elf`; Windows resolves them
  against `ImageBase + section RVA` and calls `write_pe`.
- Target-dependent runtime helpers branch on `self.target` at the
  syscall site only — the surrounding logic (arena, freelist,
  ring arithmetic, check orders) is shared. Where the branch would
  obscure the shared logic, the OS primitive is factored into a
  tiny internal helper with one implementation per target:
  - `ferra_futex_wait(box, offset, expected)` — Linux: `futex`
    WAIT on `box + offset`; Windows:
    `SleepConditionVariableSRW` on the CONDITION_VARIABLE at
    `box + offset` with the box's SRWLOCK (the `expected` value
    is ignored on Windows — the caller loops and re-checks).
    Used by thread join (Linux only — Windows join waits on the
    thread handle instead), channel send/recv.
  - `ferra_futex_wake(box, offset, count)` — Linux: `futex`
    WAKE on `box + offset`; Windows: `WakeConditionVariable`
    (count == 1) / `WakeAllConditionVariable` (otherwise). Used
    by channel send/recv/drops and thread spawn (Linux only).
  - `ferra_write_fd(fd, buf, len)` — Linux: `write` syscall;
    Windows: `GetStdHandle` + `WriteFile`. Used by the three
    `ferra_write_*` helpers and `emit_panic`.
  - `ferra_exit(code)` — Linux: `exit_group`; Windows:
    `ExitProcess`. Used by `emit_panic` and the entry point.
  Factoring these four keeps the channel/thread code — the code
  most likely to regress — identical on both targets except for
  the four one-line helpers. Two exceptions, both found by
  failures under load (2026-12-09):
  - The child half of `ferra_thread_spawn` on Linux keeps an
    **inline** futex wake instead of calling `ferra_futex_wake`
    — after the child stores `done = 1`, the joiner may free the
    child's 8 MiB stack at any moment, and a `call` would push a
    return address onto the freed stack (SIGSEGV at stack_top -
    8). The inline sequence touches no stack. The Windows
    trampoline has no such hazard (its stack is OS-managed, never
    freed by the joiner).
  - The channel send/recv waits hold the box lock on Windows and
    resume at `cs_check` / `cr_check` (see §4.1) — a CV wait
    called unlocked loses the wakeup and hangs (observed: the
    Wine channel tests timed out until the lock was held).
- Two emitter rules the Windows bugs established (see the
  `win_prologue` / `zext_eax` comments in `elf.rs`): a
  frame-relative value a Win64 call needs must be loaded into a
  register BEFORE `win_prologue` (the prologue re-points `%rbp`,
  so a load after it reads the wrong slot — the empty-argv bug);
  and a DWORD the OS writes (a ReadFile/WriteFile byte count)
  must be zero-extended after loading (the upper 32 bits of the
  stack slot are stale garbage — the `wc` read bug).
- File IO (`ferra_read_to_string`, `ferra_write_to_string`,
  `ferra_write_bytes`, `ferra_set_executable`) gets a Windows
  implementation per helper: same frame layout and same
  `Result<_, String>` box, with `CreateFileA` / `ReadFile` /
  `WriteFile` / `CloseHandle` in place of the `open` / `read` /
  `write` / `close` syscalls, and the same error strings
  (`"cannot open file"`, `"cannot read file"`,
  `"cannot write file"`, `"cannot set executable"`).
- Threads (`ferra_thread_spawn`, `ferra_thread_join`): Windows
  spawn allocates the same handle box, then `CreateThread` with a
  new `ferra_thread_trampoline` (a Win64 function: `rcx` = param
  block; it frees the block, calls the Ferra function with the
  argument in `rdi`, stores the result, sets `done = 1`, and
  `ExitThread`s). Windows join `WaitForSingleObject`s the thread
  handle (no futex wait), reads the result, `CloseHandle`s, frees
  the box. The Linux spawn/join code is unchanged.

### 5.2 PE layout — addresses

- ImageBase `0x140000000`, SectionAlignment `0x1000`,
  FileAlignment `0x200`.
- `.text` at RVA `0x1000` (code, entry point = RVA of the PE entry
  point, the first bytes of `.text`).
- `.rdata` at the next page boundary after `.text` (rodata strings
  + length prefixes + the writable quads).
- `.idata` at the next page boundary after `.rdata` (import
  directory, ILT, IAT, hint/name entries, DLL names).
- `SizeOfImage` is the end of `.idata` rounded up to
  SectionAlignment; `SizeOfHeaders` is the headers rounded up to
  FileAlignment. The PE checksum is 0 (optional for executables).

## 6. What is NOT in this step

- **No macOS support.** No Mach-O writer, no macOS runtime, no
  `--target macos-x86_64` (see §2.5 for how it follows).
- **No Windows arm64.** x86-64 only; the PE machine type is
  `0x8664`.
- **No GUI / subsystem:windows.** Console subsystem only
  (Subsystem `3`); a Ferra program has no window, no message loop.
- **No DLL output.** Executables only; no `ferra build --lib`.
- **No Windows-specific stdlib.** No registry, no COM, no Win32
  API bindings in Ferra source. File paths are the only
  platform-visible difference (§4.3).
- **No `--emit-asm` for Windows** (§2.1).
- **No `ferra run` for Windows binaries on a Linux host** (§2.1).
- **No changes to the Ferra-written compiler** (`ferra-src-clean/`):
  it keeps emitting Linux ELF only. Porting the self-hosted compiler
  to emit PE is a separate step (it needs the PE writer in Ferra,
  plus the target flag plumbed through the Ferra driver).
- **No installer, no signing.** The `.exe` is unsigned; Windows
  SmartScreen will warn on download, as with any unsigned binary.
  Signing is Dat's manual step, outside this design.
- **No change to the Linux gates.** Every existing gate must stay
  green; a Windows regression must never be fixed by weakening a
  Linux test.

## 7. Test plan

New tests in `src/main.rs`, following the existing
`build_and_run_fixture` pattern, plus structural PE checks
written in Rust (no external tools needed for those).

### 7.1 Structural tests (always run, no Wine needed)

For each of `tests/fib.fer`, `tests/hello.fer` (or the existing
hello fixture) and `tests/wc.fer`, built with
`--target windows-x86_64` into a fresh temp dir:

- The output file exists, starts with `MZ`, has a `PE\0\0`
  signature at `e_lfanew`, COFF machine `0x8664`, 3 sections,
  Subsystem `3` (console), entry point inside `.text`.
- The import directory names `kernel32.dll` and `shell32.dll`,
  and the IAT contains every function in §4.1 (checked by name).
- The file is non-trivially sized (code + rodata present) and the
  `.text` section contains the entry-point bytes.
- A disassembly spot-check (`objdump -d` on the built `.exe`,
  manual, not a test) confirms the `win_call` sequence and the
  `CreateThread` / `WaitOnAddress` call sites.

### 7.2 Execution tests (run under Wine when available)

If `wine` (or `wine64`) is present on the build host, the same
three binaries are executed under it and their outputs compared
exactly:

- `fib` → `55\n` (stdout `55`, exit 0).
- `hello` → the fixture's expected output.
- `wc` with a fixture input file → `4 13 75` (the same gate as
  Linux, proving argv + file reading work on the Windows path).
- Threads (`tests/threads_spawn.fer` → `5050`, mutex → `4000`)
  and channels (mpsc `1000`, pipeline `110`) under Wine —
  verified 2026-12-09 on Wine 9.0 (Ubuntu
  `9.0~repack-4build3`): all four pass, so they are gates, not
  stretch goals. (An earlier `WaitOnAddress` design failed
  here — Wine 9.0 does not implement that family — and an
  unlocked CV wait hung; see §4.1/§5.1.)

If Wine is **not** available on the build host, execution is NOT
verified on this machine: the structural tests in §7.1 are the
gate, and the design doc + commit message must say so plainly.
Execution on real Windows is then Dat's manual verification step.
Nothing in this step may claim a Windows execution that did not
happen.

### 7.3 Regression gates (Linux, unchanged)

After every phase: `cargo test` green (220 tests),
`fib` = 55, `wc` = 4 13 75, traits
`21, (3, 4), 42, (6, 8), 42, (2, 4), HELLO, 2, 10`,
threads_spawn = 5050, threads_mutex = 4000, channels mpsc 1000,
pipeline = 110. Bootstrap is **not** re-run in this step (the
Ferra-written compiler is untouched — see §6); the Rust compiler's
own tests are the gate.

## 8. Implementation order

1. **Design doc** (this file) + `--target` flag plumbing in
   `main.rs` (parse, validate, reject `--emit-asm` + Windows and
   `run` + Windows on a Linux host, `.exe` default output).
   No codegen change yet; Linux behaviour unchanged.
2. **PE writer** (`write_pe`) + `Target::Import` fixups +
   `win_call` sequence, wired behind `elf::emit_windows`.
   First milestone: a `fib` build that `file` / `objdump -p`
   recognises as a valid PE32+ with the right imports — even
   before the runtime helpers are ported (the entry point may
   only exit at this stage).
3. **OS primitives**: `ferra_futex_wait` / `ferra_futex_wake` /
   `ferra_write_fd` / `ferra_exit` (both targets, via the
   factoring in §5.1), then the allocator's page mapping
   (`VirtualAlloc` / `VirtualFree`), then `ferra_init_args`
   and the PE entry point. Milestone: `hello` prints under Wine.
4. **File IO**: `ferra_read_to_string` / `ferra_write_to_string` /
   `ferra_write_bytes` / `ferra_set_executable` (Windows).
   Milestone: `wc` = 4 13 75 under Wine.
5. **Threads + channels**: `ferra_thread_spawn` /
   `ferra_thread_join` (+ trampoline) on Windows; channel
   helpers need no change beyond the factored futex helpers.
   Milestone: threads_spawn = 5050, mutex = 4000, mpsc = 1000,
   pipeline = 110 under Wine.
6. **Docs + commit**: SPEC.md §9 (new target, Linux stays
   primary), `.agents/plan.md`, `docs/INDEX.md` (this file).
   Commit locally with a clear message; report the measured
   numbers. Do NOT push.

If step 5 turns out too large for a single pass, land steps 1–4
(a verified PE emitter + static hello/fib/wc) and document threads
/ channels as remaining — do NOT fake completion.

## 9. Open questions (resolve in priority order)

1. **Wine availability on the build host.** If Wine cannot be
   installed, §7.2 cannot run here and execution verification
   falls to Dat on real Windows. Check first; do not assume.
2. **Does `objdump` on this host parse PE32+?** GNU binutils
   reads PE files natively (`objdump -p` / `-d`), so header
   inspection needs no new tool. Confirm on the first build.
3. **`WaitOnAddress` vs condition variables — resolved.**
   The first design used `WaitOnAddress` / `WakeByAddress*`,
   but Wine 9.0 does not implement them, so the wait primitive
   became SRWLOCK + CONDITION_VARIABLE (§4.1/§4.2). The wait
   sites loop and re-check under the lock, so a spurious wakeup
   is safe on either primitive.
4. **Thread stack size.** Windows default is 1 MiB vs Linux
   8 MiB (§4.3.4). If a Ferra test recurses deeply enough to
   overflow 1 MiB, pass an explicit stack size to `CreateThread`
   (e.g. 8 MiB, matching Linux) instead of 0. Decide when the
   thread tests run under Wine.
5. **Console code page for non-ASCII output.** `WriteFile`
   writes raw bytes; a Windows console in code page 437/1252
   shows UTF-8 bytes as mojibake. A future step could call
   `SetConsoleOutputCP(CP_UTF8)` at startup. Out of scope here;
   document it (§4.3.5).
6. **`ferra_init_args` failure modes.** If `CommandLineToArgvW`
   fails (it allocates — OOM only), fall back to argc = 1 with
   argv[0] = the program name from `GetCommandLineA`? Or panic
   OOM? Decide during implementation; the OOM panic is the
   simpler consistent choice (the allocator already panics OOM).
