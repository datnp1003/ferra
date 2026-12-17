# Ferra on Windows and macOS — design

> Status: design written 2026-12-09, before any implementation.
> Windows x86-64 is implemented and verified under Wine 9.0.
> macOS x86-64 is **implemented (structurally) 2026-12-09**: a Mach-O
> writer, macOS runtime helpers (allocator, file IO, threads,
> mutexes/channels), `--target macos-x86_64`, and Rust structural
> tests exist and pass (`cargo test` 338/338). Execution on a real
> Mac has **NOT** been verified — there is no macOS runner on the
> Linux build host, so the verification is structural only (§7.4):
> the binary parses as Mach-O, the load commands / dyld info /
> symbol tables / code-signature hashes are internally consistent,
> and `file` recognises it. Running it on an Intel Mac is Dat's
> manual step (§7.5). Where a Mach-O detail could not be verified
> from Apple's public loader headers and dyld sources on this
> Linux host, the doc says so as an assumption (§9) instead of
> inventing it.
> macOS aarch64 is **implemented (structurally) 2026-12-10**:
> an AArch64 encoder, an IR emitter + runtime, a Mach-O arm64
> writer (`src/arm64_macho.rs`), `--target macos-aarch64`, and
> Rust structural tests exist and pass (§7.6). Execution on a
> real Mac has **NOT** been verified either (§7.7).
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
| `macos-x86_64` | Mach-O 64-bit executable (Intel only), libSystem runtime. See §2.5. |
| `macos-aarch64` | Mach-O 64-bit executable (Apple Silicon only), libSystem runtime. See §2.6. Implemented structurally 2026-12-10 (§8.2); execution on a real Mac unverified (§7.7). |

- An unknown `--target` value is an error naming the valid targets
  (`error: unknown target 'foo' (valid targets: linux-x86_64, windows-x86_64, macos-x86_64, macos-aarch64)`).
- `--target` and `--emit-asm` do not combine: `--emit-asm` emits GNU
  `as` syntax for Linux only, so `ferra build --emit-asm --target
  windows-x86_64`, `ferra build --emit-asm --target
  macos-x86_64` and `ferra build --emit-asm --target
  macos-aarch64` are all errors (`error: --emit-asm is only supported
  for the linux-x86_64 target`). The Windows and macOS ports are
  direct-emitter only, like the Linux v0.2 path.
- `ferra run --target windows-x86_64` on a Linux host cannot execute
  the `.exe`: it is an error telling the user to run the file on
  Windows or under Wine (`error: cannot run a windows-x86_64 binary
  on this host; build it and run it on Windows or under Wine`).
  `ferra build` is the way to produce the file.
- `ferra run --target macos-x86_64` on a Linux host cannot execute
  the Mach-O binary either: it is an error telling the user to run
  the file on an Intel Mac (`error: cannot run a macos-x86_64 binary
  on this host; build it and run it on an Intel Mac`). There is no
  macOS emulator on the Linux build host (unlike Wine for Windows),
  so `ferra build` is the only way to produce the file here.
- `ferra run --target macos-aarch64` on a Linux host cannot execute
  the Mach-O binary either: it is an error telling the user to run
  the file on an Apple Silicon Mac (`error: cannot run a macos-aarch64 binary
  on this host; build it and run it on an Apple Silicon Mac`). There is no
  macOS emulator on the Linux build host (unlike Wine for Windows),
  so `ferra build` is the only way to produce the file here.
- The default output name for a Windows build is the source stem
  with `.exe` appended (`tests/fib.fer` → `tests/fib.exe`); an
  explicit `--output` is used as given.
- The default output name for a macOS build is the source stem
  with **no extension** (`tests/fib.fer` → `tests/fib`), following
  the Unix convention that macOS executables carry no extension
  (the same as Linux). This covers both `macos-x86_64` and
  `macos-aarch64`. An explicit `--output` is used as given.
  In project mode the binary goes to `target/<name>` (no `.exe`),
  mirroring the Windows project-mode rule (`target/<name>.exe`).
- `ferra check --target windows-x86_64` runs the same parse +
  typecheck + borrowcheck as Linux (the target does not change the
  language), and additionally runs the IR lowering to catch
  target-independent codegen errors. It does not emit a binary.
  `ferra check --target macos-x86_64` behaves the same way.
  `ferra check --target macos-aarch64` behaves the same way.

### 2.2 No target-dependent language changes

The Ferra language, type checker, borrow checker and IR are
identical on all four targets. There is no `#[cfg(windows)]`, no
target-conditional stdlib, no Windows- or macOS-only syntax. A program that
compiles for Linux compiles for Windows and for macOS (Intel and
Apple Silicon), and vice versa. Any
behaviour difference is a bug, except where §4 documents one
(argv encoding, file paths, `set_executable`, panic exit path —
all runtime-level, none language-level).

### 2.3 Versioning

This step does **not** bump the Ferra version: it is a backend
addition to v1.3, not a language version. `Cargo.toml` stays at
1.3.0; docs/SPEC.md gains a §9 note (see §8 step 6). A version bump
happens with the next language change, per `.agents/AGENTS.md` §6.

### 2.4 Host compiler requirements

The Rust compiler cross-compiles: it runs on Linux x86-64 and
emits PE files. No Windows SDK, no MinGW, no Wine is needed to
*build*. Wine is needed only to *execute* the result on the build
host (see §7.3).

### 2.5 macOS: the full contract (implemented structurally 2026-12-09; execution on a real Mac unverified)

macOS is the same shape a second time — a second object writer
(`write_macho`) + a second set of runtime helpers behind the same
`--target` flag — but the object format is the hard part and the
OS boundary is the easy part, the reverse of Windows. The
implementation (§8.1) followed this contract and corrected it
where the evidence contradicted it: the `__stub_helper` shape,
the bind stream, the `__got` section, the SuperBlob header size,
the entry-point stack alignment, and the setstacksize failure
policy all changed from the first draft — each correction is
marked **Corrected 2026-12-09** at the site where it changed.

#### 2.5.1 Target choice: `macos-x86_64` (Intel) first; `macos-aarch64` designed in §2.6

- The target is Intel macOS only. Ferra is x86-64 only: the
  instruction encoder, the System V ABI and every runtime helper
  are x86-64. `macos-aarch64` needs a whole new ARM64
  instruction encoder plus a different dyld/stub shape — it is
  designed in §2.6 and is a separate implementation step (§8.2),
  explicitly out of scope for this step (§6.1).
- On Intel macOS an unsigned binary runs. On Apple Silicon an
  unsigned *arm64* binary does not run at all — but that is not
  this target: an Intel (`macos-x86_64`) binary on an Apple
  Silicon Mac runs under Rosetta 2 translation, where unsigned
  Intel code is accepted (the same rule as any unsigned Intel
  command-line tool). Ad-hoc signing (§2.5.6) is still emitted,
  so the binary is signed even though Intel does not require it.
- Minimum macOS version: **10.13** (see §2.5.7).

#### 2.5.2 Mach-O 64-bit format: header and load commands

A Mach-O file is a 32-byte `mach_header_64`, followed by load
commands, followed by page-aligned segment data. There are no
sections headers like ELF and no DOS/COFF headers like PE; the
loader walks the load commands linearly (`cmd` + `cmdsize`).

| Piece | Value |
|---|---|
| Header magic | `MH_MAGIC_64 = 0xFEEDFACF` (little-endian bytes `CF FA ED FE`) |
| `cputype` | `CPU_TYPE_X86_64 = 0x01000007` |
| `cpusubtype` | `CPU_SUBTYPE_X86_64_ALL = 3` — **resolved (§9 Q10(f))**: `3` alone. The `CPU_SUBTYPE_LIB64` capability bit (`0x80000000`) is for 64-bit *libraries* (dylibs); XNU masks it for executables, and `otool -hv` on a real x86_64 executable prints `ALL` (3). Fallback if a real Mac rejects it: `3 \| 0x80000000`. |
| `filetype` | `MH_EXECUTE = 2` |
| `flags` | `MH_NOUNDEFS (0x1) \| MH_DYLDLINK (0x4) \| MH_TWOLEVEL (0x80) \| MH_PIE (0x200000)` — the binary is dynamically linked, has no undefined symbols outside its imports, and is position-independent (ASLR slide applied by dyld) |
| `reserved` | `0` |
| `ncmds` / `sizeofcmds` | Count / total size of all load commands that follow |

Load commands (in file order — the order below is the contract;
`otool -l` on a clang-built hello shows the same order):

| Load command | Value | Purpose |
|---|---|---|
| `LC_SEGMENT_64` (`0x19`) | `__PAGEZERO` | See §2.5.3 |
| `LC_SEGMENT_64` (`0x19`) | `__TEXT` | Code + read-only data |
| `LC_SEGMENT_64` (`0x19`) | `__DATA` | Writable data + lazy symbol pointers |
| `LC_SEGMENT_64` (`0x19`) | `__LINKEDIT` | Symbol tables, dyld info, signature |
| `LC_DYLD_INFO_ONLY` (`0x80000022`) | `dyld_info_command`, 48 bytes | Rebase / bind / lazy-bind streams + export trie (§2.5.4) |
| `LC_SYMTAB` (`0x2`) | `symtab_command` | Local + external symbols (§2.5.5) |
| `LC_DYSYMTAB` (`0xb`) | `dysymtab_command` | Indirect symbol table for stubs / symbol pointers (§2.5.5) |
| `LC_LOAD_DYLINKER` (`0xe`) | `/usr/lib/dyld` | The dynamic linker the kernel maps first |
| `LC_LOAD_DYLIB` (`0xc`) | `/usr/lib/libSystem.B.dylib` | The only dylib imported (ordinal 1) |
| `LC_VERSION_MIN_MACOSX` (`0x24`) | version `10.13`, sdk `0` | §2.5.7 |
| `LC_MAIN` (`0x80000028`) | `entryoff`, `stacksize 0` | Entry point (§4.6) |
| `LC_CODE_SIGNATURE` (`0x1d`) | `dataoff` / `datasize` | Ad-hoc signature slot (§2.5.6) |

Deliberately **not** emitted: `LC_DYLD_CHAINED_FIXUPS` +
`LC_DYLD_EXPORTS_TRIE` (the modern chained-fixups scheme —
rejected: it needs a newer minimum OS and a second fixup
encoding for no benefit on a 10.13 Intel target; the classic
`LC_DYLD_INFO_ONLY` opcode streams are supported by every
macOS back to 10.6 and are what `-no_fixup_chains` produces),
`LC_UUID` (a build id is nice for symbolication but dyld does
not require it; omit in v1, add later if wanted),
`LC_FUNCTION_STARTS`, `LC_DATA_IN_CODE`, `LC_RPATH` (no
`@rpath` libraries), `LC_BUILD_VERSION` (that command is what
linkers write when the minimum is ≥ 10.14; with a 10.13 minimum
the correct command is `LC_VERSION_MIN_MACOSX` — emitting both
is rejected by the kernel since 10.15, so emit exactly one).

#### 2.5.3 Segment and section layout

Page size is `0x1000` on x86-64 (16 KiB is an arm64 page size
and does not apply here). All segments are page-aligned in
both file offset and virtual address. `__TEXT` starts at
`vmaddr 0x100000000` with `fileoff 0`, so a file offset inside
`__TEXT` maps 1:1 onto `vmaddr - 0x100000000` — the same
identity the PE writer relies on with its image base, and the
reason `LC_MAIN.entryoff` is a file (`__TEXT`) offset, not an
absolute address.

| Segment | vmaddr | fileoff | maxprot / initprot | Contents |
|---|---|---|---|---|
| `__PAGEZERO` | `0x0` | `0` | `0 / 0` | `vmsize 0x100000000` (4 GiB), `filesize 0`. A guard reservation so a NULL dereference faults instead of landing in mapped memory. It occupies no file bytes. |
| `__TEXT` | `0x100000000` | `0` | `5 (R-X) / 5` | Header + load commands, then sections (§2.5.3 table below). `filesize == vmsize` (no zero-fill tail). |
| `__DATA` | next page after `__TEXT` | next page after `__TEXT` in the file | `3 (RW-) / 3` | `__data` (imageLoaderCache word + writable quads) + `__la_symbol_ptr` (lazy symbol pointers) + `__got` (one non-lazy slot for `dyld_stub_binder`). |
| `__LINKEDIT` | next page after `__DATA` | next page after `__DATA` in the file | `7 / 1` (max R-W-X, init R--) — see §9 Q10 | Rebase/bind/lazy-bind/export streams, symbol table, string table, code signature. Read-only at runtime. |

Sections (each `section_64` is 80 bytes: 16-byte segname +
16-byte sectname, addr, size, offset, align, reloff, nreloc,
flags, reserved1–3):

| Section | Segment | Flags | Contents |
|---|---|---|---|
| `__text` | `__TEXT` | `S_REGULAR (0x0)`, `S_ATTR_PURE_INSTRUCTIONS \| S_ATTR_SOME_INSTRUCTIONS (0x80000400)` | All emitted code, starting with the LC_MAIN entry point (`ferra_macos_entry`). `align 2^4` (16-byte). |
| `__stubs` | `__TEXT` | `S_SYMBOL_STUBS (0x8)`, `S_ATTR_PURE_INSTRUCTIONS \| S_ATTR_SOME_INSTRUCTIONS` | One 6-byte stub per imported function: `jmp *ptr(%rip)` (`FF 25 <rel32>`). `reserved1` = stub size (6), `reserved2` = number of stubs. |
| `__stub_helper` | `__TEXT` | `S_REGULAR (0x0)` | **Corrected 2026-12-09 (§9 Q10(b)):** a 15-byte shared header followed by one 10-byte entry per imported function. Header: `lea imageLoaderCache(%rip), %r11` (`4C 8D 1D <rel32>`, 7 bytes) + `push %r11` (`41 53`, 2 bytes) + `jmp *got_slot(%rip)` (`FF 25 <rel32>`, 6 bytes), where `got_slot` is the `__got` slot holding `dyld_stub_binder`. Each entry: `push $lazy_bind_offset` (`68 <imm32>`, 5 bytes) + `jmp <header>` (`E9 <rel32>`, 5 bytes). The `imageLoaderCache` word is one 8-byte zero word at the start of `__DATA.__data`. |
| `__const` | `__TEXT` | `S_REGULAR (0x0)` | `.rodata`: length-prefixed Ferra strings + constants. Read-only. This is where the ELF `.rodata` goes — **not** `__cstring` (Ferra strings are length-prefixed, not NUL-terminated C strings). |
| `__data` | `__DATA` | `S_REGULAR (0x0)` | **Corrected 2026-12-09, fixed 2026-12-10 (B1, v3.3):** the 8-byte `imageLoaderCache` word (zero, written by dyld at first lazy bind) first, then the writable quads: `ferra_argc`, `ferra_argv`, `ferra_freelist`, `ferra_freecount`, `ferra_arena_cur`, `ferra_arena_end`, `ferra_alloc_lock` (56 bytes, same names and order as the ELF `build_rodata` tail in `elf.rs`; total `__data` size is 64 bytes). The Intel writer used a 48-byte tail (six quads) until v3.3, so `ferra_argc` resolved into read-only `__const` — see `src/elf.rs` `MAC_DATA_QUADS_BYTES` and the `mac_data_quads_layout` regression test. Writable because the entry point and the allocator write them at runtime — the Mach-O equivalent of the writable PE `.rdata` section, but cleanly separated from read-only data here. |
| `__la_symbol_ptr` | `__DATA` | `S_LAZY_SYMBOL_POINTERS (0x7)` | One 8-byte slot per imported function, initially pointing at its `__stub_helper` entry, patched by dyld on first call. `reserved1` = index of the first slot in the indirect symbol table. |
| `__got` | `__DATA` | `S_NON_LAZY_SYMBOL_POINTERS (0x6)` | **Corrected 2026-12-09 (§9 Q10(b)):** exactly one 8-byte slot, holding `dyld_stub_binder` after the (non-lazy) bind stream runs at load time; initially 0. The `__stub_helper` header jumps through this slot. `reserved1` = its index in the indirect symbol table. |
| `__unwind_info` | `__TEXT` | `S_REGULAR (0x0)` | **Omitted in v1 (§9 Q10(d), assumption):** clang always emits compact unwind info, but dyld does not require it to launch a main executable — Ferra has no exceptions and no unwinder. Emit a minimal valid `__unwind_info` if a real-Mac test shows the binary is rejected without it. Do not emit `__eh_frame` (DWARF unwind is not needed). |

**Corrected 2026-12-09 (§9 Q10(b)):** there **is** a `__got` section —
exactly one non-lazy slot, for `dyld_stub_binder` (see §2.5.4). No
`__nl_symbol_ptr` section: the only non-lazy symbol pointer is
that one `__got` slot. No `__DATA_CONST`: nothing in Ferra needs
read-only-after-relocation data.

#### 2.5.4 Dyld info, stubs, and how a call reaches libSystem

This is the macOS analogue of the Windows IAT (§3.3): the
compiler writes the binding metadata, dyld resolves it at load
/ first call, and the code never contains an absolute libSystem
address (the binary is PIE — every address is slide-relative).

- **Import list (fixed, always emitted whole):** exactly the
  functions in §4.5, all from `/usr/lib/libSystem.B.dylib`
  (ordinal 1). The list is a constant in the emitter, mirroring
  `WIN_IMPORTS` in `elf.rs`. Unused entries cost nothing.
- **`LC_DYLD_INFO_ONLY`** points at five streams in
  `__LINKEDIT` (all file offsets, in this order):
  `rebase`, `bind`, `weak_bind`, `lazy_bind`, `export`.
  - `rebase`: one `REBASE_TYPE_POINTER` entry per
    `__la_symbol_ptr` slot — each slot initially holds an
    absolute address (its `__stub_helper` entry), so dyld must
    add the ASLR slide to it at load time. No other pointers in
    the file are absolute (all code is RIP-relative; the
    `ferra_argc`/`ferra_argv` quads hold no pointers at rest),
    so the rebase stream covers only these slots. Encoding:
    `REBASE_OPCODE_SET_TYPE_IMM(1)`,
    `REBASE_OPCODE_SET_SEGMENT_AND_OFFSET_ULEB(segment =
    __DATA index, offset)`, `REBASE_OPCODE_DO_REBASE_ULEB_TIMES`
    or one `DO_REBASE` per slot, then `DONE (0x00)`.
  - `bind`: **Corrected 2026-12-09 (§9 Q10(b)):** exactly one entry —
    `dyld_stub_binder` (the symbol name has **no** leading underscore,
    per `dyldinfo -bind` on a real clang-built binary), bound
    non-lazily from libSystem (ordinal 1) into the single `__got`
    slot. Encoding: `BIND_OPCODE_SET_DYLIB_ORDINAL_IMM(1)`,
    `BIND_OPCODE_SET_SYMBOL_TRAILING_FLAGS_IMM(0)` +
    `dyld_stub_binder\0`, `BIND_OPCODE_SET_TYPE_IMM(1)`,
    `BIND_OPCODE_SET_SEGMENT_AND_OFFSET_ULEB(__DATA index, offset
    of the __got slot)`, `BIND_OPCODE_DO_BIND`,
    `BIND_OPCODE_DONE`. Without this entry the `__stub_helper`
    header's indirect jump through the `__got` slot would read 0
    and crash on the first lazy bind — the first draft's empty
    bind stream was wrong.
  - `weak_bind`: empty (`DONE` only). No weak imports.
  - `lazy_bind`: one `DONE`-terminated block per imported
    function, in the same order as the `__stubs` /
    `__la_symbol_ptr` slots. Each block:
    `BIND_OPCODE_SET_SEGMENT_AND_OFFSET_ULEB(__DATA index,
    offset of this slot)`,
    `BIND_OPCODE_SET_DYLIB_ORDINAL_IMM(1)`,
    `BIND_OPCODE_SET_SYMBOL_TRAILING_FLAGS_IMM(0)` +
    NUL-terminated symbol name with its leading underscore
    (e.g. `_malloc`), `BIND_OPCODE_DO_BIND`,
    `BIND_OPCODE_DONE`. The `__stub_helper` entry for that
    function pushes the byte offset of its block (relative to
    `lazy_bind_off`); `dyld_stub_binder` reads the block,
    resolves the symbol, writes the address into the lazy
    pointer slot, and jumps to it.
  - `export`: the export trie. The binary exports `_main`
    (the Ferra `main` symbol — dyld and debuggers expect a main
    executable to export it; `nm` on a clang binary shows it).
    Emit a minimal trie containing exactly `_main` at the
    `__text` offset of `main`, flags `EXPORT_SYMBOL_FLAGS_KIND_REGULAR`.
    **Resolved (§9 Q10(d)):** emit `_main` (the safer choice);
    whether dyld accepts an empty export trie is unverified and
    moot once `_main` is emitted.
- **The call path** (`mac_call`, the analogue of `win_call`):
  ```
  call <__stubs slot for _foo>     ; E8 <rel32>, a normal System V call
  ; __stubs slot:
  jmp *<__la_symbol_ptr slot>(%rip) ; FF 25 <rel32> — first call lands in __stub_helper
  ; __stub_helper entry (first call only):
  push $lazy_bind_offset            ; 68 <imm32>
  jmp <__stub_helper header>        ; E9 <rel32>
  ; __stub_helper header (shared, once per binary):
  lea imageLoaderCache(%rip), %r11  ; 4C 8D 1D <rel32>
  push %r11                         ; 41 53
  jmp *<__got slot>(%rip)           ; FF 25 <rel32> — dyld_stub_binder, bound at load time
  ; dyld_stub_binder binds the slot and jumps to _foo
  ; later calls jump straight to _foo through the now-patched slot
  ```
  There is **no** Win64-style prologue/alignment shim
  (§3.2): macOS calls are System V, so `mac_call` is a plain
  `call` to the stub. The only alignment rule is the ordinary
  System V one — `%rsp` must be 16-byte aligned *before* the
  `call` (so `%rsp % 16 == 8` inside the callee after the
  return address is pushed). The runtime helpers already
  maintain this for their internal System V calls; the
  implementer must re-check each helper that calls out to
  libSystem, because a misaligned stack is the classic silent
  macOS crash (SSE in libSystem faults on a misaligned stack).
  The `Target::Import(name)` fixup kind gains a macOS meaning:
  on macOS it resolves to the `__stubs` slot's address (not an
  IAT slot as on Windows, not a code symbol as on Linux).
- **Symbol names carry a leading underscore** on macOS
  (`_malloc`, not `malloc`). This is a Mach-O convention, not a
  C one: the import list, the lazy-bind stream, and the symbol
  table all use the underscored name; the emitted code never
  spells it (it calls the stub).

#### 2.5.5 Symbol tables (`LC_SYMTAB` / `LC_DYSYMTAB`)

- `LC_SYMTAB` (in `__LINKEDIT`): `nlist_64` entries (16 bytes
  each: `n_strx`, `n_type`, `n_sect`, `n_desc`, `n_value`) +
  a string table. Entries, in order: (1) `_main` — defined,
  `n_type = N_SECT (0x0e) | N_EXT (0x01)`, `n_sect` = the
  `__text` section number, `n_value` = `__TEXT.vmaddr +
  offset of main`; (2) one undefined entry per import —
  `n_type = N_UNDF (0x0) | N_EXT (0x01)`, `n_sect = 0`,
  `n_desc = (library ordinal 1 << 8) | REFERENCE_FLAG`,
  `n_value = 0`, name = the underscored import name; (3)
  **one more undefined entry for `dyld_stub_binder`** (name
  with **no** leading underscore, `n_desc = (1 << 8) | 0x00` —
  `UNDEFINED_NON_LAZY`, because it is bound non-lazily into
  `__got`; corrected 2026-12-09, §9 Q10(b)).
  Local symbols for Ferra functions are **not** emitted in v1
  (no debug info; `ilocalsym = 0`). **Resolved (§9 Q10(e)):**
  emit both the `LC_SYMTAB` undefined entries and the
  lazy-bind stream (clang does) — the structural test checks
  they agree.
- `LC_DYSYMTAB`: the indirect symbol table
  (`indirectsymoff` / `indirectsymsize`) maps each
  `__stubs` slot and each `__la_symbol_ptr` slot, in order, to
  its `LC_SYMTAB` index, followed by the single `__got` slot's
  index. `nindirectsyms` is the **entry count** (43: 21 stubs +
  21 la_ptr slots + 1 got slot), not the byte length.
  `ilocalsym`/`nlocalsym` = 0, `iextdefsym` = 0,
  `nextdefsym` = 1, `iundefsym` = 1, `nundefsym` = 22. All other
  `dysymtab_command` fields (`tocoff`, `ntoc`, `modtaboff`,
  `nmodtab`, `extrefsymoff`, `nextrefsyms`, `extreloff`,
  `nextrel`, `locreloff`, `nlocrel`) are `0` in v1 — there is
  no table of contents, no module table, and no relocations
  (the binary is fully linked; dyld does the rebasing/binding
  itself).

#### 2.5.6 Code signature (`LC_CODE_SIGNATURE`): minimal ad-hoc

- Emit the load command from day one, pointing at a real
  signature blob at the end of `__LINKEDIT` — not a
  zero-length placeholder. Rationale: the signature covers the
  whole file up to `codeLimit`, so its offset and size must be
  part of the layout from the start (retrofitting it later
  would move `__LINKEDIT`); emitting it now also means Dat can
  re-sign the binary in place with `codesign -s - -f` without
  restructuring, and the structural test can parse it.
- **What bytes go there (minimal ad-hoc shape, modelled on
  what `ld` emits as a linker-signed signature):** a
  `SuperBlob` (`magic 0xFADE0CC0`, `length`, `count = 1`, one
  index entry `{type 0, offset}`) containing a single
  `CodeDirectory` blob (`magic 0xFADE0C02`) and **no** CMS
  slot, no requirements blob, no entitlements blob. The
  CodeDirectory is SHA-256 (`hashType 2`, `hashSize 32`),
  page size 4096 (`pageSize = 12`, i.e. `1 << 12`), one hash
  per 4 KiB page of the file from offset 0 up to `codeLimit`
  (= the file offset of the SuperBlob itself), `codeLimit`
  excluding the signature, identifier = the output file stem
  (e.g. `fib`), `flags = CS_ADHOC (0x2)`, `nSpecialSlots = 0`,
  `nCodeSlots` = number of pages hashed. The SuperBlob itself
  starts at a 16-byte-aligned file offset. **Corrected
  2026-12-09:** all SuperBlob and CodeDirectory fields are
  **big-endian** (unlike the rest of Mach-O); the SuperBlob
  header is **20 bytes** (12-byte header + one 8-byte index
  entry), so the CodeDirectory offset is 20, not 16 as the
  first draft said; the CodeDirectory version is **`0x20200`**.
  `hashOffset` = 52 (the 52-byte CodeDirectory header),
  `identOffset` = 52 + 32 × `nCodeSlots`, `scatterOffset` = 0,
  `teamOffset` = 0.
- **What happens if it is absent:** on Intel macOS, nothing —
  an unsigned Intel binary runs (this is the documented
  behaviour and the reason the signature is belt-and-braces,
  not a launch requirement for this target). On Apple Silicon,
  an unsigned *arm64* binary is killed at launch by AMFI
  (error -67062) — irrelevant to `macos-x86_64` itself, but it
  is why the same binary must not be mistaken for an arm64
  one, and why a future `macos-aarch64` step could not ship
  unsigned. Gatekeeper (quarantine on download) is **not**
  satisfied by an ad-hoc signature on either architecture:
  distribution without a "damaged app" warning needs a
  Developer ID signature + notarisation, which is out of scope
  (§6) and Dat's manual step.
- **Assumption (§9 Q10(c)):** the exact `CodeDirectory`
  field layout (version `0x20200`, `scatterOffset`,
  `teamOffset`, the `hashOffset`/`identOffset` arithmetic)
  has not been verified against a real `codesign` output on
  this host, and macOS 26+ AMFI is reported to refuse even
  linker-signed ad-hoc binaries on arm64. The implementation
  uses version `0x20200`, SHA-256, pageSize 12, `CS_ADHOC`,
  `nSpecialSlots` 0, `scatterOffset`/`teamOffset` 0 — as an
  **assumption** — and the structural test
  recomputes the page hashes (§7.4) but cannot prove macOS
  accepts the signature. Dat must validate the
  emitted SuperBlob with
  `codesign --verify --strict --verbose` and `codesign -dvvv`
  on a real Mac against a `codesign -s -` reference, and the
  signature must not be claimed valid until that check passes.
  If the minimal single-CodeDirectory shape is rejected, the
  fallback is a full ad-hoc signature (CodeDirectory +
  requirements blob with an empty designated requirement +
  empty CMS slot, i.e. exactly what `codesign -s -` writes),
  still computable on the Linux host — the writer must be
  structured so the signature is the *last* step (hash after
  every other byte is final).

#### 2.5.7 Minimum macOS version: 10.13

- Emit `LC_VERSION_MIN_MACOSX` with `version = 10.13`
  (encoded `0x000A0D00`: major 10 << 16 | minor 13 << 8) and
  `sdk = 0` (Ferra links against no SDK; there is no SDK
  version to report — do not invent one).
- Justification: 10.13 (High Sierra, 2017) is the oldest
  deployment target current Xcode supports for x86_64, it is
  the floor every modern toolchain uses for Intel slices, and
  every libSystem symbol in §4.5 has existed since long before
  it (`pthread_cond_t` since 10.0-era POSIX, `mmap` likewise).
  Nothing in this design needs a newer OS. A lower minimum
  (10.12, 10.11) would buy nothing and would imply testing on
  OS versions nobody runs; a higher one (10.14+) would force
  `LC_BUILD_VERSION` instead of `LC_VERSION_MIN_MACOSX` for no
  benefit.
- Honest caveat: macOS does **not** enforce this field — neither
  dyld nor the kernel refuses a binary whose minimum is above
  the running OS (it only decorates error messages, and
  frameworks key "linked on or after" behaviour off the `sdk`
  field). So 10.13 is a declaration of intent and a
  compatibility statement, not a runtime gate; the real
  compatibility gate is the symbol set in §4.5.

#### 2.5.8 Emitter shape (mirrors the Windows §5.1 shape)

- `OsTarget` gains `MacOS`; `Emitter` gains `is_macos()` beside
  `is_windows()`; new entry point `elf::emit_macos(prog)` beside
  `emit_windows` (the file is `elf.rs` by history — the Mach-O
  writer lives there too in v1, exactly as `write_pe` does; a
  rename to `emitter.rs` is out of scope).
- `finish()` branches a third way: macOS resolves fixups
  against `__TEXT.vmaddr + offset` for code and
  `__DATA.vmaddr + offset` for data, resolves
  `Target::Import(name)` to the `__stubs` slot address, and
  calls `write_macho(code, rodata, stubs, stub_helper,
  la_symbol_ptr, dyld_info, symtab, signature)`.
- `write_macho` builds the complete file from the same `.text`
  + `.rodata` buffers the ELF/PE writers consume, plus the
  Mach-O-only tables. The signature is computed last, after
  every other byte is final (§2.5.6).
- Runtime helpers branch on `self.target` at the OS-primitive
  site only, exactly as the Windows helpers do (§5.1). The
  factoring helpers gain a macOS arm:
  `ferra_futex_wait` / `ferra_futex_wake` (pthread cond),
  `ferra_write_fd` (`_write`), `ferra_exit` (`_exit`).

### 2.6 macOS aarch64: the full contract (design only, 2026-12-10; not implemented)

Apple Silicon is the same shape a third time — a second Mach-O
writer variant + a whole new instruction encoder behind the same
`--target` flag — but here the instruction encoder is the hard
part and the object format is mostly a delta on §2.5. The
runtime mapping is nearly unchanged (§2.6.12). **Implemented
structurally 2026-12-10** (§8.2): the AArch64 encoder
(`src/arm64.rs`, phase 2), the IR emitter + runtime
(`src/arm64_emit.rs`, phase 3) and the Mach-O arm64 writer
(`src/arm64_macho.rs`, phase 4) exist with §7.6 structural
tests; execution on a real Mac is unverified (§7.7). Where the
implementation differs from this section, the correction is
marked **Corrected 2026-12-10** at the site, exactly as §2.5
was corrected in §8.1 step 1. Every encoding and byte sequence
below was cross-checked with capstone 5.0.7 on the Linux host:
each quoted 32-bit word disassembles to the claimed mnemonic
and operands (115/115 — see §9 Q11(b)). Where capstone
contradicted the first draft, the correction is marked
**Corrected 2026-12-10** at the site where it changed.

#### 2.6.1 Target choice: `macos-aarch64`

- The target is Apple Silicon only. Ferra is x86-64 only today:
  the instruction encoder, the System V ABI and every runtime
  helper are x86-64. `macos-aarch64` needs a whole new ARM64
  instruction encoder (§2.6.3), a different dyld/stub shape
  (§2.6.6), 16 KiB pages (§2.6.4) and the arm64 code-signing
  requirement (§2.6.8) — a separate implementation step (§8.2),
  not a flag flip.
- Minimum macOS version: **11.0** (Big Sur) — arm64 Macs only
  exist from 11.0 (see §2.6.9).
- The default output name is the source stem with **no
  extension** (`tests/fib.fer` → `tests/fib`), as for
  `macos-x86_64` (§2.1). In project mode the binary goes to
  `target/<name>` (no extension).
- This step does **not** bump the Ferra version: it is a backend
  addition, not a language version, per §2.3.

#### 2.6.2 Internal ABI on arm64: AAPCS64

This is the first target where §3.1 does **not** hold: Ferra
functions cannot keep the System V convention on arm64, because
there is no System V on arm64. Ferra-to-Ferra calls use
**AAPCS64** directly — the same simplification as Intel macOS
(§3.1), with a different register file. LibSystem calls use
the same AAPCS64 convention the Ferra code already uses, so
the macOS boundary costs a stub jump, not a register shuffle
— except for the two traps in §2.6.12 (`_open`'s variadic
`mode`, `sxtw` after `int` returns).

| Rule | AAPCS64 (arm64) | Contrast with System V (x86-64) |
|---|---|---|
| Integer / pointer args | `x0`–`x7`, left to right | `rdi, rsi, rdx, rcx, r8, r9` (6 regs) |
| FP args | `v0`–`v7` (`s0`–`s7` / `d0`–`d7`) | `xmm0`–`xmm7` (8 regs) |
| Return value | `x0` (int/ptr), `v0` (float); 128-bit in `x0`+`x1` | `rax` (int/ptr), `xmm0` (float); 128-bit in `rax`+`rdx` |
| Large struct return | Hidden out-pointer in **`x8`** — it does **not** consume an argument slot | Hidden out-pointer in `rdi` — it **does** consume the first argument slot |
| Stack args | First stacked arg at `[sp+0]`, 8-byte slots; the 9th integer arg is at `[sp+0]` | First stacked arg at `[rsp+8]` on entry (`[rsp+0]` after the `push %rbp`), 8-byte slots |
| Callee-saved | `x19`–`x28`, `x29` (FP), `x30` (LR); `v8`–`v15` callee-saved in their low 64 bits only | `rbx, rbp, r12`–`r15`; `xmm` registers are all caller-saved |
| Caller-saved | `x0`–`x15` (`x9`–`x15` general scratch); `v0`–`v7`, `v16`–`v31` | `rax, rcx, rdx, rsi, rdi, r8`–`r11`; all `xmm` |
| Veneer scratch | `x16`, `x17` — the dyld stubs use `x16` (§2.6.6); Ferra code must **never** hold a live value in `x16`/`x17` across a call | No equivalent (the PLT uses no GPR) |
| Platform register | **`x18` — Apple reserves it; never use it, never allocate it** | No equivalent |
| Frame pointer | `x29` must **always** address a valid frame record (Apple ARM64 ABI — a hard requirement, not a convention) | `rbp` is optional on x86-64 |
| Link register | `x30` (LR); `bl` writes the return address there; `ret` branches to it | Return address on the stack |
| Stack alignment | **SP mod 16 = 0 at all times** and at every public interface (AAPCS64 §5.2.2.1–2; the hardware faults on a misaligned SP-relative access) | `rsp % 16 == 0` before `call` (`== 8` at function entry) |
| Red zone | **None — verified** (AAPCS64 defines only the 16-byte alignment rule; memory below SP must not be accessed — signal handlers use it) | 128-byte red zone below `rsp` |

Register roles for Ferra-generated code (the arm64 analogue of
§3.1's System V roles):

- Arguments and return values exactly as the table above.
  `f32`/`f64` values travel in `s`/`d` registers; integers,
  pointers, bools and enums travel in `x` registers.
- Long-lived values (live across calls) go in the callee-saved
  registers `x19`–`x28` (10 registers) and, for floats, the low
  64 bits of `v8`–`v15`. The code generator's allocator treats
  them as the arm64 callee-saved set.
- Scratch (dead across calls): `x9`–`x15`, `v16`–`v31`.
- `x16`/`x17` are reserved for stubs and veneers. `x18` is
  never touched.
- Function prologue (every non-leaf function): `stp x29, x30,
  [sp, #-16]!` (`0xA9BF7BFD`) then `mov x29, sp` (ORR alias,
  §2.6.3), then `sub sp, sp, #N` with `N % 16 == 0` for the
  frame. Epilogue: `ldp x29, x30, [sp], #16` then `ret`. A leaf
  function that makes no call and spills nothing needs no frame
  at all — but `x29` must still address a valid frame record at
  every point where the function could be observed (Apple ABI),
  so leaf functions keep the `stp`/`mov x29, sp` pair unless
  the implementer proves the frame record is valid without it.
- Locals live at positive offsets from `x29` (or in the frame
  above SP). There is no red zone to spill into: every spill
  and every call happens with SP already adjusted.
- Apple ABI additions the encoder must honour (from Apple's
  "Writing ARM64 code for Apple platforms", via the oskalang
  research page — verified 2026-12-10): the caller
  sign/zero-extends arguments narrower than 32 bits; **integer
  results leave bits 32–63 of `x0` unspecified — the caller
  must `sxtw`** (§2.6.12); variadic arguments go in 8-byte
  stack slots even when registers are free (§2.6.12, the
  `_open` trap).

#### 2.6.3 The AArch64 instruction subset (with encoding forms)

Every instruction is a fixed 32-bit word, little-endian in the
file. The tables below give the exact bit layout for each form
the encoder needs, with one capstone-verified example word per
form. Bit fields are named as in the ARM Architecture Reference
Manual (DDI 0487 / DDI 0596 / DDI 0602); `Rd`/`Rn`/`Rm`/`Ra`
are 5-bit register numbers, `sf` is the 64-bit selector
(`1` = `x` register, `0` = `w` register).

**Data-processing, immediate.** `sh` is 0 (`#imm`) or 1 (`#imm`
LSL #12); `imm12` is 0–4095.

| Form | Layout | Example (verified) |
|---|---|---|
| `ADD (imm)` | `sf op S 100010 sh imm12 Rn Rd` — ADD `sf=1,op=0,S=0` → base `0x91000000` | `add x0, x1, #42` = `0x9100A820` |
| `SUB (imm)` | Same, `op=1` → base `0xD1000000` | `sub x0, x1, #42` = `0xD100A820` |
| `ADDS / CMN (imm)` | `op=0,S=1` → base `0xB1000000` | `cmn x0, x1` is the register form (§2.6.3 below); `adds x0, x1, #1` = `0xB1000420` |
| `SUBS / CMP (imm)` | `op=1,S=1` → base `0xF1000000`, `Rd=31` for `CMP` | `cmp x1, #42` = `0xF100A83F` |
| `MOVZ` | `sf opc 100101 hw imm16 Rd` — `opc=10` → base `0xD2800000`; `hw` = shift/16 (0/16/32/48), bits 22–21 | `movz x0, #0x1234, lsl #16` = `0xD2A24680` |
| `MOVK` | `opc=11` → base `0xF2800000` | `movk x0, #0x1234, lsl #16` = `0xF2A24680` (**Corrected 2026-12-10:** `hw` is bits 22–21, i.e. `hw << 21` — the first draft used `<< 17` and produced `0xF2844680`, which capstone reads as `movk x0, #0x2234`) |
| `MOVN` | `opc=00` → base `0x92800000` | `movn x0, #0` = `0x92800000` (capstone prints the alias `mov x0, #-1`) |
| `AND (imm)` | `sf opc 100100 N immr imms Rn Rd` — AND `opc=00` → base `0x92000000`; `N=1` for 64-bit patterns | `and x0, x1, #0xff` = `0x92401C20` |
| `ORR (imm)` | `opc=01` → base `0xB2000000` | `orr x0, x1, #3` = `0xB2400420` |
| `EOR (imm)` | `opc=10` → base `0xD2000000` | `eor x0, x1, #3` = `0xD2400420` (**Corrected 2026-12-10:** `N=1` is required for a 64-bit pattern — the first draft omitted it, `0xD2000420`, which encodes the 32-bit-repeated pattern `0x300000003`) |
| `ANDS / TST (imm)` | `opc=11` → base `0xF2000000`, `Rd=31` for `TST` | `tst x1, #0xff` = `0xF2401C3F` |

**Logical-immediate constraint (the encoder must handle it).**
`immr`/`imms` encode a bitmask by `DecodeBitMasks(N, imms,
immr)` — only a run of `1` bits, repeated at a power-of-two
element size and possibly rotated, is representable. All-zeros
and all-ones are **not** representable. The encoder tests
representability; for an arbitrary 64-bit constant it falls
back to a `MOVZ`/`MOVK` sequence or a literal-pool load
(`LDR (literal)`, below). This is the one immediate form
where "emit the constant" is not always possible — the x86-64
encoder has no equivalent trap (`movabs` takes any 64-bit
value).

**64-bit immediates.** There is no `movabs`. A 64-bit constant
is built with one `MOVZ` (lowest nonzero 16-bit chunk, or
`MOVZ #0` if all chunks are zero) followed by `MOVK` for each
remaining nonzero chunk — up to 4 instructions. Example:
`mov x0, #0x12340000` is a single `MOVZ` (`0xD2A24680`,
capstone prints the `mov` alias); `mov x0, #0x123456789ABCDEF0`
is `MOVZ` + 3× `MOVK`.

**Data-processing, register.** `shift` is `00` LSL, `01` LSR,
`10` ASR, `11` ROR; `imm6` is the shift amount.

| Form | Layout | Example (verified) |
|---|---|---|
| `ADD (shifted reg)` | `sf op S 0 1011 shift 0 Rm imm6 Rn Rd` — ADD → base `0x8B000000` | `add x0, x1, x2` = `0x8B020020`; `add x0, x1, x2, lsl #3` = `0x8B020C20` |
| `SUB (shifted reg)` | `op=1` → base `0xCB000000` | `sub x0, x1, x2` = `0xCB020020` |
| `SUBS / CMP (reg)` | `op=1,S=1` → base `0xEB000000`, `Rd=31` for `CMP` | `cmp x1, x2` = `0xEB02003F` |
| `ADDS / CMN (reg)` | `op=0,S=1` → base `0xAB000000`, `Rd=31` for `CMN` | `cmn x0, x1` = `0xAB01001F` |
| `NEG` | Alias of `SUB` with `Rn=31` (`XZR`) | `neg x0, x1` = `0xCB0103E0` |
| `AND (shifted reg)` | `sf opc 0 1010 shift N Rm imm6 Rn Rd` — AND `opc=00` → base `0x8A000000` | `and x0, x1, x2` = `0x8A020020` |
| `ORR (shifted reg)` | `opc=01` → base `0xAA000000` | `orr x0, x1, x2` = `0xAA020020` |
| `EOR (shifted reg)` | `opc=10` → base `0xCA000000` | `eor x0, x1, x2` = `0xCA020020` |
| `ANDS / TST (reg)` | `opc=11` → base `0xEA000000`, `Rd=31` for `TST` | `tst x0, x1` = `0xEA01001F` |
| `MOV (register)` | Alias of `ORR` with `Rn=31` (`XZR`) | `mov x0, x1` = `0xAA0103E0` |
| `CSEL` | `sf op1 0 11010100 Rm cond op2 Rn Rd` — `op1` = bit 30 (`0` = SEL/INC, `1` = INV/NEG), `op2` = bit 10 (`0` = SEL/INV, `1` = INC/NEG) | `csel x0, x1, x2, eq` = `0x9A820020`; `csinc x0, x1, x2, eq` = `0x9A820420`; `csinv x0, x1, x2, eq` = `0xDA820020`; `csneg x0, x1, x2, eq` = `0xDA820420` (**Corrected 2026-12-10:** the selector is bit 30 + bit 10, not bits 30–29 — the first draft's `0xBA821020` is not a valid instruction) |
| `MADD` | `sf 0 0 11011 0 00 Rm o0 Ra Rn Rd` — base `0x9B000000`, `o0` = bit 15 (`0` = MADD, `1` = MSUB) | `madd x0, x1, x2, x3` = `0x9B020C20`; `msub x0, x1, x2, x3` = `0x9B028C20`; `mul x0, x1, x2` (MADD with `Ra=31`) = `0x9B027C20` |
| `SDIV` / `UDIV` | `sf 0 0 11010110 Rm 00001 o0 Rn Rd` — SDIV base `0x9AC00C00` (`o0`=bit 10 = 1), UDIV base `0x9AC00800` (`o0`=0) | `sdiv x0, x1, x2` = `0x9AC20C20`; `udiv x0, x1, x2` = `0x9AC20820` |
| `LSL/LSR/ASR (reg)` | Aliases of `LSLV`/`LSRV`/`ASRV`: `sf 0 0 11010110 Rm 0010 op Rn Rd` — LSLV base `0x9AC02000`, LSRV `0x9AC02400`, ASRV `0x9AC02800` | `lsl x0, x1, x2` = `0x9AC22020`; `lsr x0, x1, x2` = `0x9AC22420`; `asr x0, x1, x2` = `0x9AC22820` |
| `SBFM` / `UBFM` | `sf opc 100110 N immr imms Rn Rd` — SBFM `opc=00` → base `0x93000000`, UBFM `opc=10` → base `0xD3000000` (**Corrected 2026-12-10:** the class bits are `100110`, not `100100` — the first draft reused the logical-immediate class; the doc's own bases and examples use `100110`) | `sxtw x0, w1` (SBFM, `immr=0, imms=31`) = `0x93407C20`; `lsl x0, x1, #3` (UBFM, `immr=61, imms=60`) = `0xD37DF020`; `lsr x0, x1, #3` (UBFM, `immr=3, imms=63`) = `0xD343FC20`; `asr x0, x1, #3` (SBFM, `immr=3, imms=63`) = `0x9343FC20` |

**Loads and stores.** `size` is `00` byte, `01` 16-bit, `10`
32-bit, `11` 64-bit; `imm12` is scaled by the access size;
`imm9` is a signed unscaled offset (-256…255); `imm7` is a
signed offset scaled by the access size (-512…504 for 64-bit).

| Form | Layout | Example (verified) |
|---|---|---|
| `LDR (unsigned offset)` | `size 111 0 01 imm12 Rn Rt` → 64-bit base `0xF9400000` | `ldr x0, [x1, #16]` = `0xF9400820` (imm12 = 2) |
| `STR (unsigned offset)` | `size 111 0 00 imm12 Rn Rt` → 64-bit base `0xF9000000` | `str x0, [x1, #16]` = `0xF9000820` |
| `LDR/STR (unsigned, 32-bit)` | `size=10` → bases `0xB9400000` / `0xB9000000` | `ldr w0, [x1, #4]` = `0xB9400420`; `str w0, [x1, #4]` = `0xB9000420` |
| `LDRB/STRB` | `size=00` → bases `0x39400000` / `0x39000000` | `ldrb w0, [x1]` = `0x39400020`; `strb w0, [x1]` = `0x39000020` |
| `LDR/STR (pre-index)` | `size 111 0 00 imm9 11 Rn Rt` → 64-bit bases `0xF8400C00` (LDR) / `0xF8000C00` (STR) | `ldr x0, [sp, #16]!` = `0xF8410FE0`; `str x0, [sp, #-16]!` = `0xF81F0FE0` (**Corrected 2026-12-10:** the pre-index LDR base is `0xF8400C00`, not `0xF8400800` — `0xF8400800` is `LDTR`, the unprivileged load; the first draft had the two swapped) |
| `LDR/STR (post-index)` | `size 111 0 00 imm9 01 Rn Rt` → 64-bit bases `0xF8400400` (LDR) / `0xF8000400` (STR) | `ldr x0, [sp], #16` = `0xF84107E0`; `str x0, [sp], #16` = `0xF80107E0` (**Corrected 2026-12-10:** the post-index LDR base is `0xF8400400`, not `0xF8400000` — `0xF8400000` is `LDUR`) |
| `LDUR/STUR` | `size 111 0 00 imm9 00 Rn Rt` → 64-bit bases `0xF8400000` / `0xF8000000` | `ldur x0, [x1, #8]` = `0xF8408020`; `stur x0, [x1, #-8]` = `0xF81F8020` |
| `LDTR/STTR` | `size 111 0 00 imm9 10 Rn Rt` → 64-bit bases `0xF8400800` / `0xF8000800` — unprivileged (EL0) accesses; **not used by Ferra** (listed here only so the implementer does not mistake them for pre-index forms) | `ldtr x0, [sp, #16]` = `0xF8410BE0` (verified: capstone reads it as `ldtr`, not `ldr …!`) |
| `LDP (unsigned)` | `size 1 01001 10 imm7 Rt2 Rn Rt` → 64-bit base `0xA9400000` | `ldp x0, x1, [x2, #16]` = `0xA9410440` |
| `STP (unsigned)` | `size 1 01001 00 imm7 Rt2 Rn Rt` → 64-bit base `0xA9000000` | `stp x0, x1, [sp, #16]` = `0xA90107E0` |
| `LDP/STP (pre-index)` | Bits 24–23 = `11` → bases `0xA9C00000` (LDP) / `0xA9800000` (STP) | `stp x0, x1, [sp, #-16]!` = `0xA9BF07E0` (the stub-helper word `0xA9BF47F0` is the same form with `x16, x17`) |
| `LDP/STP (post-index)` | Bits 24–23 = `00` → bases `0xA8C00000` (LDP) / `0xA8800000` (STP) | `ldp x29, x30, [sp], #16` = `0xA8C17BFD` |
| `LDR (literal)` | `0 0 011000 imm19 Rt` → 32-bit base `0x18000000` (**Corrected 2026-12-10:** the first draft said `0x10000000`, which is ADR's base), 64-bit base `0x58000000`; `imm19` is a signed word offset (±1 MiB) from the instruction | `ldr w16, #8` = `0x18000050` (the stub-helper literal — the target is 8 bytes ahead, §2.6.6) |

**Addressing notes.** The `imm12` unsigned-offset field is
scaled, so a 64-bit `LDR`/`STR` reaches `[Rn, #0]`–`[Rn,
#32760]` in steps of 8; a 32-bit access reaches `#0`–`#16380`
in steps of 4. Anything further needs `ADD (imm)` into a
scratch register first, or an `ADRP` + unsigned offset. The
pre/post-index `imm9` is unscaled (-256…255) — the frame
adjustments in §2.6.2 use `STP`/`LDP` with `imm7` (-512…504
for 64-bit pairs) or `SUB`/`ADD (imm)` for larger frames.

**Branches, calls, returns.**

| Form | Layout | Example (verified) |
|---|---|---|
| `ADR` | `0 immlo 10000 immhi Rd` → base `0x10000000`; `imm` = sign-extended `immhi:immlo`, range ±1 MiB | `adr x0, #0x100` = `0x10000800` |
| `ADRP` | `1 immlo 10000 immhi Rd` → base `0x90000000`; `imm` = sign-extended `immhi:immlo` × 4096, range ±4 GiB in pages | `adrp x0, #0x1000` = `0xB0000000` |
| `B` / `BL` | `op 00101 imm26` — B `0x14000000`, BL `0x94000000`; `imm26` × 4, range ±128 MiB | `b #0` = `0x14000000`; `bl #0` = `0x94000000`; `b #0x100` = `0x14000040` |
| `B.cond` | `01010100 imm19 0 cond` → base `0x54000000`; `imm19` × 4, range ±1 MiB | `b.eq #0x40` = `0x54000200`; `b.ne #0x40` = `0x54000201`; `b.ge #0x40` = `0x5400020A`; `b.lt #0x40` = `0x5400020B` |
| `CBZ` / `CBNZ` | `sf 011010 op imm19 Rt` — CBZ 64-bit base `0xB4000000`, CBNZ `0xB5000000`; `imm19` × 4, range ±1 MiB | `cbz x0, #0x40` = `0xB4000200`; `cbnz x0, #0x40` = `0xB5000200` |
| `TBZ` / `TBNZ` | `sf 011011 op b40 imm14 Rt` — TBZ base `0x36000000`, TBNZ `0x37000000`; the tested bit number is 6 bits: bit 5 is **bit 31** (`sf`), bits 4–0 are `b40` (bits 23–19); `imm14` × 4, range ±64 KiB | `tbz w0, #5, #0x40` = `0x36280200`; `tbnz w0, #5, #0x40` = `0x37280200`; `tbz x1, #35, #0x20` = `0xB6180101` — testing bit ≥ 32 forces the `x` form (bit 31 = 1); testing bit < 32 of an `x` register encodes as the `w` form (same semantics — the low 32 bits are identical) |
| `RET` | `1101011 0 0 10 11111 0000 0 0 Rn 00000` → base `0xD65F0000`, `Rn` = bits 9–5 | `ret` (Rn=30) = `0xD65F03C0`; `ret x16` = `0xD65F0200` |
| `BR` / `BLR` | `BR` base `0xD61F0000`, `BLR` base `0xD63F0000`, `Rn` = bits 9–5 | `br x16` = `0xD61F0200`; `blr x16` = `0xD63F0200` |
| `SVC` | `11010100 imm16 000 01` → base `0xD4000000` | `svc #0` = `0xD4000001` — **not used**: Ferra makes no raw syscalls on macOS, it calls libSystem only (§2.6.12). Listed so the implementer does not reach for it. |
| `NOP` | `D503201F` (`HINT #0`) | `nop` = `0xD503201F` |

`B.cond` condition codes (bits 3–0): `0000` EQ, `0001` NE,
`0010` HS/CS, `0011` LO/CC, `0100` MI, `0101` PL, `0110` VS,
`0111` VC, `1000` HI, `1001` LS, `1010` GE, `1011` LT, `1100`
GT, `1101` LE, `1110` AL (always — equivalent to `B`, prefer
`B`), `1111` NV (never — do not emit).

**Floating-point.** `ftype` is `00` single, `01` double
(`11` half is not used — Ferra has no `f16`). `v` registers
hold `s` (32-bit) or `d` (64-bit) values; the `ftype` field
selects which.

| Form | Layout | Example (verified) |
|---|---|---|
| `SCVTF/UCVTF/FCVTZS/FCVTZU/FCVTMS` (scalar, integer) | `sf 0 0 1 1 1 1 0 ftype bit21 rmode opcode Rn Rd` — bit 21 = `1` (integer variant; `0` = fixed-point, not used); `rmode` = bits 20–19 (`00` nearest, `01` +inf, `10` −inf, `11` zero); `opcode` = bits 18–16 (`000` float→int, `010` int→float, bit 16 = unsigned) | `scvtf s0, w1` = `0x1E220020` (bits 21–16 = `100010`); `scvtf d0, x1` = `0x9E620020`; `ucvtf s0, w1` = `0x1E230020` (bits 21–16 = `100011`); `fcvtzs w0, s1` = `0x1E380020` (bits 21–16 = `111000`); `fcvtzs x0, d1` = `0x9E780020`; `fcvtzu w0, s1` = `0x1E390020`; `fcvtms w0, s1` = `0x1E300020` (rmode `10`) |
| `FADD/FSUB/FMUL/FDIV/FMAX/FMIN` (scalar, 2-source) | `0 0 0 1 1 1 1 0 ftype 1 Rm opcode Rn Rd` — `opcode` = bits 15–12: `0000` FMUL, `0001` FDIV, `0010` FADD, `0011` FSUB, `0100` FMAX, `0101` FMIN; bits 11–10 = `10` | `fadd s0, s1, s2` = `0x1E222820`; `fsub s0, s1, s2` = `0x1E223820`; `fmul s0, s1, s2` = `0x1E220820`; `fdiv s0, s1, s2` = `0x1E221820`; `fadd d0, d1, d2` = `0x1E622820`; `fmax s0, s1, s2` = `0x1E224820`; `fmin s0, s1, s2` = `0x1E225820` |
| `FMADD/FMSUB` (scalar, 3-source) | `0 0 0 1 1 1 1 1 ftype o1 Rm o0 Ra Rn Rd` — `o1` = bit 21 (`0` = FMADD/FMSUB, `1` = FNMADD/FNMSUB), `o0` = bit 15 (`0` = ADD, `1` = SUB) | `fmadd d0, d1, d2, d3` = `0x1F420C20`; `fmsub d0, d1, d2, d3` = `0x1F428C20` |
| `FCMP` (scalar) | `0 0 0 1 1 1 1 0 ftype 1 Rm 001000 Rn 00000` — bits 15–10 = `001000` (**Corrected 2026-12-10:** the first draft said `100000`; the doc's own words have bit 13 set, e.g. `0x1E622020` — capstone confirms); `Rd` is always 0 (compare writes flags, not a register) | `fcmp s1, s2` = `0x1E222020`; `fcmp d1, d2` = `0x1E622020` — the `#0.0` form and `FCMPE` are **unverified** (§9 Q11(k)): a capstone sweep of the `0x1E` space found neither encoding, and neither is needed for v1 (compare-against-zero lowers via a zero register + register `FCMP`; Ferra raises no FP exceptions, so the signalling-NaN `FCMPE` adds nothing) |
| `FCVT` (precision) | `0 0 0 1 1 1 1 0 ftype 1 0001 opc 10 000 Rn Rd` — `ftype` = **source** (`00` single, `01` double), `opc` = **dest** (`00` single, `01` double, `11` half) | `fcvt d0, s1` = `0x1E22C020`; `fcvt s0, d1` = `0x1E624020` |
| `FMOV/FABS/FNEG/FSQRT/FRINT*` (scalar, 1-source) | `0 0 0 1 1 1 1 0 ftype 1 type opc 10000 Rn Rd` — `type` = bits 20–17, `opc` = bits 16–15: type `0000` (data-processing) `opc` `00`=FMOV, `01`=FABS, `10`=FNEG, `11`=FSQRT; type `0010` (round to integer) `opc` `00`=FRINTN, `01`=FRINTP, `10`=FRINTM, `11`=FRINTZ | `fmov s0, s1` = `0x1E204020`; `fmov d0, d1` = `0x1E604020`; `fabs s0, s1` = `0x1E20C020`; `fneg s0, s1` = `0x1E214020`; `fsqrt s0, s1` = `0x1E21C020`; `fsqrt d0, d1` = `0x1E61C020`; `frintn s0, s1` = `0x1E244020`; `frintp s0, s1` = `0x1E24C020`; `frintm s0, s1` = `0x1E254020`; `frintz s0, s1` = `0x1E25C020` (**Corrected 2026-12-10:** the 1-source class is `type(4) + opc(2) + 10000`, not a 6-bit opcode at bits 15–10 — the first draft's `0x1E200420` is `fccmp`, not `fabs`) |
| `FMOV (general, GPR ↔ FP)` | Same convert class as `SCVTF`: `sf 0 0 1 1 1 1 0 ftype 1 0 0 1 1 dir Rn Rd` — bit 16 = direction (`1` = GPR→FP, `0` = FP→GPR) | `fmov s0, w1` = `0x1E270020`; `fmov w0, s1` = `0x1E260020`; `fmov d0, x1` = `0x9E670020`; `fmov x0, d1` = `0x9E660020` (**Corrected 2026-12-10:** the FP→GPR word is `0x1E260020`, not `0x1E360020` — the constant quoted in a third-party test file was wrong) |
| `FMOV (immediate)` | `0 0 0 1 1 1 1 0 ftype 1 0000 imm8 10000 Rd` — `imm8` encodes a small set of FP constants only (sign/exponent/mantissa packing); `0.0` is **not** representable | `fmov s0, #1.0` = `0x1E2E1000` (`imm8 = 0x70`); `fmov d0, #1.0` = `0x1E6E1000` — optional: float literals normally go through the literal pool (`LDR (literal)`), as on x86-64; `FMOV (immediate)` is for `1.0`/`2.0`/`0.5` only |

**Fixups the encoder must support** (the arm64 analogue of the
x86-64 `Fixup` kinds in `elf.rs`):

| Fixup | What it patches | Range |
|---|---|---|
| `Arm64Adrp` | `ADRP` page offset: `immlo` (bits 30–29) + `immhi` (bits 23–5) = `page(target) − page(pc)` | ±4 GiB in pages (±1M pages) |
| `Arm64LdrUoff` | `LDR`/`STR` unsigned-offset `imm12` = `(target − page(target)) / size` | `< 4096`, offset a multiple of the access size; the writer **asserts** it (with the §2.6.5 layout the `__la_symbol_ptr` is always in range) |
| `Arm64Branch26` | `B`/`BL` `imm26` = `(target − pc) / 4` | ±128 MiB |
| `Arm64Bcond19` | `B.cond`/`CBZ`/`CBNZ` `imm19` = `(target − pc) / 4` | ±1 MiB |
| `Arm64Tbz14` | `TBZ`/`TBNZ` `imm14` = `(target − pc) / 4` | ±64 KiB |
| `Arm64LdrLiteral` | `LDR (literal)` `imm19` = `(target − pc) / 4` | ±1 MiB (used in the stub helper: target is 8 bytes ahead, §2.6.6) |
| `Arm64Adr` | `ADR` `imm21` = `target − pc` | ±1 MiB (rarely needed — `ADRP` + `ADD` covers the rest) |

`MOVZ`/`MOVK` immediates need no fixup (absolute values).
The writer resolves fixups against `__TEXT.vmaddr + offset`
for code and `__DATA.vmaddr + offset` for data, exactly as
`finish_macos` does for x86-64 (§2.5.8).

#### 2.6.4 Mach-O arm64 format differences vs x86-64

Page size is **`0x4000` (16 KiB)** on arm64 — the one change
that propagates everywhere: every segment file offset and
virtual address is a multiple of `0x4000`, and `__text` starts
at file offset `0x4000`, not `0x1000`. `__TEXT` vmaddr stays
`0x100000000` and `__PAGEZERO` vmsize stays `0x100000000`
(4 GiB), the same as x86-64.

| Piece | arm64 value | x86-64 value (§2.5.2) |
|---|---|---|
| Header magic | `MH_MAGIC_64 = 0xFEEDFACF` (same bytes `CF FA ED FE`) | Same |
| `cputype` | **`CPU_TYPE_ARM64 = 0x0100000C`** — verified from `loader.h` / `machine.h` (`CPU_TYPE_ARM64 = CPU_TYPE_ARM \| 0xC`); a real arm64 header starts `CF FA ED FE 0C 00 00 01` | `CPU_TYPE_X86_64 = 0x01000007` |
| `cpusubtype` | **`CPU_SUBTYPE_ARM64_ALL = 0`** — verified (LLD sets `cpuSubtype = CPU_SUBTYPE_ARM64_ALL`; `loader.h` defines it as `0`) | `CPU_SUBTYPE_X86_64_ALL = 3` |
| `filetype` | `MH_EXECUTE = 2` (same) | Same |
| `flags` | `MH_NOUNDEFS (0x1) \| MH_DYLDLINK (0x4) \| MH_TWOLEVEL (0x80) \| MH_PIE (0x200000)` = `0x00200085` (same — the binary is dynamically linked, position-independent, no undefined symbols outside its imports) | Same |
| `reserved` | `0` | Same |
| Page size | `0x4000` | `0x1000` |

Load commands (in file order — the same order as §2.5.2,
with the three differences below):

| Load command | Value | Purpose |
|---|---|---|
| `LC_SEGMENT_64` (`0x19`) | `__PAGEZERO` | See §2.6.5 |
| `LC_SEGMENT_64` (`0x19`) | `__TEXT` | Code + read-only data |
| `LC_SEGMENT_64` (`0x19`) | `__DATA` | Writable data + lazy symbol pointers |
| `LC_SEGMENT_64` (`0x19`) | `__LINKEDIT` | Symbol tables, dyld info, signature |
| `LC_DYLD_INFO_ONLY` (`0x80000022`) | `dyld_info_command`, 48 bytes | Rebase / bind / lazy-bind streams + export trie (§2.6.6) — classic opcode streams, **not** chained fixups (still accepted by dyld on Darwin 25.6 / macOS 26; ld64's default is chained fixups from deployment target macOS 12, but v1 keeps the classic streams, as on Intel) |
| `LC_SYMTAB` (`0x2`) | `symtab_command` | Local + external symbols (§2.6.7) |
| `LC_DYSYMTAB` (`0xb`) | `dysymtab_command` | Indirect symbol table for stubs / symbol pointers (§2.6.7) |
| `LC_LOAD_DYLINKER` (`0xe`) | `/usr/lib/dyld` | The dynamic linker the kernel maps first |
| `LC_LOAD_DYLIB` (`0xc`) | `/usr/lib/libSystem.B.dylib` | The only dylib imported (ordinal 1) |
| `LC_BUILD_VERSION` (`0x32`) | platform `1` (macOS), minos `11.0`, sdk `0`, `ntools 0`, `cmdsize 24` | §2.6.9 — **replaces** `LC_VERSION_MIN_MACOSX` (see below) |
| `LC_UUID` (`0x1b`) | 16-byte UUID, computed deterministically from the file's other bytes (e.g. the first 16 bytes of the SHA-256 of the file with the UUID field zeroed — the exact derivation is an implementer detail; dyld requires presence, not a particular value) | **New, required** — see below |
| `LC_MAIN` (`0x80000028`) | `entryoff`, `stacksize 0` | Entry point (§2.6.11) |
| `LC_CODE_SIGNATURE` (`0x1d`) | `dataoff` / `datasize` | Ad-hoc signature slot (§2.6.8) |

Three differences from §2.5.2, each decided with evidence:

1. **`LC_BUILD_VERSION` instead of `LC_VERSION_MIN_MACOSX`.**
   The arm64 minimum is 11.0 (§2.6.9); `LC_BUILD_VERSION` is
   what linkers write when the minimum is ≥ 10.14, and it is
   the only version command modern ld64 emits for arm64.
   Emitting both is rejected by the kernel since 10.15, so
   emit exactly one. `sdk = 0` for the same reason as §2.5.7
   (Ferra links against no SDK — do not invent one).
2. **`LC_UUID` is required.** dyld on macOS 26+ refuses an
   arm64 main executable without one (`dyld: missing LC_UUID
   load command`, abort trap — xgo PR #385, Go issue #68678;
   dyld's `Policy::enforceHasUUID` / `MachOFile::enforceFormat`
   in the published dyld sources). The x86-64 step deliberately
   omits it (§2.5.2); the arm64 step must emit it. The UUID is
   computed after every other byte is final, like the
   signature — it is a hash of content, not a random value, so
   two builds of the same input produce the same binary.
   **Implemented 2026-12-10 (§9 Q11(m)):** the UUID is the
   first 16 bytes of the SHA-256 of bytes `[0..codeLimit)`
   with the UUID field zeroed (the signature lies at
   `codeLimit`, outside the hashed range); the signature is
   computed after the UUID, so two builds of the same input
   are byte-identical.
3. **The dyld checks are stricter on arm64.** The published
   dyld sources (`Policy.cpp`, `MachOAnalyzer.cpp`) show dyld
   requires a platform load command (`LC_BUILD_VERSION` with
   platform macOS — `validMachOForArchAndPlatform` refuses a
   file without one) and at least one `LC_LOAD_DYLIB` (spring
   2025 SDK epoch). Both are in the table above. Whether dyld
   also requires `LC_SYMTAB` / `LC_DYSYMTAB` /
   `LC_DYLD_EXPORTS_TRIE` on arm64 is **unverified** — the
   design emits the same set as Intel (§2.6.7), which is the
   safer choice (§9 Q11(l)).

Deliberately **not** emitted: `LC_VERSION_MIN_MACOSX` (see
1), `LC_DYLD_CHAINED_FIXUPS` + `LC_DYLD_EXPORTS_TRIE` (the
modern chained-fixups scheme — rejected for v1: it needs a
second fixup encoding for no benefit on an 11.0 arm64 target;
the classic `LC_DYLD_INFO_ONLY` opcode streams are what
`-no_fixup_chains` produces and are still accepted),
`LC_FUNCTION_STARTS`, `LC_DATA_IN_CODE`, `LC_RPATH` (no
`@rpath` libraries).

#### 2.6.5 Segment and section layout (arm64)

All segments are page-aligned in both file offset and virtual
address, with the arm64 page size `0x4000`. `__TEXT` starts at
`vmaddr 0x100000000` with `fileoff 0x4000` (the 32-byte header
+ load commands occupy the first page), so a file offset
inside `__TEXT` maps onto `vmaddr − 0x100000000 + 0x4000` —
**not** the 1:1 identity of §2.5.3. The writer must not assume
`fileoff == vmaddr − 0x100000000`; `LC_MAIN.entryoff` is a
`__TEXT` file offset, and the fixup resolver (§2.6.3) works in
virtual addresses.

| Segment | vmaddr | fileoff | maxprot / initprot | Contents |
|---|---|---|---|---|
| `__PAGEZERO` | `0x0` | `0` | `0 / 0` | `vmsize 0x100000000` (4 GiB), `filesize 0`. Same guard reservation as §2.5.3. |
| `__TEXT` | `0x100000000` | `0` | `5 (R-X) / 5` | Header + load commands (first `0x4000` bytes), then sections (table below). `filesize == vmsize` (no zero-fill tail). |
| `__DATA` | next `0x4000` page after `__TEXT` | next `0x4000` page after `__TEXT` in the file | `3 (RW-) / 3` | `__data` (`__dyld_private` word + writable quads) + `__la_symbol_ptr` (lazy symbol pointers) + `__got` (one non-lazy slot for `dyld_stub_binder`). |
| `__LINKEDIT` | next `0x4000` page after `__DATA` | next `0x4000` page after `__DATA` in the file | `7 / 1` (max R-W-X, init R--) — **assumption**, same as §9 Q10(g) | Rebase/bind/lazy-bind/export streams, symbol table, string table, UUID, code signature. Read-only at runtime. |

Sections (each `section_64` is 80 bytes, as on Intel):

| Section | Segment | Flags | Contents |
|---|---|---|---|
| `__text` | `__TEXT` | `S_REGULAR (0x0)`, `S_ATTR_PURE_INSTRUCTIONS \| S_ATTR_SOME_INSTRUCTIONS (0x80000400)` | All emitted code, starting with the LC_MAIN entry point (`ferra_macos_entry_arm64`, §2.6.11). `align 2^2` (4-byte — arm64 instructions are 4 bytes; the x86-64 `align 2^4` is not needed). |
| `__stubs` | `__TEXT` | `S_SYMBOL_STUBS (0x8)`, `S_ATTR_PURE_INSTRUCTIONS \| S_ATTR_SOME_INSTRUCTIONS` | One **12-byte** stub per imported function (§2.6.6). `reserved1` = stub size (12), `reserved2` = number of stubs. |
| `__stub_helper` | `__TEXT` | `S_REGULAR (0x0)` | A 24-byte shared header followed by one 12-byte entry per imported function (§2.6.6). |
| `__const` | `__TEXT` | `S_REGULAR (0x0)` | `.rodata`: length-prefixed Ferra strings + constants. Read-only. Same as §2.5.3 — **not** `__cstring`. |
| `__data` | `__DATA` | `S_REGULAR (0x0)` | The 8-byte `__dyld_private` word (zero, written by dyld at first lazy bind) first, then the writable quads: `ferra_argc`, `ferra_argv`, `ferra_freelist`, `ferra_freecount`, `ferra_arena_cur`, `ferra_arena_end`, `ferra_alloc_lock` (56 bytes, same names and order as the ELF `build_rodata` tail in `elf.rs`). Total `__data` size is 64 bytes. On arm64 the first word is named `__dyld_private` (LLD's arm64 name for the slot Intel calls `imageLoaderCache`) — it is the same 8-byte zero word, not a different object. |
| `__la_symbol_ptr` | `__DATA` | `S_LAZY_SYMBOL_POINTERS (0x7)` | One 8-byte slot per imported function, initially pointing at its `__stub_helper` entry, patched by dyld on first call. `reserved1` = index of the first slot in the indirect symbol table. |
| `__got` | `__DATA` | `S_NON_LAZY_SYMBOL_POINTERS (0x6)` | Exactly one 8-byte slot, holding `dyld_stub_binder` after the (non-lazy) bind stream runs at load time; initially 0. The `__stub_helper` header jumps through this slot. `reserved1` = its index in the indirect symbol table. |
| `__unwind_info` | `__TEXT` | `S_REGULAR (0x0)` | **Omitted in v1 (§9 Q11(i), assumption):** same decision as §2.5.3 — clang always emits compact unwind info, but dyld does not require it to launch a main executable; Ferra has no exceptions and no unwinder. Emit a minimal valid `__unwind_info` if a real-Mac test shows the binary is rejected without it. Do not emit `__eh_frame`. |

There **is** a `__got` section — exactly one non-lazy slot,
for `dyld_stub_binder` (see §2.6.6). No `__nl_symbol_ptr`
section: the only non-lazy symbol pointer is that one `__got`
slot. No `__DATA_CONST`: nothing in Ferra needs
read-only-after-relocation data. (Same as §2.5.3.)

#### 2.6.6 Dyld info, stubs, and how a call reaches libSystem (arm64)

The dyld-info streams have the same shape as §2.5.4: the
rebase stream covers exactly the `__la_symbol_ptr` slots; the
bind stream is exactly one entry — `dyld_stub_binder` (no
leading underscore) into the `__got` slot, ordinal 1; the
weak-bind stream is a single `DONE` byte; the lazy-bind stream
has one `DONE`-terminated block per import, and the set of
symbol names it binds is **exactly** the §4.5.1 import list
(all with leading underscores); the export trie contains
`_main`. The rebase/bind opcodes are the same classic
`LC_DYLD_INFO_ONLY` opcodes as on Intel — the architecture
does not change the stream format, only the addresses in it.

**The `__stubs` slot (12 bytes).** Verified from LLD's
`MachO/Arch/ARM64.cpp` (`writeStub`, D88629) and cross-checked
with capstone:

```
adrp x16, __la_symbol_ptr@page     ; 0x90000010 pattern
ldr  x16, [x16, __la_symbol_ptr@pageoff] ; 0xF9400210 pattern
br   x16                            ; 0xD61F0200
```

Concretely, for the first stub (slot at `__stubs` + 0,
pointing at `__la_symbol_ptr` + 0): `90 00 00 90` /
`10 02 40 F9` / `00 02 1F D6` in file bytes (little-endian
words `0x90000010`, `0xF9400210`, `0xD61F0200` — the
`@page`/`@pageoff` immediates are filled by the
`Arm64Adrp`/`Arm64LdrUoff` fixups in §2.6.3). `reserved1` =
12, `reserved2` = stub count. The stub uses `x16` — the
AAPCS64 veneer scratch register — which is why Ferra code
must never hold a live value in `x16` across a call (§2.6.2).

**The `__stub_helper` (24-byte header + 12-byte entries).**
Verified from the same LLD source (`writeStubHelperHeader` /
`writeStubHelperEntry`) and cross-checked with capstone:

Header (24 bytes):

```
adrp x17, __dyld_private@page      ; 0x90000011 pattern
add  x17, x17, __dyld_private@pageoff ; 0x91000231 pattern
stp  x16, x17, [sp, #-16]!         ; 0xA9BF47F0
adrp x16, dyld_stub_binder@page    ; 0x90000010 pattern
ldr  x16, [x16, dyld_stub_binder@pageoff] ; 0xF9400210 pattern
br   x16                            ; 0xD61F0200
```

Entry (12 bytes, one per import):

```
ldr w16, <lazy-bind offset literal> ; 0x18000050 pattern
b   <stub-helper header>            ; 0x14000000 pattern
.long <lazy-bind offset>            ; the literal itself
```

**Corrected 2026-12-10:** the `ldr w16` literal is **8
bytes ahead** of the `ldr` instruction — i.e. the word
immediately after the following `b` — so the instruction is
`ldr w16, #8` (`0x18000050`), not `#20` as the first draft
said. The entry is 12 bytes total: `ldr` (4) + `b` (4) +
literal (4). The `__dyld_private` word the header loads is
the 8-byte zero word at the start of `__DATA.__data`
(§2.6.5) — LLD's arm64 name for the slot Intel calls
`imageLoaderCache`. `dyld_stub_binder` is bound non-lazily
into the single `__got` slot (§2.6.5), exactly as on Intel.

**Call path.** Ferra code calls an import with `bl <stub>`
(the arm64 analogue of `mac_call`'s plain `call` to a
`__stubs` slot). The stub loads the `__la_symbol_ptr` slot
and branches to it. On the first call the slot points at the
import's `__stub_helper` entry, which loads the lazy-bind
offset into `w16`, pushes `x16`/`x17` (the stub address and
the `__dyld_private` word) and jumps through the `__got`
slot to `dyld_stub_binder`; dyld binds the symbol and patches
the `__la_symbol_ptr` slot. Later calls go straight from the
stub to the bound function. `x16` is clobbered by every stub
call; `x17` is clobbered by the stub-helper path only.

#### 2.6.7 Symbol tables (arm64)

Same shape as §2.5.5: `LC_SYMTAB` has one defined `_main`
entry (`N_SECT | N_EXT`, `__text`, value = entry address)
and one undefined entry per import plus one undefined
`dyld_stub_binder` entry (`n_desc (1<<8)|0x00`, non-lazy);
`LC_DYSYMTAB`'s indirect table maps every `__stubs` slot and
every `__la_symbol_ptr` slot to the matching symtab index, in
order, followed by the `__got` slot's index; `nindirectsyms`
is the entry count (43 = 21 stubs + 21 lazy pointers + 1 got
slot, as on Intel). Nothing about the symbol-table format is
architecture-dependent; only the addresses in it change.

#### 2.6.8 Code signature (arm64)

Ad-hoc signing is **required** on arm64: AMFI kills unsigned
arm64 binaries outright, unlike Intel, where an unsigned
binary runs. The signature is computed last, after every
other byte (including the `LC_UUID`) is final, exactly as on
Intel (§2.5.6).

| Piece | arm64 value | x86-64 value (§2.5.6) |
|---|---|---|
| CodeDirectory version | **`0x20400`** (`CS_SUPPORTSEXECSEG`) | `0x20200` |
| CodeDirectory flags | **`0x20002`** (`CS_ADHOC (0x2) \| CS_LINKER_SIGNED (0x20000)`) | `0x2` (`CS_ADHOC` only) |
| CodeDirectory header size | **88 bytes** (`13*4 + 4 + 4*8`) | 52 bytes |
| `identOffset` | **88** (identifier first, then hashes) | `52 + 32·nCodeSlots` (hashes first) |
| `hashOffset` | `88 + len(identifier) + 1` | `52` |
| Hash type | SHA-256 (same) | SHA-256 |
| Code-signing page size | **4096** (`pageSize` 12 — the code-signing page stays 4 KiB even though VM pages are 16 KiB) | 4096 |
| `execSegBase` / `execSegLimit` | `__TEXT` file offset / `__TEXT` size | Not present (0x20200 has no exec-seg fields) |
| `execSegFlags` | **`1`** (`CS_EXECSEG_MAIN_BINARY`) | Not present |
| SuperBlob header | 20 bytes, magic `0xFADE0CC0` (same) | 20 bytes |
| Field endianness | Big-endian (same) | Big-endian |

The 0x20400 layout is verified from two independent sources
that agree exactly: Go's `cmd/internal/codesign` (ad-hoc
signing "uses the same ad-hoc signing algorithm as the Darwin
linker": version `0x20400`, flags `0x20002`, 88-byte header,
ident-first layout) and LLD's `CodeSigningTypes.h` (same
version, flags and layout). A differing data point is noted:
the minicompiler M11 spec says flags = `CS_ADHOC` (2) only.
The design follows Go/LLD (linker-signed) — `codesign -dvvv`
on a real Mac is the check that settles it (§7.7).

**Corrected 2026-12-10 (§9 Q10(c)):** the macOS 26 AMFI note
in Q10(c) is not supported. macOS 26 does **not** refuse
ad-hoc-signed arm64 binaries via AMFI — an Eclectic Light
test on Tahoe 26.6.1 shows an ad-hoc-signed app launches
once quarantine is removed (or via Open Anyway / Developer
Tools); what macOS 26 changed is that `LC_UUID` is required
(§2.6.4) and Gatekeeper quarantine handling is stricter
(`spctl --master-disable` no longer supported). Ad-hoc
signing remains sufficient for AMFI. Developer ID +
notarisation is still needed for distribution, and is still
out of scope (§6.1).

#### 2.6.9 Minimum macOS version: 11.0

- Emit `LC_BUILD_VERSION` with `platform = 1`
  (`PLATFORM_MACOS`), `minos = 11.0` (encoded `0x000B0000`:
  major 11 << 16), `sdk = 0`, `ntools = 0`, `cmdsize = 24`
  (see §2.6.4).
- Justification: 11.0 (Big Sur, 2020) is the first macOS that
  runs on arm64 — arm64 Macs do not exist before it (rustc
  book: minimum supported macOS is 10.12 for x86-64 and 11.0
  for arm64). Every libSystem symbol in §4.5 has existed since
  long before it. Nothing in this design needs a newer OS. A
  higher minimum (12.0+) would buy nothing and would imply
  the chained-fixups default the design deliberately avoids
  (§2.6.4).
- Honest caveat (same as §2.5.7): macOS does **not** enforce
  this field as a runtime gate. 11.0 is a declaration of intent
  and a compatibility statement; the real compatibility gate
  is the symbol set in §4.5. What macOS **does** enforce on
  arm64 is the presence of `LC_BUILD_VERSION` itself
  (§2.6.4) and of `LC_UUID`.

#### 2.6.10 Emitter shape (arm64)

- `OsTarget` gains `MacOSAarch64`; `Emitter` gains
  `is_macos_arm64()` beside `is_macos()`; new entry point
  `elf::emit_macos_arm64(prog)` beside `emit_macos` (the file
  is `elf.rs` by history — the Mach-O writer lives there too
  in v1, exactly as `write_pe` does; a rename to `emitter.rs`
  is out of scope). **Corrected 2026-12-10:** the arm64
  entry point is `arm64_macho::emit_macos_arm64` in a new
  `src/arm64_macho.rs`, not in `elf.rs` — `elf.rs` is owned
  by the parallel coordinators and must not be touched by
  this phase. The CLI target is `Target::MacOSAarch64` in
  `src/main.rs` (`is_macos()` covers both macOS targets,
  `is_macos_arm64()` only the arm64 one); the AArch64
  encoder lives in `src/arm64.rs` and the IR emitter +
  runtime in `src/arm64_emit.rs` (phases 2–3), not inline in
  `elf.rs`.
- New AArch64 encoder: `emit_a64_*` helpers in `elf.rs` (or a
  new `src/a64.rs` if the implementer prefers — the x86-64
  encoder lives inline in `elf.rs`, and the arm64 encoder
  should follow the same home unless it grows past it). The
  encoder emits the §2.6.3 forms and nothing else; the
  `Arm64Adrp` / `Arm64LdrUoff` / `Arm64Branch26` /
  `Arm64Bcond19` / `Arm64Tbz14` / `Arm64LdrLiteral` /
  `Arm64Adr` fixups are resolved in `finish_macos_arm64`,
  mirroring `finish_macos` / `resolve_fixups_macos`.
- `finish()` branches a fourth way: arm64 resolves fixups
  against `__TEXT.vmaddr + offset` for code and
  `__DATA.vmaddr + offset` for data (with the `0x4000`
  file-offset shift of §2.6.5 — **not** the 1:1 identity of
  §2.5.3), resolves `Target::Import(name)` to the `__stubs`
  slot address, and calls `write_macho_arm64(code, rodata,
  stubs, stub_helper, la_symbol_ptr, dyld_info, symtab,
  uuid, signature)`.
- `write_macho_arm64` builds the complete file from the same
  `.text` + `.rodata` buffers the ELF/PE writers consume,
  plus the Mach-O-only tables. The UUID is computed after
  every other byte is final, and the signature is computed
  last, after the UUID (§2.6.4, §2.6.8).
- The code generator gains an arm64 arm beside every x86-64
  `emit_*` site: `emit_fn`, `emit_instr`, `emit_bin`, the
  string/hashmap/enum helpers. The IR, type checker and borrow
  checker do not change (§2.2). The runtime helpers branch on
  `self.target` at the OS-primitive site only, exactly as the
  Windows/macOS-Intel helpers do (§5.1).
- Constants (in `elf.rs`, beside the `MAC_*` constants):
  `MAC64_TEXT_VADDR = 0x1_0000_0000`,
  `MAC64_PAGE = 0x4000`, `MAC64_TEXT_OFF = 0x4000`,
  `MAC64_PAGEZERO_SIZE = 0x1_0000_0000`,
  `MAC64_CPU_TYPE = 0x0100000C`, `MAC64_CPU_SUBTYPE = 0`.

#### 2.6.11 The arm64 entry point (`LC_MAIN`)

Verified from Apple's published dyld source
(`dyldStartup.s`, arm64 `LC_MAIN` case, and `start_glue.s`,
same commit as the x86-64 reading in §9 Q10(a)).

- dyld enters the `LC_MAIN` entry point as an **AAPCS64 call**:
  `x0 = argc`, `x1 = argv`, `x2 = envp`, `x3 = apple`,
  `lr = _start` (dyld's `_start` in libdyld, which calls
  `_exit` with the return value in `x0` when `main` returns),
  **SP 16-byte aligned**. The kernel's initial stack is
  `[mh][argc][argv…][NULL][envp…][NULL][apple…][NULL][strings]`
  with SP pointing at `mh`; dyld forces alignment (`mov x28,
  sp; and sp, x28, #~15`), pushes a terminating frame (`stp
  x1, x0, [sp, #-16]!`; `mov fp, sp`), then loads argc from
  `[x28, #8]`, argv as `x28 + 16`, envp by skipping `argc`
  pointers plus the NULL, and walks envp to NULL into `x3`
  (apple) before `br x16` to the entry point. (Contrast
  x86-64 §4.6: dyld pushes one word onto a 16-aligned stack,
  so `rsp % 16 == 8` at entry and the entry must `push %rbp`
  first.)
- **No stack adjustment is needed before calling `main`.**
  SP is already 16-aligned at entry, and the Ferra entry
  (`ferra_macos_entry_arm64`, the arm64 analogue of
  `ferra_macos_entry`) can set up its frame (`stp x29, x30,
  [sp, #-16]!`; `mov x29, sp`) and call the Ferra `main`
  directly. The entry saves `x0`–`x3` into the writable
  `__data` quads (`ferra_argc`, `ferra_argv` — §2.6.5) exactly
  as the Intel entry saves `rdi`/`rsi`, then runs the program
  and returns the exit code in `x0`; dyld's `_start` calls
  `_exit` with it (`start_glue.s`: `bl _exit`, result already
  in `x0`).
- The entry point is the first code in `__text`
  (`LC_MAIN.entryoff` points at it, `stacksize` 0), as on
  Intel (§2.5.2).

#### 2.6.12 Runtime mapping differences (arm64)

The same libSystem imports (§4.5.1, minus `_nanosleep` /
`_sched_yield`, plus `_clock_gettime` since v4.11 — 23 total) apply unchanged —
same names, same signatures, same flag constants. The flag
constants are architecture-independent Darwin headers
(`O_CREAT 512 = 0x200`, `MAP_PRIVATE | MAP_ANON = 4098 =
2 | 0x1000`, same as the x86-64 §4.5.1 values; verified
2026-12-10 against the xnu constant table via the oskalang
research page). `pthread_mutex_t` is 64 bytes and
`pthread_cond_t` is 48 bytes on arm64 macOS, as on Intel —
the sizes come from the architecture-independent
`sys/_pthread/_pthread_types.h` (`__PTHREAD_MUTEX_SIZE__` 56
+ 8-byte signature, `__PTHREAD_COND_SIZE__` 40 + 8-byte
signature), corroborated by a third-party survey (64 on
macOS, 48 on macOS). The pointer-indirection lock layout
(§4.5.3) carries over unchanged. Explicit 8 MiB thread
stacks via `_pthread_attr_setstacksize` (§4.5.2) carry over
unchanged.

Two calling-convention traps are arm64-only:

1. **`_open`'s variadic `mode` goes on the stack, not in
   `x2`.** The Apple ARM64 ABI puts variadic arguments in
   8-byte stack slots even when registers are free (fixed
   arguments still go in `x0`–`x7`). `_open(path, oflag,
   mode)` is declared variadic (`open(const char *, int,
   ...)`), so `mode` — the third argument — must be passed
   in a stack slot. The x86-64 design passes `mode` as the
   third register argument; that is **wrong** on arm64. The
   arm64 `_open` helper is:
   ```
   str x2, [sp, #-16]!   ; push mode (16 bytes keeps SP aligned)
   bl  <_open stub>
   add sp, sp, #16       ; pop mode
   sxtw x0, w0           ; int result (see trap 2)
   ```
   `_open` is the only variadic function in the imports —
   every other import is fixed-argument.
2. **Integer results need `sxtw x0, w0` after the call.**
   The Apple ARM64 ABI leaves bits 32–63 of `x0`
   unspecified for an `int` result — the caller must
   sign-extend. Every import whose C return type is `int`
   needs it: `_open`, `_close`, `_chmod`, `_munmap`, and all
   the `_pthread_*` functions (`_pthread_create`,
   `_pthread_join`, `_pthread_mutex_init/lock/unlock/destroy`,
   `_pthread_cond_init/wait/signal/broadcast/destroy`,
   `_pthread_attr_init/setstacksize/destroy`). The 64-bit
   returns need no extension: `_mmap` (pointer), `_read` /
   `_write` (`ssize_t`).

Two non-traps, recorded so the implementer does not chase
them:

- The `$INODE64` suffix exists only on x86-64. arm64 macOS
  defines `__DARWIN_ONLY_64_BIT_INO_T = 1`, so there is no
  suffix to add — and it is moot anyway: none of the
  imports takes a `stat` struct (`fstat`/`readdir` are not
  imported).
- `__unwind_info` is omitted in v1 (§2.6.5), as on Intel.

**Allocator lock (added 2026-12-10, docs/design/NET.md §7 Q16).**
`ferra_alloc` / `ferra_free` run under a `ferra_alloc_lock`
spinlock word (0 = free, the seventh writable quad in
`__data`, §2.6.5) — the same lock the x86-64 macOS arm uses,
adapted to AArch64: acquire is an `LDAXR`/`STXR`
exclusive-monitor loop (`yield` while contended, the
counterpart of x86 `pause`), release is a single `STLR` of
zero. The lock guards the arena bump pointer, the freelist,
and the `_mmap`/`_munmap` paths, so two threads allocating
at once cannot hand out overlapping blocks. A plain spinlock
(rather than a `pthread_mutex_t`) because the mutex needs a
heap object and one-time init, which cannot run before the
first allocation; hold times are a few instructions (one
`_mmap` at most). The null check and the arena-block check
in `ferra_free` run before the lock is taken, so freeing
null or an arena block never contends. Structural
verification only (capstone decode + Mach-O parse, §7.7) —
no execution on a real Mac.

## 3. Code generation: what changes and what does not

### 3.1 The internal ABI does not change

Ferra functions keep the System V calling convention on every
target: arguments in `rdi, rsi, rdx, rcx, r8, r9`, the rest on the
stack; return value in `rax`; callee-saved registers are the
caller's problem exactly as today. The runtime helpers keep their
System V signatures (`ferra_alloc(size in %rdi) -> %rax`, ...).
Only the calls **out to the OS** use the Windows x64 calling
convention (arguments in `rcx, rdx, r8, r9`, 32 bytes of shadow
space, 16-byte stack alignment before the call). On macOS there
is no such switch at all: libSystem functions are called with
the same System V convention the Ferra code already uses
(§4.5) — the macOS boundary costs a stub jump, not a register
shuffle.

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
`shell32.dll` and the `std::net` Winsock calls from
`ws2_32.dll` (2026-12-17, docs/design/NET.md §1.9):

| Linux primitive (today) | Windows replacement | Notes |
|---|---|---|
| `mmap` (anon, RW) | `VirtualAlloc(NULL, size, MEM_COMMIT\|MEM_RESERVE, PAGE_READWRITE)` | Page-rounded already; returns NULL (not a negative errno) on failure → null check, not a sign check |
| `munmap` | `VirtualFree(base, 0, MEM_RELEASE)` | `MEM_RELEASE` frees the whole region; size must be 0 |
| `write(fd, buf, len)` | `GetStdHandle(STD_OUTPUT_HANDLE/-11 or STD_ERROR_HANDLE/-12)` + `WriteFile(handle, buf, len, &written, NULL)` | `WriteFile`'s `lpNumberOfBytesWritten` needs a writable scratch dword (a stack slot); partial writes are ignored, as today |
| `open` / `read` / `close` | `CreateFileA(path, GENERIC_READ/WRITE, 0, NULL, OPEN_EXISTING/CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL)` + `ReadFile` / `WriteFile` + `CloseHandle` | `CreateFileA` returns `INVALID_HANDLE_VALUE` (-1) on failure; `ReadFile` returning 0 bytes = EOF |
| `clock_gettime(CLOCK_REALTIME)` / `CLOCK_MONOTONIC` (v4.11, `std::time`) | `GetSystemTimeAsFileTime(&ft)` / `QueryPerformanceCounter` + `QueryPerformanceFrequency` | Wall clock: FILETIME 100 ns ticks since 1601 minus the 116444736000000000 epoch offset (×100 for nanoseconds, so 100 ns resolution). Monotonic: counter scaled as `(counter/freq)*10^9 + (counter%freq)*10^9/freq` |
| `std::io` fd APIs + stdin (v4.11) | fds 0/1/2 = `GetStdHandle(-10-fd)`; other fds are the `HANDLE` itself (low 32 bits) from `CreateFileA(..., FILE_SHARE_READ\|WRITE, ...)` | `ReadFile` pipe EOF fails with `ERROR_BROKEN_PIPE` (109) / `ERROR_HANDLE_EOF` (38) — translated to 0 bytes via `GetLastError`, or `read_all` never ends on piped stdin. `close_fd(0\|1\|2)` is `Ok` without closing the std handle. Share-RW because a `BufWriter` handle stays open (no drop-close) while the same path is opened for reading |
| `chmod(path, 0755)` | — (no-op) | Windows has no executable bit; `set_executable` returns `Ok(())` unconditionally |
| `clone` (+ 8 MiB stack) | `CreateThread(NULL, 0, trampoline, param_block, 0, NULL)` | Windows manages the thread stack (default 1 MiB, grows on demand); the param block is one `ferra_alloc` holding `[fn_ptr][arg][handle]`, freed by the trampoline |
| spinlock (`lock xchg`) | `AcquireSRWLockExclusive` / `ReleaseSRWLockExclusive` | The lock word IS an SRWLOCK (8 bytes, zero-initialised — the same layout as the spinlock word), so a contended mutex blocks in the OS instead of spinning. The channel boxes share this lock because `SleepConditionVariableSRW` needs an SRWLOCK |
| `futex(FUTEX_WAIT)` | `SleepConditionVariableSRW(cond, lock, INFINITE, 0)` | The caller MUST hold the SRWLOCK when calling it — it releases the lock atomically, waits, and re-acquires it on wake. The channel code therefore holds the box lock across the wait on Windows (and resumes at a `cs_check` / `cr_check` label, not the loop head, which would re-lock). The caller loops and re-checks under the lock, exactly as with `EAGAIN` |
| `futex(FUTEX_WAKE, 1)` | `WakeConditionVariable(cond)` | |
| `futex(FUTEX_WAKE, INT_MAX)` | `WakeAllConditionVariable(cond)` | Used on receiver drop: several senders may be blocked, and no further `recv` will ever wake them |
| `exit_group(code)` | `ExitProcess(code)` | Ends the whole process including all threads, same policy as `exit_group` |
| `exit(code)` (thread) | `ExitThread(0)` | Ends just the calling thread |
| argv from the initial stack | `GetCommandLineW()` + `CommandLineToArgvW(cmdline, &argc)` + `WideCharToMultiByte(CP_UTF8, ...)` per argument | Parses exactly per MSVC rules (quotes, backslashes); UTF-16 → UTF-8 so `std::env::args()` returns UTF-8 strings. The `argvW` array is freed with `LocalFree` |
| `std::net` socket syscalls (2026-12-17) | Winsock 2 (`ws2_32.dll`): lazy once-only `WSAStartup(2.2)` under an SRWLOCK, then `socket`/`bind`/`listen`/`accept`/`connect`/`send`/`recv`/`sendto`/`recvfrom`/`closesocket`/`shutdown`/`setsockopt`/`ioctlsocket`/`getsockname`/`WSAGetLastError`, `WSADuplicateSocketW` + `WSASocketW` for `try_clone` | Same Ferra API, box layout and error strings as Linux; `AF_INET6` = 23, `SOL_SOCKET` = 0xFFFF, timeouts are a `DWORD` of ms, non-blocking is `FIONBIO`, TCP bind uses `SO_EXCLUSIVEADDRUSE` (Windows `SO_REUSEADDR` would allow duplicate binds). Full mapping + limits: docs/design/NET.md §1.9. Structural/disassembly verified only — no Wine/real-Windows execution yet |

`SleepConditionVariableSRW` / `WakeConditionVariable` /
`WakeAllConditionVariable` and the SRWLOCK functions need
Windows Vista+ — below the Windows 10/11 target. They were
chosen over `WaitOnAddress` / `WakeByAddressSingle` /
`WakeByAddressAll` (the first design) because Wine 9.0 does not
implement the `WaitOnAddress` family at all, while condition
variables work on real Windows and under Wine. The only
other DLLs imported are `shell32.dll` (argv) and
`ws2_32.dll` (`std::net`, above).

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
  same documented leak of queued values on abandon (docs/design/V1.3.md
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

## 4.5 Runtime mapping: Linux syscall → macOS libSystem call

All symbols are from `/usr/lib/libSystem.B.dylib` (the only
dylib imported), and all carry the Mach-O leading underscore.
There are no stable macOS syscall numbers — they are not a
public ABI — so the runtime calls libSystem functions, never
`syscall` directly. Every call is System V (§3.1): arguments
in `rdi, rsi, rdx, rcx, r8, r9`, return in `rax`, via the
`__stubs` slot for that symbol (§2.5.4). Failure conventions
differ from Linux syscalls and from each other — the table
states each one, because the Linux code checks "negative
return" and that check is wrong for most of these.

### 4.5.1 Imported functions (fixed list, always emitted whole)

| Linux primitive (today) | macOS replacement | Notes |
|---|---|---|
| `mmap` (anon, RW) | `_mmap(addr=NULL, len, PROT_READ\|PROT_WRITE, MAP_PRIVATE\|MAP_ANON, fd=-1, offset=0)` | **Decision: keep `_mmap`, do NOT switch to `_malloc`.** The Ferra allocator (`ferra_alloc` in `elf.rs`) assumes a page-rounded mapping whose size is stored 8 bytes before the returned pointer, with `ferra_free` unmapping it. `_malloc` would break that contract (malloc'd blocks have their own headers, `free` must match `malloc`, the arena packing in the RAM optimisation assumes page ownership). `_mmap` preserves the allocator logic unchanged — only the syscall becomes a libSystem call. **Constants differ from Linux and must not be reused:** `PROT_READ = 1`, `PROT_WRITE = 2`, `MAP_PRIVATE = 2`, `MAP_ANON = 0x1000` (Linux: `MAP_ANONYMOUS = 0x20`). Failure returns `MAP_FAILED = (void*)-1`, **not** NULL and not a negative errno — check `rax == -1`, then panic OOM, exactly as the Linux path checks the sign. All six arguments fit in registers (no stack argument). |
| `munmap` | `_munmap(addr, len)` | Returns `0` on success, `-1` on failure. `ferra_free` ignores failure, as today. |
| `write(fd, buf, len)` | `_write(fd, buf, len)` | Same signature and semantics as the Linux syscall, including partial writes (ignored, as today) and `-1` on failure. `ferra_write_fd` is the factored helper (§5.1): Linux `write`, Windows `GetStdHandle` + `WriteFile`, macOS `_write`. fd 1 = stdout, fd 2 = stderr, as on Linux. |
| `open` / `read` / `close` | `_open(path, flags[, mode])` + `_read(fd, buf, len)` + `_close(fd)` | Same shapes as the Linux syscalls, but **the flag constants differ:** `O_RDONLY = 0`, `O_WRONLY = 1`, `O_RDWR = 2`, `O_CREAT = 0x200` (Linux `0x40`), `O_TRUNC = 0x400` (Linux `0x200`), `O_APPEND = 0x8` (Linux `0x400`). `_open` is variadic: pass the `mode` argument (0644) only when `O_CREAT` is set, as the third register argument — a two-argument call must still leave `rdx` defined (the existing helpers already pass a mode unconditionally on Linux; keep that shape). `_open` returns `-1` on failure (not a negative errno); `_read` returns `0` at EOF, `-1` on error; `_close` returns `0` / `-1`. Same error strings as Linux/Windows (`"cannot open file"`, `"cannot read file"`, `"cannot write file"`). |
| `chmod(path, 0755)` | `_chmod(path, 0755)` | **Real call, not a no-op** — unlike Windows, macOS has a Unix permission model and `chmod(2)` exists in libSystem. `set_executable` therefore behaves exactly as on Linux. Returns `0` / `-1`; failure keeps the existing `"cannot set executable"` error. |
| `clock_gettime(CLOCK_REALTIME, &ts)` | `_clock_gettime(CLOCK_REALTIME, &ts)` | v4.2 (`std::time::unix_now`): same signature as the Linux syscall, `CLOCK_REALTIME = 0`, returns `0` / `-1`. Both macOS emitters call it via libSystem (ARM64 since v4.11, with `CLOCK_MONOTONIC = 6` for `monotonic_nanos`); Windows uses `GetSystemTimeAsFileTime` / `QueryPerformanceCounter` instead (§4.1). |
| `clone` (+ 8 MiB stack) | `_pthread_create(thread, attr, start_routine, arg)` | See §4.5.2 for the thread design. Returns `0` on success, an errno value (not `-1`) on failure — check `rax != 0`, then panic OOM. The thread id is written to `*thread` (a `pthread_t`, 8 bytes on macOS); the handle box stores it at offset 8, replacing the Linux stack pointer / Windows `HANDLE` at the same offset. |
| spinlock (`lock xchg`) | `_pthread_mutex_lock` / `_pthread_mutex_unlock` on a `pthread_mutex_t` | **Decision: `pthread_mutex_t`, NOT `os_unfair_lock`.** `os_unfair_lock` is 4 bytes and zero-initialised, which looks tempting, but it cannot pair with a condition variable — and the channel wait (§4.5.3) needs a mutex+cond pair. One primitive for both the mutex box and the channel box lock keeps the design to a single wait mechanism. `pthread_mutex_t` is 64 bytes on LP64 (`long __sig` + 56 opaque bytes, `sys/_pthread/_pthread_types.h`: `__PTHREAD_MUTEX_SIZE__ = 56`), so it **cannot live inline** in the 8-byte lock word the way the Linux spinlock and the Windows SRWLOCK do. See §4.5.3 for the pointer-indirection layout this forces. Default attributes (`NULL` attr): normal (non-recursive) mutex, which matches Ferra's non-reentrant use. Returns `0` / errno; lock/unlock failures are treated as unreachable (panic), as a spinlock failure would be. |
| `futex(FUTEX_WAIT)` | `_pthread_cond_wait(cond, mutex)` | See §4.5.3. Returns `0` / errno. The caller **must** hold the mutex — it is released atomically, waited on, and re-acquired on wake, exactly like `SleepConditionVariableSRW` on Windows. Spurious wakeups are possible, so callers loop and re-check under the lock, exactly as with `EAGAIN` on Linux. |
| `futex(FUTEX_WAKE, 1)` | `_pthread_cond_signal(cond)` | Wake one waiter. |
| `futex(FUTEX_WAKE, INT_MAX)` | `_pthread_cond_broadcast(cond)` | Wake all waiters (receiver drop: several senders may be blocked, and no further `recv` will ever wake them). |
| `exit_group(code)` | `_exit(code)` | Ends the whole process including all threads, same policy as `exit_group`. Use `_exit`, not `exit`: `_exit` does not run `atexit` handlers or flush stdio buffers — Ferra has no `atexit` handlers and does no stdio buffering, so this is the exact `exit_group` semantic. Never returns. |
| `exit(code)` (thread) | `_pthread_exit(NULL)` | Ends just the calling thread. Never returns. The trampoline calls it after storing the result and setting `done = 1`, as on Windows (`ExitThread`). |
| argv from the initial stack | LC_MAIN entry arguments (§4.6) | **No libSystem call for argv.** The sketch in the old §2.5 listed `_getenv` / `__NSGetArgv` as an option; that was wrong in one respect and unnecessary in another: the Ferra runtime never reads the environment (there is no `getenv` anywhere in `src/` — `std::env` is args only), so `_getenv` is not imported at all, and `__NSGetArgv` (a libSystem accessor returning `char***`) is only a fallback (see §4.6). |
| environ | — (not used) | Ferra has no environment-variable API. The entry point receives `envp` and ignores it, as the Linux `_start` does (it reads only argc/argv off the stack). No import, no storage. |
| thread stack size | `_pthread_attr_init` + `_pthread_attr_setstacksize(attr, 8 MiB)` + `_pthread_attr_destroy` | See §4.5.2. These three are imported only for spawn; the attr object lives on the spawning thread's stack (64 bytes: `long __sig` + 56 opaque bytes) and is destroyed after `pthread_create`. |
| thread join | `_pthread_join(thread, &retval)` | Waits for the thread, stores its `void*` return in `*retval` (the trampoline returns the Ferra result as a pointer-sized value, as on Linux where the result is read from the handle box). Returns `0` / errno. The handle box is freed by `join`, as on Linux/Windows. |
| mutex / cond creation | `_pthread_mutex_init(mutex, NULL)` / `_pthread_cond_init(cond, NULL)` | Called once, at box creation, with `NULL` attributes. Return `0` / errno; failure panics OOM (an init failure at box creation is an allocation failure in Ferra terms). No `_pthread_mutex_destroy` / `_pthread_cond_destroy` calls in v1: boxes are never destroyed today (mutex/channel boxes leak on abandon by design, docs/design/V1.3.md §5.4), so destroying the primitives would be new bookkeeping for no benefit. |

The full fixed import list (alphabetical, mirroring
`WIN_IMPORTS`): `_chmod`, `_clock_gettime`, `_close`, `_exit`,
`_mmap`, `_munmap`, `_nanosleep`, `_open`,
`_pthread_attr_destroy`, `_pthread_attr_init`,
`_pthread_attr_setstacksize`, `_pthread_cond_broadcast`,
`_pthread_cond_init`, `_pthread_cond_signal`,
`_pthread_cond_wait`, `_pthread_create`, `_pthread_exit`,
`_pthread_join`, `_pthread_mutex_init`,
`_pthread_mutex_lock`, `_pthread_mutex_trylock`,
`_pthread_mutex_unlock`, `_read`, `_sched_yield`, `_write`.
That is 25 imports, all from `libSystem.B.dylib`.
(`_malloc` / `_free` are **not** imported — see the `_mmap`
row. `_getenv` is **not** imported — see the argv row.)

### 4.5.2 Threads on macOS

- **Spawn:** `ferra_thread_spawn` allocates the same handle
  box `[done][handle][result]` as Linux/Windows, then builds a
  `pthread_attr_t` on the stack, sets its stack size to 8 MiB
  (see below), and calls `_pthread_create(&box.handle,
  &attr, ferra_thread_trampoline, param_block)`. The param
  block is one `ferra_alloc` holding `[fn_ptr][arg]`, freed by
  the trampoline, exactly as on Windows. The attr is destroyed
  after the call. On `_pthread_create` failure (non-zero
  return) the box and param block are freed and the OOM panic
  fires — the same failure policy as a Linux `clone` failure.
- **Stack size — decision: explicit 8 MiB, matching Linux.**
  The macOS pthread default stack is 512 KiB for the main
  thread's spawned threads (the commonly quoted default; the
  exact value is a libSystem default, not a Ferra choice —
  **assumption**, §9 Q10(h)).
  Silently dropping from Linux's 8 MiB to 512 KiB would turn
  working Ferra programs that recurse moderately deeply into
  stack overflows on macOS only. Passing an explicit 8 MiB via
  `_pthread_attr_setstacksize` keeps the observable behaviour
  identical across targets, at the cost of three extra imports
  and a few instructions at spawn. **Corrected 2026-12-09
  (§9 Q10(j)):** if `setstacksize` fails, the spawn **panics
  OOM** instead of falling back to a `NULL` attr — a silent
  fallback would make a later stack overflow look like a Ferra
  bug, and a smaller stack is a degraded behaviour, not an
  allocation failure to hide. **Assumption (§9 Q10(h)):** the
  512 KiB default and that an 8 MiB explicit size is honoured
  for spawned threads on Intel macOS 10.13+ are unverified on
  a real Mac.
- **Trampoline:** `ferra_thread_trampoline` is a System V
  function (`rdi` = param block — no Win64 `rcx` shuffle, no
  `win_call` prologue). It frees the block, calls the Ferra
  function with the argument in `rdi`, stores the result in
  the handle box, sets `done = 1`, and calls `_pthread_exit`
  **with the result as its argument** — so `pthread_join`'s
  `retval` is the Ferra result (the macOS join reads it from
  there, not from the handle box). It is emitted only on macOS
  (and Windows, its own trampoline), never on Linux.
- **Join:** `ferra_thread_join` calls `_pthread_join(handle,
  &retval)`, reads the result (the trampoline's return value,
  which is the Ferra result cast to `void*`), frees the box.
  There is **no** futex wait on the `done` word on macOS:
  `pthread_join` is the wait, exactly as `WaitForSingleObject`
  is on Windows. The `done` word is still written by the
  trampoline (it is part of the box layout and is read by the
  drop path), but join does not poll it.
- **Detached handles:** dropping a handle without joining
  detaches, as on Linux/Windows — on macOS that means the
  thread is simply never joined (Ferra does not call
  `_pthread_detach`; the thread's resources are reclaimed by
  the OS when it exits, and the box is freed by the drop).
  **Assumption (§9 Q10(i)):** whether an un-joined,
  un-detached thread that has exited leaks its `pthread_t`
  bookkeeping on macOS in a way that matters for
  long-running Ferra programs that spawn-and-drop many
  threads is unverified — the v1 behaviour is no-detach, as
  on Linux/Windows. If a real-Mac test shows a leak, the drop
  path should call `_pthread_detach`.

### 4.5.3 Locks and channels on macOS: the pointer-indirection layout

This is the one place macOS forces a layout change, and it is
forced by a size fact, not a design preference: a Darwin
`pthread_mutex_t` is 64 bytes and a `pthread_cond_t` is 48
bytes, while the lock word in every Ferra box is 8 bytes.
Neither fits inline. The contract is therefore:

- **Mutex box `[lock][value]`:** the 8-byte word at offset 0
  holds a **pointer** to a `pthread_mutex_t`, allocated with
  `ferra_alloc` (**128 bytes** — an arena block, deliberately
  oversized so the exact 64-byte size never matters to the
  allocator; the first draft said one page, which wastes more
  for no benefit) and
  initialised once by `_pthread_mutex_init` in
  `ferra_mutex_new`. `ferra_mutex_lock` / `ferra_mutex_unlock`
  load the pointer and call `_pthread_mutex_lock` /
  `_pthread_mutex_unlock` on it. The pointer is never NULL
  after `mutex_new` returns; a NULL there is an internal
  error, not a state a program can observe.
- **Channel box (72-byte header + ring):** the words at
  offsets 56 and 64 hold **pointers** to `pthread_cond_t`
  objects (48 bytes each, likewise `ferra_alloc`'d — 128-byte
  arena blocks — and
  `_pthread_cond_init`'d once in `ferra_channel_new`), in
  place of the Linux generation counters (`empty_seq` /
  `full_seq`) and the Windows `CONDITION_VARIABLE`s. The
  sequence counters are **not** incremented on macOS (writing
  a counter into a `pthread_cond_t` would corrupt it — the
  same rule as Windows §4.2). The channel's lock is the mutex
  box's `pthread_mutex_t`: the channel helpers call
  `ferra_mutex_lock` / `ferra_mutex_unlock`, which dereference
  the pointer, so the channel code itself does not know the
  lock is indirect.
- **Wait / wake:** `ferra_futex_wait(box, offset, expected)`
  on macOS loads the `pthread_cond_t*` at `box + offset` and
  the `pthread_mutex_t*` at `box + 0`, and calls
  `_pthread_cond_wait(cond, mutex)` — the `expected` value is
  ignored, exactly as on Windows. The caller **must** hold
  the box lock across the wait (the Windows rule, §4.1) and
  resumes at a `cs_check` / `cr_check` label, not the loop
  head, which would re-lock. `ferra_futex_wake(box, offset,
  count)` calls `_pthread_cond_signal` (`count == 1`) or
  `_pthread_cond_broadcast` (otherwise). The wait sites loop
  and re-check under the lock, so a spurious wakeup is safe.
- **Why not `__ulock_wait` / `__ulock_wake`:** they are
  private API (not in any public header, no stability promise,
  the exact equivalent of the Linux `futex` numbers macOS
  refuses to publish). The sketch in the old §2.5 already
  rejected them; this contract confirms the rejection.
  `pthread_cond_t` is the public, stable wait primitive, and
  it is what the Windows port already proved the channel code
  against (SRWLOCK + CONDITION_VARIABLE, §5.1).
- **Why not `os_unfair_lock`:** see the spinlock row in
  §4.5.1 — it cannot pair with a condition variable.
- **Cost note:** each mutex costs one extra 128-byte arena
  block (its `pthread_mutex_t` allocation) and each channel
  two extra 128-byte blocks (its two `pthread_cond_t`
  allocations), on top of the box itself. That is wasteful in
  the abstract and irrelevant in practice: Ferra already
  allocates one page per heap value for small allocations
  outside the arena, and mutexes / channels are not created
  in hot loops. Do not optimise this in v1.

## 4.6 The macOS entry point (`LC_MAIN`)

The LC_MAIN entry point is the analogue of Linux `_start` and
the Windows PE entry point, and it is a small hand-written
sequence, not a Ferra function:

```
; Entered by dyld at __TEXT.vmaddr + LC_MAIN.entryoff.
; Arguments are passed as a System V call: %rdi = argc,
; %rsi = argv, %rdx = envp, %rcx = apple — verified against
; dyld's published dyldStartup.s (§9 Q10(a), 2026-12-09).
; %rsp is NOT 16-byte aligned at entry: dyld pushes one word
; (the return address) onto a 16-aligned stack, so %rsp % 16
; == 8. The entry must therefore push %rbp (or sub $8, %rsp)
; before calling main — the first draft's claim that dyld
; enters 16-aligned was wrong.
ferra_macos_entry:
  push %rbp                  ; rsp % 16: 8 -> 0
  mov %rdi, %rax               ; argc
  store %rax -> ferra_argc     ; RIP-relative, __DATA.__data
  mov %rsi, %rax               ; argv (char**)
  store %rax -> ferra_argv
  call ferra_init_args         ; see below — macOS version
  call main                    ; System V call, as on Linux
  mov %rax, %rdi               ; exit code -> arg 1
  call ferra_exit              ; _exit: never returns
```

- **`ferra_init_args` on macOS is trivial compared to
  Windows:** there is no command-line string to parse and no
  UTF-16 to convert — `argv` is already an array of
  NUL-terminated UTF-8 (byte) strings, exactly as the Linux
  kernel provides. The macOS `ferra_init_args` therefore only
  has to do what the Linux `_start` already does implicitly:
  nothing. The entry point above stores argc/argv directly
  and `ferra_init_args` is a no-op retained for symmetry with
  the Windows shape (so `emit_program` keeps the same three
  calls: init_args, main, exit). If the implementer prefers,
  the entry may inline the two stores and omit the call — but
  the doc records the no-op helper as the contract, so the
  shape stays visible.
- **argv encoding:** arguments arrive as raw bytes, as on
  Linux (no UTF-16 conversion, no `WideCharToMultiByte`).
  `std::env::args()` returns them via `ferra_string_from_cstr`
  exactly as on Linux. A program passing invalid UTF-8 on the
  command line behaves the same on macOS and Linux.
- **envp / apple:** ignored. Ferra has no environment API.
  The entry point does not store them anywhere.
- **Stack alignment:** the entry must leave `%rsp` 16-byte
  aligned before `call main` (System V: `%rsp % 16 == 0`
  before a `call`). dyld enters with `%rsp % 16 == 8` (it
  pushes one word onto a 16-aligned stack — verified from
  `dyldStartup.s`, §9 Q10(a)); the `push %rbp` in the entry
  restores alignment, so the calls are aligned. If the entry
  ever drops the `push %rbp` frame, it must `sub $8, %rsp`
  instead — the same discipline as every other helper.
- **Entry contract — verified (§9 Q10(a), 2026-12-09):** dyld
  enters the LC_MAIN entry point as a System V call with
  argc/argv/envp/apple in `rdi/rsi/rdx/rcx`. Evidence:
  dyld's published `dyldStartup.s` x86_64 LC_MAIN case —
  `pushq %rdi` (return address), `movq 8(%rbp),%rdi` (argc),
  `leaq 16(%rbp),%rsi` (argv), `leaq 0x8(%rsi,%rdi,8),%rdx`
  (envp), walk env to NULL into `%rcx` (apple), `jmp *%rax`.
  The Linux stack shape (`(%rsp)` / `8(%rsp)`) is **not** the
  contract. `__NSGetArgv` is the cross-check, not the
  mechanism: during bring-up, a debug build may call
  `__NSGetArgv` once and compare its result with the entry's
  argc/argv; if they disagree, the entry contract is wrong.
  `__NSGetArgv` is **not** imported in the shipping binary.

## 4.7 What stays identical (macOS vs Linux)

- **Heap layouts:** every box layout is unchanged — the arena
  / freelist allocator (`ferra_alloc` / `ferra_free` /
  `ferra_realloc`), String / Vec / Box / HashMap / Option /
  Result boxes, thread handle boxes `[done][handle][result]`,
  channel boxes (72-byte header + ring). Only the
  page-mapping primitive underneath changes (`_mmap` /
  `_munmap` instead of the `mmap` / `munmap` syscalls), and
  only the *contents* of two words change: the mutex lock word
  and the channel words at offsets 56/64 hold pointers to
  pthread objects instead of a spinlock word / sequence
  counters (§4.5.3). The offsets and sizes of every box are
  identical.
- **Locks:** `ferra_mutex_lock` / `ferra_mutex_unlock` are a
  `pthread_mutex_t` on macOS (§4.5.3), the `lock xchg` +
  `pause` spin on Linux, an SRWLOCK on Windows. Same box
  layout, a blocking lock on macOS instead of a spinning one.
- **Thread model:** spawn moves one owned argument, join
  consumes the handle and returns the value, dropping a
  handle detaches, a panic in any thread ends the whole
  process (exit 101 via `_exit`), `main` returning ends the
  whole process. The handle box keeps its layout; offset 8
  holds the `pthread_t` (8 bytes) instead of the Linux stack
  pointer or the Windows `HANDLE`.
- **Channel model:** one heap box, same check orders (close
  before enqueue, drain before close-check), same wake counts,
  same documented leak of queued values on abandon (docs/design/V1.3.md
  §5.4). The wait primitive differs: Linux waits on the two
  generation counters with `futex`; Windows waits on two
  CONDITION_VARIABLEs; macOS waits on two `pthread_cond_t`s
  reached through pointers at the same offsets (56/64). The
  macOS wait holds the box lock across the sleep (see §4.5.3),
  as on Windows; the Linux wait releases it first.
- **Panic policy:** message to stderr + exit 101,
  process-wide.
- **Exit codes:** `main() -> i32` becomes the process exit
  code; `main() -> ()` exits 0.

## 4.8 Documented behaviour differences (macOS vs Linux)

1. **argv encoding:** none — arguments arrive as raw bytes
   on both, unlike Windows (UTF-16 → UTF-8). This is the one
   platform difference macOS does *not* have.
2. **File paths:** `/` separators, same as Linux. A Linux
   path in a Ferra program works unchanged on macOS, and vice
   versa — except for the filesystem itself (case-insensitive
   APFS by default: `Foo.fer` and `foo.fer` are the same file
   on a default macOS install, different files on Linux;
   programs that rely on case-sensitive filenames will behave
   differently, and that is a filesystem property, not a Ferra
   bug).
3. **`std::fs::set_executable` works exactly as on Linux**
   (`_chmod`, §4.5.1) — unlike Windows, where it is a no-op.
4. **Thread stack:** the Linux 8 MiB fixed stack is preserved
   explicitly via `_pthread_attr_setstacksize` (§4.5.2), so
   there is no stack-size difference by design. If
   `setstacksize` fails, the spawn **panics OOM** (§4.5.2,
   corrected 2026-12-09) — there is no silent fallback to the
   macOS default (512 KiB), because a stack overflow on macOS
   after a spawn that silently fell back would look like a
   Ferra bug.
5. **Console output:** `_write` to fd 1/2 writes bytes
   as-is, as on Linux. `println!` output is byte-identical.
   Terminal handling (UTF-8 in Terminal.app) matches Linux.
6. **Signals:** macOS is Unix, so signals exist — but Ferra
   has no signal handling on any target, and `ferra run`'s
   SIGPIPE handling does not apply to the Mach-O binary
   itself (same as the `.exe`). A Ferra program that is
   killed by a signal on macOS behaves as a Unix program
   killed by a signal; there is no Ferra-level difference to
   document beyond that.
7. **File descriptors and `open` flags:** the numeric flag
   values differ (§4.5.1) but the Ferra-visible behaviour is
   identical — this is listed here only so a reader grepping
   for `O_CREAT` does not "fix" the macOS constants to the
   Linux ones.
8. **No `/proc`, no Linux-isms:** Ferra programs do not read
   `/proc` today, but any future stdlib addition that does
   would need a macOS equivalent. Out of scope; recorded so
   the assumption is visible.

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

### 5.3 Mach-O layout — addresses, and the writer

- `__PAGEZERO`: vmaddr `0x0`, vmsize `0x100000000`, fileoff 0,
  filesize 0, maxprot/initprot 0.
- `__TEXT`: vmaddr `0x100000000`, fileoff `0`. The header (32
  bytes) + all load commands occupy the start of the segment;
  `__text` starts at the first page boundary after the load
  commands (`0x1000` in practice — the load commands for this
  design are well under one page), and the LC_MAIN entry point
  (`ferra_macos_entry`) is the first bytes of `__text`.
  `__stubs` and `__stub_helper` follow `__text` in `__TEXT`;
  `__const` (rodata) follows them. `filesize == vmsize` for
  `__TEXT`.
- `__DATA`: vmaddr and fileoff at the next page boundary after
  `__TEXT`. `__data` first (the 8-byte `imageLoaderCache` word,
  then the 48-byte writable quads), then `__la_symbol_ptr`
  (8 bytes per import), then `__got` (one 8-byte slot for
  `dyld_stub_binder`).
- `__LINKEDIT`: vmaddr and fileoff at the next page boundary
  after `__DATA`. Contents in order: rebase stream, bind
  stream, weak-bind stream, lazy-bind stream, export trie
  (the five `LC_DYLD_INFO_ONLY` blobs), then the symbol table
  (`nlist_64` entries), then the string table, then the
  indirect symbol table, then — last, 16-byte aligned — the
  code signature SuperBlob. `LC_CODE_SIGNATURE.dataoff` is
  the SuperBlob's file offset; `datasize` is its length.
- `write_macho` computes the layout once (`MachoLayout`,
  shared by fixup resolution and the writer — the first draft's
  "computes the layout twice" was simplified during
  implementation), so every file offset and vmaddr is known
  before any byte is written. The signature is computed last
  (§2.5.6): the CodeDirectory hashes are taken over the
  finished file bytes from offset 0 to `codeLimit`.
- Emitter rules carried over from the Windows bugs (§5.1):
  a value a libSystem call needs must be loaded into a
  register before any frame manipulation, and a DWORD the OS
  writes must be zero-extended after loading. On macOS the
  second rule matters for `_read` / `_write` return values
  only if they are stored in 32-bit slots — the helpers use
  64-bit slots, so the rule is recorded, not re-learned.
- One new emitter method, `mac_call(name)`, emits a plain
  `call` to the `__stubs` slot (`E8 <rel32>`, resolved by a
  `Target::Import(name)` fixup). There is no `win_call`
  equivalent: no shadow space, no alignment shim, no
  `rbp`-repointing prologue — System V in, System V out.
  The stack-alignment obligation (§2.5.4) is the caller's:
  each helper that calls out was audited for
  `%rsp % 16 == 0` before its `mac_call`s during
  implementation (§8.1 step 3): at any runtime-helper entry
  `%rsp % 16 == 8` (entered via `call`); before every
  `mac_call`, `%rsp % 16` must be 0. Per-site: `ferra_alloc`
  arena_refill/alloc_mmap already have 1 push before the call
  (aligned); `ferra_free`/`ferra_write_fd`/`ferra_exit`/
  `ferra_futex_wait`/`ferra_futex_wake` use `push %rax`/`pop
  %rax` around the `mac_call`; `ferra_mutex_lock/unlock` use
  `push %rdi` (saves the box AND aligns), load the mutex
  pointer from `(%rdi)`, call, `pop %rdi`; frame helpers
  (`push %rbp; sub $48/$64/$16`) are already aligned. The
  structural test (§7.4) cannot check this — it is a
  code-review item, done at implementation time.
- File IO, threads and channels on macOS are per-helper
  implementations in the same shape as the Windows ones
  (§5.1): same frame layout, same `Result<_, String>` box,
  same error strings, with `_open` / `_read` / `_write` /
  `_close` / `_chmod` in place of the syscalls, `_pthread_*`
  in place of `clone` / `futex`, and the pointer-indirection
  lock layout of §4.5.3. `emit_init_args` on macOS is the
  no-op of §4.6 (retained for shape); `emit_thread_trampoline`
  on macOS is a System V function (`rdi` = param block).
  Directory helpers (`create_dir_all`, `read_dir`,
  `current_dir`) return `Err` on macOS exactly as on Windows:
  their Linux syscalls (`SYS_mkdir`/`SYS_newfstatat`,
  `SYS_getdents64`, `SYS_getcwd`) and `struct stat`/`dirent`
  layouts have no macOS equivalent in the 21-symbol import
  list — a v1 limitation, not an oversight.

## 6. What is NOT in this step

> This section is the **Windows step's** scope (kept as
> written for history). macOS is no longer "not in this step":
> it is implemented structurally 2026-12-09 per §2.5, with
> its own exclusions in §6.1.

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

### 6.1 What is NOT in the macOS step

- **`macos-aarch64` is designed but not implemented.**
  Intel x86-64 only in this step; `cputype` is
  `0x01000007`. The arm64 contract is written in §2.6 (ARM64
  encoder, arm64 dyld stubs, 16 KiB pages, the arm64
  code-signing requirement) and the implementation is a
  separate step (§8.2), not a flag flip.
- **No execution verification on a real Mac.** The Mach-O
  writer and runtime are implemented and structurally tested
  on the Linux host only (§7.4); no binary has been run on
  macOS. Execution is Dat's manual step (§7.5).
- **No `__unwind_info`** (§2.5.3) and **no dir helpers**
  (`create_dir_all` / `read_dir` / `current_dir` return `Err`
  on macOS, §5.3) in v1.
- **No GUI / app bundles (`.app`).** Console executables only.
  No `Info.plist`, no bundle structure, no window, no event
  loop. A Ferra program is a Unix command-line tool on macOS,
  as it is on Linux.
- **No signing / notarisation beyond the minimal ad-hoc
  `LC_CODE_SIGNATURE` slot (§2.5.6).** No Developer ID
  certificate, no hardened runtime, no entitlements, no
  notarisation, no `codesign` invocation by the compiler.
  Distribution signing is Dat's manual step, outside this
  design — exactly as Windows signing is (§6, Windows).
- **No `--emit-asm` for macOS** (§2.1).
- **No `ferra run` for macOS binaries on a Linux host**
  (§2.1). There is no Wine-equivalent for macOS.
- **No changes to the Ferra-written compiler**
  (`ferra-src-clean/`): it keeps emitting Linux ELF only.
  Porting the self-hosted compiler to emit Mach-O is a
  separate step (it needs the Mach-O writer in Ferra, plus
  the target flag plumbed through the Ferra driver) — the
  same deferral as PE (§6, Windows).
- **No installer.** No `.pkg`, no Homebrew formula, no
  `install` step. The compiler writes one Mach-O file; Dat
  distributes it.
- **No macOS-specific stdlib.** No Cocoa, no Foundation, no
  Mach ports, no `launchd` bindings in Ferra source. File
  paths and case-insensitive APFS are the only
  platform-visible differences (§4.8).
- **No `LC_UUID` (Intel step only — arm64 REQUIRES it,
  §2.6.4), no `__unwind_info` / `__eh_frame` in v1**
  unless §9 Q10 forces them (see §2.5.3 / §2.5.5).
- **No universal / fat binaries, no arm64e.** One
  architecture per binary: `macos-aarch64` emits a thin
  arm64 Mach-O only (no `lipo`, no fat header). No pointer
  authentication: no PAC instructions, no `__auth` section,
  plain arm64 only (`cputype 0x0100000C`, `cpusubtype 0`);
  arm64e is a different `cputype`/`cpusubtype` and a separate
  step, if ever.
- **No chained fixups** (`LC_DYLD_CHAINED_FIXUPS` /
  `LC_DYLD_EXPORTS_TRIE`) — the classic `LC_DYLD_INFO_ONLY`
  streams are the contract (§2.5.2).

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

After every phase: `cargo test` green (338 tests as of
2026-12-09: 326 baseline + 12 macOS/port additions),
`fib` = 55, `wc` = 4 13 75, traits
`21, (3, 4), 42, (6, 8), 42, (2, 4), HELLO, 2, 10`,
threads_spawn = 5050, threads_mutex = 4000, channels mpsc 1000,
pipeline = 110. Bootstrap is **not** re-run in this step (the
Ferra-written compiler is untouched — see §6); the Rust compiler's
own tests are the gate.

### 7.4 macOS structural tests (always run, no Mac needed)

New tests in `src/main.rs`, following the existing
`build_and_run_fixture` pattern and the Windows structural
tests in §7.1, plus a Mach-O load-command parser written in
Rust (no external tools needed — `otool` / `file` do not
exist on the Linux build host, and must not be assumed).

For each of `tests/fib.fer`, `tests/hello.fer` and
`tests/wc.fer`, built with `--target macos-x86_64` into a
fresh temp dir:

- The output file exists, has **no** `.exe` extension (the
  default output is the bare stem, §2.1), starts with the
  Mach-O magic bytes `CF FA ED FE` (`MH_MAGIC_64`), has
  `cputype 0x01000007`, `filetype MH_EXECUTE (2)`, and the
  `MH_PIE` flag set.
- The load commands parse cleanly in Rust: `ncmds` entries
  consume exactly `sizeofcmds` bytes; every command's
  `cmdsize` is sane (≥ 8, 8-byte aligned where the format
  requires it). The command set is exactly the §2.5.2 table:
  `__PAGEZERO` / `__TEXT` / `__DATA` / `__LINKEDIT`
  `LC_SEGMENT_64`s, `LC_DYLD_INFO_ONLY`, `LC_SYMTAB`,
  `LC_DYSYMTAB`, `LC_LOAD_DYLINKER` (`/usr/lib/dyld`),
  `LC_LOAD_DYLIB` (`/usr/lib/libSystem.B.dylib`),
  `LC_VERSION_MIN_MACOSX` (version 10.13), `LC_MAIN`,
  `LC_CODE_SIGNATURE`. No `LC_DYLD_CHAINED_FIXUPS`, no
  `LC_BUILD_VERSION`, no second version command.
- Segments: `__PAGEZERO` vmsize `0x100000000`, filesize 0;
  `__TEXT` vmaddr `0x100000000`, fileoff 0; `__DATA` and
  `__LINKEDIT` page-aligned and non-overlapping, in file
  order `__TEXT` < `__DATA` < `__LINKEDIT`; every section's
  file range lies inside its segment.
- `LC_MAIN.entryoff` points inside `__text`, at the
  `ferra_macos_entry` symbol; `stacksize` is 0.
- Dyld info: the `LC_DYLD_INFO_ONLY` streams decode in Rust
  (a small opcode-stream decoder in the test, not a
  dependency): the rebase stream covers exactly the
  `__la_symbol_ptr` slots; the bind stream is exactly one
  entry — `dyld_stub_binder` (no leading underscore) into the
  `__got` slot, ordinal 1 (corrected 2026-12-09, §2.5.4 — the
  first draft said the bind stream was empty); the weak-bind
  stream is a single `DONE` byte; the lazy-bind stream has one
  `DONE`-terminated block per import, and the set of symbol
  names it binds is **exactly** the §4.5.1 import list
  (every symbol in the table, no extras, no missing ones,
  all with leading underscores); the export trie contains
  `_main`.
- Symbol tables: `LC_SYMTAB` has one defined `_main` entry
  (`N_SECT | N_EXT`, `__text`, value = entry address) and one
  undefined entry per import plus one undefined
  `dyld_stub_binder` entry (`n_desc (1<<8)|0x00`,
  non-lazy); `LC_DYSYMTAB`'s indirect table maps every
  `__stubs` slot and every `__la_symbol_ptr` slot to the
  matching symtab index, in order, followed by the `__got`
  slot's index; `nindirectsyms` is the entry count (43).
- Stubs: each `__stubs` slot is `FF 25 <rel32>` pointing at
  its `__la_symbol_ptr` slot; the `__stub_helper` header is
  `4C 8D 1D <rel32>` / `41 53` / `FF 25 <rel32>` (15 bytes)
  and each entry is `68 <imm32>` / `E9 <rel32>` (10 bytes);
  the `__la_symbol_ptr` slots initially hold their
  `__stub_helper` entry addresses; the `__got` slot is 0 and
  the `imageLoaderCache` word in `__data` is 0.
- Code signature: `LC_CODE_SIGNATURE` points at a SuperBlob
  (`magic 0xFADE0CC0`) at the end of `__LINKEDIT`,
  16-byte aligned, containing one CodeDirectory
  (`magic 0xFADE0C02`, SHA-256, page size 4096,
  `codeLimit` = the SuperBlob's file offset). The test
  **recomputes the CodeDirectory hashes** over the file bytes
  and checks they match — this is the only signature check
  possible on Linux, and it proves the writer hashed the
  right pages, not that macOS will accept the signature
  (that needs `codesign --verify` on a real Mac, §7.5).
- The file is non-trivially sized (code + rodata present)
  and the `__text` section contains the entry-point bytes
  (`55 48 89 F8...` — `push %rbp; mov %rdi,%rax`).
- A disassembly spot-check (`objdump -d` on the built
  Mach-O, manual, not a test) confirms the `mac_call`
  sequence (plain `call` to a `__stubs` slot, `jmp *ptr(%rip)`
  in the stub) and the `_pthread_create` /
  `_pthread_cond_wait` call sites. **Note:** GNU binutils on
  the Linux host does **not** read Mach-O (`file format not
  recognized`), so this spot-check needs a Mac's `otool`/`lldb`
  or a Mach-O-aware disassembler — the `file` command does
  recognise the output (`Mach-O 64-bit x86-64 executable`).

### 7.5 Execution on a real Mac — Dat's manual verification step

**There is no execution test that can run on the Linux build
host, and this doc does not pretend otherwise.** A Mach-O
binary cannot be executed here: there is no macOS runner, no
macOS VM, and no Wine-equivalent. The structural tests in
§7.4 are the gate on this machine. Execution on real macOS is
Dat's manual verification step, and nothing in this step may
claim a macOS execution that did not happen.

What Dat must check, on an Intel Mac (macOS 10.13 or later),
in order, with the exact expected outputs (the same gates as
Linux and Windows):

1. `file fib` reports `Mach-O 64-bit x86-64 executable` (not
   `dynamically linked` — Ferra binaries are dynamically
   linked to libSystem; the exact `file` wording is
   `Mach-O 64-bit executable x86_64` — record what it
   actually says, do not force the wording).
2. `otool -l fib` shows the §2.5.2 load commands, and
   `otool -L fib` shows only `/usr/lib/libSystem.B.dylib`.
3. `codesign --verify --strict --verbose fib` passes, and
   `codesign -dvvv fib` shows an ad-hoc signature with
   identifier = the file stem. If this fails, the signature
   shape in §2.5.6 is wrong — report the exact `codesign`
   error, do not hand-edit the binary to make it pass.
4. `./fib` → `55\n`, exit 0.
5. `./hello` → the fixture's expected output.
6. `./wc <fixture>` → `4 13 75` (proves argv + file reading
   on the macOS path).
7. Threads: `tests/threads_spawn.fer` → `5050`,
   mutex → `4000`.
8. Channels: mpsc `1000`, pipeline `110`.
9. `dyld_info -exports fib` (or `nm -g`) shows `_main`;
   `dyld_info -bind` / `-lazy_bind` shows exactly the §4.5.1
   import list.

If any of 4–8 fails, the failure is a real bug in the Mach-O
writer or the macOS runtime — not a test-environment quirk —
and the fix belongs in the emitter/runtime, with a structural
test added in §7.4 that would have caught it. If step 3 fails
but 4–8 pass, the binary is usable on Intel but the signature
contract (§2.5.6) is unproven — record that explicitly and do
not claim the signature is valid.

### 7.6 macOS arm64 structural tests (always run, no Mac needed)

New tests in `src/main.rs`, mirroring §7.4, reusing the same
Mach-O load-command parser in Rust (extended for the arm64
values — `otool` / `file` do not exist on the Linux build
host, and must not be assumed).

For each of `tests/fib.fer`, `tests/hello.fer` and
`tests/wc.fer`, built with `--target macos-aarch64` into a
fresh temp dir:

- The output file exists, has **no** `.exe` extension (the
  default output is the bare stem, §2.1), starts with the
  Mach-O magic bytes `CF FA ED FE` (`MH_MAGIC_64`), has
  `cputype 0x0100000C`, `cpusubtype 0`, `filetype MH_EXECUTE
  (2)`, and the `MH_PIE` flag set.
- The load commands parse cleanly in Rust: `ncmds` entries
  consume exactly `sizeofcmds` bytes; every command's
  `cmdsize` is sane (≥ 8, 8-byte aligned where the format
  requires it). The command set is exactly the §2.6.4 table:
  `__PAGEZERO` / `__TEXT` / `__DATA` / `__LINKEDIT`
  `LC_SEGMENT_64`s, `LC_DYLD_INFO_ONLY`, `LC_SYMTAB`,
  `LC_DYSYMTAB`, `LC_LOAD_DYLINKER` (`/usr/lib/dyld`),
  `LC_LOAD_DYLIB` (`/usr/lib/libSystem.B.dylib`),
  `LC_BUILD_VERSION` (platform 1, minos 11.0),
  `LC_UUID`, `LC_MAIN`, `LC_CODE_SIGNATURE`. No
  `LC_VERSION_MIN_MACOSX`, no `LC_DYLD_CHAINED_FIXUPS`, no
  second version command.
- Segments: `__PAGEZERO` vmsize `0x100000000`, filesize 0;
  `__TEXT` vmaddr `0x100000000`, fileoff `0x4000`;
  `__DATA` and `__LINKEDIT` `0x4000`-aligned and
  non-overlapping, in file order `__TEXT` < `__DATA` <
  `__LINKEDIT`; every section's file range lies inside its
  segment; every segment fileoff and vmsize is a multiple of
  `0x4000`.
- `LC_MAIN.entryoff` points inside `__text`, at the
  `ferra_macos_entry_arm64` symbol; `stacksize` is 0.
- Dyld info: the `LC_DYLD_INFO_ONLY` streams decode in Rust
  (the same opcode-stream decoder as §7.4): the rebase stream
  covers exactly the `__la_symbol_ptr` slots; the bind stream
  is exactly one entry — `dyld_stub_binder` (no leading
  underscore) into the `__got` slot, ordinal 1; the weak-bind
  stream is a single `DONE` byte; the lazy-bind stream has one
  `DONE`-terminated block per import, and the set of symbol
  names it binds is **exactly** the §4.5.1 import list
  (every symbol in the table, no extras, no missing ones,
  all with leading underscores); the export trie contains
  `_main`.
- Symbol tables: `LC_SYMTAB` has one defined `_main` entry
  (`N_SECT | N_EXT`, `__text`, value = entry address) and one
  undefined entry per import plus one undefined
  `dyld_stub_binder` entry (`n_desc (1<<8)|0x00`,
  non-lazy); `LC_DYSYMTAB`'s indirect table maps every
  `__stubs` slot and every `__la_symbol_ptr` slot to the
  matching symtab index, in order, followed by the `__got`
  slot's index; `nindirectsyms` is the entry count (43).
- Stubs: each `__stubs` slot is 12 bytes — `adrp x16, …` /
  `ldr x16, [x16, …]` / `br x16` (§2.6.6); the test decodes
  the `ADRP` page offset and the `LDR` page offset and checks
  they resolve to the slot's own `__la_symbol_ptr` entry
  (not just that the first bytes match a pattern — the fixup
  math is the thing being tested). The `__stub_helper`
  header is 24 bytes (`adrp x17, …` / `add x17, x17, …` /
  `stp x16, x17, [sp, #-16]!` / `adrp x16, …` /
  `ldr x16, [x16, …]` / `br x16`) and each entry is 12 bytes
  (`ldr w16, …` / `b <header>` / `.long <offset>`), with the
  `ldr w16` literal resolving to the word immediately after
  the `b` (8 bytes ahead, §2.6.6 — the literal offset is the
  regression the first draft got wrong); the
  `__la_symbol_ptr` slots initially hold their
  `__stub_helper` entry addresses; the `__got` slot is 0 and
  the `__dyld_private` word in `__data` is 0.
- Encoder spot-checks (a capstone-style check in Rust, or a
  test that disassembles with the `capstone` approach used to
  verify §2.6.3): the `__text` section contains a function
  prologue (`stp x29, x30, [sp, #-16]!` =
  `FD 7B BF A9` …), a `bl` to a `__stubs` slot, and the
  `_open` helper's `str x2, [sp, #-16]!` + `add sp, sp, #16`
  pair (§2.6.12). **Corrected 2026-12-10:** the LC_MAIN entry
  itself has no frame — it never returns (it stores argc/argv,
  calls `main`, then exits via `_exit`), so the prologue check
  is over `__text` as a whole, not over the entry's first
  bytes (which are the argc/argv store's `ADRP x10, …`). A disassembly spot-check (`objdump -d` on
  the built Mach-O, manual, not a test) confirms the
  `mac_call`-analogue sequence and the `_pthread_create` /
  `_pthread_cond_wait` call sites. **Note:** GNU binutils on
  the Linux host does **not** read Mach-O (`file format not
  recognized`), so this spot-check needs a Mac's `otool`/`lldb`
  or a Mach-O-aware disassembler — the `file` command does
  recognise the output (`Mach-O 64-bit arm64 executable`).
- Code signature: `LC_CODE_SIGNATURE` points at a SuperBlob
  (`magic 0xFADE0CC0`) at the end of `__LINKEDIT`,
  16-byte aligned, containing one CodeDirectory
  (`magic 0xFADE0C02`, **version `0x20400`**, SHA-256, page
  size 4096, flags `0x20002`, `execSegBase` = `__TEXT` file
  offset, `execSegLimit` = `__TEXT` size, `execSegFlags` =
  1, `codeLimit` = the SuperBlob's file offset). The test
  **recomputes the CodeDirectory hashes** over the file bytes
  and checks they match, and checks `identOffset` = 88 and
  `hashOffset` = 88 + len(identifier) + 1 (§2.6.8). This is
  the only signature check possible on Linux, and it proves
  the writer hashed the right pages, not that macOS will
  accept the signature (that needs `codesign --verify` on a
  real Mac, §7.7).
- `LC_UUID` is present and nonzero, and is stable across two
  builds of the same input (deterministic derivation,
  §2.6.4).
- The file is non-trivially sized (code + rodata present).

### 7.7 Execution on real Apple Silicon — Dat's manual verification step

**There is no execution test that can run on the Linux build
host, and this doc does not pretend otherwise.** An arm64
Mach-O binary cannot be executed here: there is no macOS
runner, no macOS VM, and no Wine-equivalent, and Rosetta 2
does not run on Linux. The structural tests in §7.6 are the
gate on this machine. Execution on real Apple Silicon is
Dat's manual verification step, and nothing in this step may
claim an arm64 execution that did not happen.

What Dat must check, on an Apple Silicon Mac (macOS 11.0 or
later), in order, with the exact expected outputs (the same
gates as Linux, Windows and Intel macOS):

1. `file fib` reports `Mach-O 64-bit arm64 executable` (the
   exact `file` wording is `Mach-O 64-bit executable arm64` —
   record what it actually says, do not force the wording).
2. `otool -l fib` shows the §2.6.4 load commands — including
   `LC_BUILD_VERSION` (platform macOS, minos 11.0) and
   `LC_UUID` — and `otool -L fib` shows only
   `/usr/lib/libSystem.B.dylib`.
3. `codesign --verify --strict --verbose fib` passes, and
   `codesign -dvvv fib` shows an ad-hoc signature with
   identifier = the file stem and CodeDirectory version
   `0x20400`. If this fails, the signature shape in §2.6.8
   is wrong — report the exact `codesign` error, do not
   hand-edit the binary to make it pass. (If step 3 fails
   but 4–8 pass, the binary is usable but the signature
   contract is unproven — record that explicitly, as in
   §7.5.)
4. `./fib` → `55\n`, exit 0.
5. `./hello` → the fixture's expected output.
6. `./wc <fixture>` → `4 13 75` (proves argv + file reading
   on the arm64 path).
7. Threads: `tests/threads_spawn.fer` → `5050`,
   mutex → `4000`.
8. Channels: mpsc `1000`, pipeline `110`.
9. `dyld_info -exports fib` (or `nm -g`) shows `_main`;
   `dyld_info -bind` / `-lazy_bind` shows exactly the §4.5.1
   import list.

If any of 4–8 fails, the failure is a real bug in the ARM64
encoder, the Mach-O arm64 writer or the arm64 runtime — not a
test-environment quirk — and the fix belongs in the
emitter/runtime, with a structural test added in §7.6 that
would have caught it.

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
6. **Docs + commit**: docs/SPEC.md §9 (new target, Linux stays
   primary), `.agents/plan.md`, `docs/INDEX.md` (this file).
   Commit locally with a clear message; report the measured
   numbers. Do NOT push.

If step 5 turns out too large for a single pass, land steps 1–4
(a verified PE emitter + static hello/fib/wc) and document threads
/ channels as remaining — do NOT fake completion.

### 8.1 macOS implementation order (mirrors §8)

**Status 2026-12-09: steps 1–7 done, structurally.** `cargo test`
338/338 (326 baseline + 12 new: 1 SHA-256 test + 8 macOS tests
in `src/main.rs` + 3 from the parallel port coordinator's
uncommitted work). `file` recognises the fib Mach-O
(`Mach-O 64-bit x86-64 executable,
flags:<NOUNDEFS|DYLDLINK|TWOLEVEL|PIE>`, 26,288 bytes).
Execution on a real Mac is **not** verified — that is Dat's
step (§7.5).

1. **Verify the open questions first (§9 Q10).** ~~Before writing
   any emitter code: confirm the LC_MAIN entry contract
   (registers vs stack), the `__stub_helper` byte shape, the
   `CodeDirectory` field layout, and whether `__unwind_info`
   and a `_main` export are required — against dyld's
   published sources and a clang-built hello's
   `otool -l` / `otool -tvV` / `codesign -dvvv` output on a
   real Mac (Dat provides the reference dumps, or the
   implementer reads them from Apple's open-source
   `loader.h` / dyld / `codesign` sources). Correct §2.5 /
   §4.6 in the doc if any answer differs. No codegen change
   yet; Linux and Windows behaviour unchanged.~~ **Done
   2026-12-09** — (a) verified from `dyldStartup.s`
   (registers; rsp%16==8 correction), (b) corrected from LLD
   sources + `dyldinfo -bind` output (15-byte header,
   `dyld_stub_binder` bind, `__got`), (c) assumption
   (0x20200 / SHA-256 / big-endian fields / 20-byte SuperBlob
   header), (d) `__unwind_info` omitted, `_main` emitted,
   (e) emit both, (f) resolved to cpusubtype 3, (g) keep 7/1
   (assumption), (h) 512 KiB default assumed, moot (explicit
   8 MiB), (i) no-detach kept (assumption), (j) resolved:
   panic OOM on setstacksize failure. §9 Q10 records each.
2. **`--target` flag plumbing in `main.rs`** (parse, validate,
   list `macos-x86_64` in the unknown-target error, reject
   `--emit-asm` + macOS and `run` + macOS on a Linux host,
   bare-stem default output). ~~No codegen change yet.~~
   **Done 2026-12-09** — `Target::MacOSX86_64`, help text,
   project mode `target/<name>` bare.
3. **Mach-O writer** (`write_macho`) + `Target::Import` macOS
   meaning (resolves to the `__stubs` slot) + `mac_call`,
   wired behind `elf::emit_macos`. ~~First milestone: a `fib`
   build that the §7.4 structural parser accepts as a valid
   Mach-O 64-bit x86-64 executable with the right imports —
   even before the runtime helpers are ported (the entry
   point may only exit at this stage). Include the
   CodeDirectory hashing from the start (§2.5.6), so the
   signature is never retrofitted.~~ **Done 2026-12-09** —
   fib milestone reached; CodeDirectory hashing included from
   the start; stack-alignment audit of every helper done
   (§5.3). Bugs found by the tests and fixed: big-endian
   signature fields, 20-byte SuperBlob header, `MAC_TEXT_VADDR`
   / `MAC_PAGEZERO_SIZE` hex-zero typo (0x1000000000 →
   0x100000000), `nindirectsyms` is a count not a byte length,
   segment-struct sizing, `/usr/lib/dyld` string length.
4. **OS primitives**: `ferra_futex_wait` / `ferra_futex_wake` /
   `ferra_write_fd` / `ferra_exit` (macOS arms, via the
   factoring in §5.1), then the allocator's page mapping
   (`_mmap` / `_munmap` — note the failure check is
   `rax == -1`, not a sign check, and the flag constants in
   §4.5.1), then the LC_MAIN entry point (§4.6) with the
   stack-alignment audit of every helper that calls out to
   libSystem. ~~Milestone: the §7.4 structural tests pass for
   `hello`; execution is Dat's step (§7.5), not this step's.~~
   **Done 2026-12-09** — hello/fib/wc structural tests pass.
5. **File IO**: `ferra_read_to_string` / `ferra_write_to_string` /
   `ferra_write_bytes` / `ferra_set_executable` (macOS — real
   `_chmod`, §4.5.1). ~~Milestone: §7.4 structural tests pass
   for `wc`.~~ **Done 2026-12-09.**
6. **Threads + channels**: `ferra_thread_spawn` /
   `ferra_thread_join` (+ System V trampoline) and the
   pointer-indirection lock layout (§4.5.3 — mutex/cond
   objects allocated and initialised at box creation);
   channel helpers need no change beyond the factored futex
   helpers. ~~Milestone: §7.4 structural tests pass for the
   thread/channel fixtures.~~ **Done 2026-12-09** —
   structural tests pass for threads_spawn, threads_mutex,
   channels_mpsc, channels_pipeline; execution unverified.
   Deviation from the first draft: mutex/cond objects use
   128-byte arena blocks, not full pages (§4.5.3).
7. **Docs + commit**: docs/SPEC.md §9 (third target, Linux stays
   primary), `.agents/plan.md`, `docs/INDEX.md` (this file).
   Commit locally with a clear message; report the measured
   numbers — the structural test results and the explicit
   statement that execution is unverified on this host and
   awaits Dat (§7.5). Do NOT push. **This step — in
   progress.**

If step 6 turns out too large for a single pass, land steps
1–5 (a verified Mach-O emitter + static hello/fib/wc) and
document threads / channels as remaining — do NOT fake
completion.

### 8.2 macOS arm64 implementation order (mirrors §8.1)

**Status 2026-12-10: steps 1–7 done, structurally; step 8
in progress.** §2.6 is the contract; the encoder (step 3),
runtime (steps 5–7) and writer (step 4) are implemented and
the §7.6 structural tests pass (`cargo test` 409/409 in the
unit binary + 6/6 `tests/http_e2e.rs` + 9/9
`tests/lsp_sessions.rs`, measured 2026-12-10). Execution on
a real Mac is **not** verified — that is Dat's step (§7.7).
Deviations from §2.6, marked **Corrected 2026-12-10** at
their sites: the entry point lives in `src/arm64_macho.rs`
(not `elf.rs`, §2.6.10), the LC_MAIN entry emits no frame
(§7.6), and the `LC_UUID` derivation is recorded in §2.6.4
(§9 Q11(m)).

1. **Verify the open questions first (§9 Q11).** Before
   writing any encoder code: re-confirm the AAPCS64 rules
   that the encoder depends on (no red zone, `x8` out-pointer,
   `x18` reserved), the stub / stub-helper byte shapes
   against LLD's `ARM64.cpp`, the `LC_UUID` + `LC_BUILD_VERSION`
   + CodeDirectory `0x20400` requirements against Go's
   codesign and the published dyld sources, and the
   `FCMPE` / `FCMP #0.0` gap (§9 Q11(k)). Correct §2.6 in
   the doc if any answer differs. No codegen change yet;
   Linux, Windows and Intel macOS behaviour unchanged.
   **Done 2026-12-10** — §9 Q11 records each resolution
   (verified (a)–(g), (n)–(o); assumptions (h)–(j), (l);
   (k) unverified and not needed for v1).
2. **`--target` flag plumbing in `main.rs`** (parse,
   validate, list `macos-aarch64` in the unknown-target
   error, reject `--emit-asm` + arm64 and `run` + arm64 on a
   Linux host, bare-stem default output). No codegen change
   yet. **Done 2026-12-10** (phase 4) — `Target::MacOSAarch64`,
   help text, project mode `target/<name>` bare.
3. **AArch64 encoder** (§2.6.3) + `Target::Import` arm64
   meaning (resolves to the `__stubs` slot) + the `bl`-to-stub
   call. First milestone: a `fib` build whose `__text`
   disassembles (capstone, on the Linux host) to the §2.6.3
   forms — entry prologue, `bl` to a stub, `sxtw` after the
   int-returning calls — even before the runtime helpers are
   ported (the entry point may only exit at this stage).
   Include the `Arm64Adrp` / `Arm64LdrUoff` fixup resolution
   from the start, so the stub math is never retrofitted.
   **Done 2026-12-10** (phase 3) — `src/arm64.rs` +
   `src/arm64_emit.rs`; capstone sweep in
   `tools/verify_arm64_code.py`.
4. **Mach-O arm64 writer** (`write_macho_arm64`) with 16 KiB
   pages, `LC_BUILD_VERSION` + `LC_UUID`, and the CodeDirectory
   `0x20400` hashing from the start (§2.6.8), so the signature
   is never retrofitted. Milestone: a `fib` build that the
   §7.6 structural parser accepts as a valid Mach-O 64-bit
   arm64 executable with the right imports. **Done
   2026-12-10** (phase 4) — `src/arm64_macho.rs`
   (`emit_macos_arm64`); `file` recognises the fib Mach-O
   (`Mach-O 64-bit arm64 executable`, 51,104 bytes).
5. **OS primitives**: `ferra_futex_wait` / `ferra_futex_wake` /
   `ferra_write_fd` / `ferra_exit` (arm64 arms, via the
   factoring in §5.1), then the allocator's page mapping
   (`_mmap` / `_munmap` — note the failure check is
   `x0 == -1`, not a sign check, and the flag constants in
   §4.5.1), then the LC_MAIN entry point (§2.6.11) with the
   stack-alignment audit of every helper that calls out to
   libSystem — and the `_open` variadic stack slot + the
   `sxtw` audit (§2.6.12). Milestone: the §7.6 structural
   tests pass for `hello`; execution is Dat's step (§7.7),
   not this step's. **Done 2026-12-10** (phase 3) —
   structural tests pass for `hello`; execution unverified.
6. **File IO**: `ferra_read_to_string` / `ferra_write_to_string` /
   `ferra_write_bytes` / `ferra_set_executable` (arm64 — real
   `_chmod`, §4.5.1). Milestone: §7.6 structural tests pass
   for `wc`. **Done 2026-12-10** (phase 3) — structural
   tests pass for `wc`.
7. **Threads + channels**: `ferra_thread_spawn` /
   `ferra_thread_join` (+ AAPCS64 trampoline) and the
   pointer-indirection lock layout (§4.5.3 — mutex/cond
   objects allocated and initialised at box creation);
   channel helpers need no change beyond the factored futex
   helpers. Milestone: §7.6 structural tests pass for the
   thread/channel fixtures. **Done 2026-12-10** (phase 3) —
   structural tests pass for threads_spawn, threads_mutex,
   channels_mpsc, channels_pipeline; execution unverified.
8. **Docs + commit**: docs/SPEC.md §9 (fourth target, Linux stays
   primary), `.agents/plan.md`, `docs/INDEX.md` (this file).
   Commit locally with a clear message; report the measured
   numbers — the structural test results and the explicit
   statement that execution is unverified on this host and
   awaits Dat (§7.7). Do NOT push. **This step — in
   progress.**

If step 7 turns out too large for a single pass, land steps
1–6 (a verified arm64 emitter + static hello/fib/wc) and
document threads / channels as remaining — do NOT fake
completion.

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
7. **macOS: is `__NSGetArgv` ever needed?** No — decided in
   §4.5/§4.6: the LC_MAIN entry provides argv, Ferra reads no
   environment. `__NSGetArgv` is a bring-up cross-check only,
   not a shipping import. Revisit only if the LC_MAIN entry
   contract (Q10) turns out to be something else entirely.
8. **macOS: `os_unfair_lock` vs `pthread_mutex_t` — resolved.**
   `pthread_mutex_t` (§4.5.1/§4.5.3): it pairs with
   `pthread_cond_t`, which the channel wait needs.
   `os_unfair_lock` cannot pair with a condition variable.
9. **macOS: heap via `_mmap` vs `_malloc` — resolved.**
   `_mmap` (§4.5.1): it preserves the allocator's
   page-ownership contract; `_malloc` would break it.
10. **macOS: verify-before-implement details (resolved in §8.1
    step 1, 2026-12-09, before any emitter code).** Each of
    these was a statement in §2.5/§4.5/§4.6 that could not be
    verified on the Linux build host. Resolutions, with the
    evidence — items marked **assumption** are still
    unverified on a real Mac and must be confirmed by Dat
    (§7.5):
    (a) the LC_MAIN entry contract — **verified**: System V
    call with argc/argv/envp/apple in `rdi/rsi/rdx/rcx`,
    from dyld's published `dyldStartup.s` x86_64 LC_MAIN
    case (`pushq %rdi`; `movq 8(%rbp),%rdi` argc; `leaq
    16(%rbp),%rsi` argv; `leaq 0x8(%rsi,%rdi,8),%rdx` envp;
    walk env to NULL into `%rcx` apple; `jmp *%rax`).
    **Corrected:** dyld pushes one word onto a 16-aligned
    stack, so `%rsp % 16 == 8` at entry, not 16-aligned as
    the first draft claimed — the entry does `push %rbp`
    first (§4.6);
    (b) the exact `__stub_helper` byte shape — **corrected**:
    a 15-byte shared header (`lea imageLoaderCache(%rip),
    %r11` / `push %r11` / `jmp *got_slot(%rip)`) plus one
    10-byte entry per import (`push $lazy_bind_offset` /
    `jmp <header>`), from LLD's `X86_64::writeStubHelperHeader`
    and `dyldinfo -bind` output on a real clang-built binary.
    The bind stream is **not** empty: it has exactly one
    entry, `dyld_stub_binder` (no leading underscore, ordinal
    1) into a single `__got` slot, and `imageLoaderCache` is
    one 8-byte zero word in `__DATA.__data` (§2.5.3/§2.5.4);
    (c) the exact `CodeDirectory` field layout —
    **assumption**: version `0x20200`, SHA-256, pageSize 12,
    flags `CS_ADHOC` (0x2), `nSpecialSlots` 0, identifier =
    output file stem, `scatterOffset`/`teamOffset` 0,
    `hashOffset` 52, `identOffset` 52 + 32·nCodeSlots; all
    SuperBlob/CodeDirectory fields **big-endian**; SuperBlob
    header **20 bytes** (CodeDirectory offset 20, not 16).
    The structural test recomputes the page hashes only;
    `codesign --verify` on a real Mac is the real check
    (§2.5.6). macOS 26+ AMFI concern is arm64-only; unsigned
    Intel runs anyway. **Corrected 2026-12-10:** the macOS 26
    AMFI concern was overstated — macOS 26 does not refuse
    ad-hoc-signed arm64 binaries via AMFI (Eclectic Light
    test on Tahoe 26.6.1: an ad-hoc-signed app launches once
    quarantine is removed); what macOS 26 changed is the
    `LC_UUID` requirement (§2.6.4) and stricter Gatekeeper
    quarantine handling. Ad-hoc signing remains sufficient for
    AMFI (§2.6.8);
    (d) whether `__unwind_info` is required and whether the
    export trie must contain `_main` — **decided**: omit
    `__unwind_info` in v1 (Ferra has no unwinder; dyld does
    not require it to launch — **assumption**); emit `_main`
    (the safer choice);
    (e) whether dyld requires the undefined symbols in
    `LC_SYMTAB` or the lazy-bind stream alone suffices —
    **decided**: emit both (clang does);
    (f) the `cpusubtype` capability bit — **resolved to 3**
    (`CPU_SUBTYPE_X86_64_ALL`): Wikibooks typical value
    `0x00000003` for x64 executables; `otool -hv` on a real
    x86_64 executable prints `ALL`; `loader.h` documents
    `CPU_SUBTYPE_LIB64` (0x80000000) as "64 bit libraries"
    (dylibs); XNU masks the bit for executables. Fallback if
    a real Mac rejects it: `0x80000003`;
    (g) the `__LINKEDIT` maxprot/initprot values — **assumption**:
    keep `7 / 1` (not directly verifiable on this host);
    (h) the pthread default stack size — **assumption**:
    512 KiB, and **moot** (the implementation passes an
    explicit 8 MiB via `_pthread_attr_setstacksize`);
    (i) whether an un-joined, un-detached thread leaks
    `pthread_t` bookkeeping — **assumption**: keep no-detach,
    as on Linux/Windows (§4.5.2);
    (j) whether the `setstacksize` fallback should panic
    instead of silently using the default — **resolved:
    panic OOM** on failure (§4.5.2/§4.8.4); a silent fallback
    would make a later stack overflow look like a Ferra bug.
11. **macOS arm64: verify-before-implement details (resolve
    in §8.2 step 1, before any encoder code).** Each of these
    is a statement in §2.6 that could not be verified on the
    Linux build host, or a check whose evidence is a single
    source. Resolutions, with the evidence — items marked
    **assumption** are still unverified on a real Mac and must
    be confirmed by Dat (§7.7):
    (a) the AAPCS64 calling convention and the absence of a
    red zone — **verified**: AAPCS64 2025Q4 (§5.2.2.1–2: SP
    mod 16 = 0; first stacked argument at [sp+0]; large
    struct return via hidden out-pointer in `x8`); Apple's
    "Writing ARM64 code for Apple platforms" (x29 must always
    address a valid frame record; variadic args in 8-byte
    stack slots; int results leave bits 32–63 unspecified);
    "Red zone: None" for AAPCS64, corroborated by the ARM
    community blog on stack usage (memory below SP must not
    be accessed — signal handlers use it);
    (b) the AArch64 instruction encodings in §2.6.3 —
    **verified**: every quoted 32-bit word was disassembled
    with capstone 5.0.7 on the Linux host and matched the
    claimed mnemonic and operands (115/115). The
    cross-check caught six first-draft errors, all corrected
    in §2.6.3 and marked there: the `MOVK` `hw` field
    (bits 22–21), the logical-immediate `N` bit, the
    `CSEL`-family selector bits, the pre/post-index `LDR`
    bases (`LDTR`/`LDUR` are not pre/post-index forms), the
    `FMOV` FP→GPR word, and the 1-source FP class layout;
    (c) the exact arm64 `__stubs` / `__stub_helper` byte
    shapes — **verified**: LLD's `MachO/Arch/ARM64.cpp`
    (`writeStub`, `writeStubHelperHeader`,
    `writeStubHelperEntry`, D88629) plus capstone
    disassembly of each word. The `ldr w16` literal is 8
    bytes ahead of the `ldr` (§2.6.6, corrected 2026-12-10);
    (d) the arm64 LC_MAIN entry contract — **verified**:
    dyld's published `dyldStartup.s` (arm64 LC_MAIN case:
    `x0`=argc, `x1`=argv, `x2`=envp, `x3`=apple, `lr`=_start,
    SP forced 16-aligned) and `start_glue.s` (`_start` calls
    `_exit` with the result in `x0`). No prologue push is
    needed, unlike x86-64 (§2.6.11);
    (e) `LC_UUID` required on macOS 26+ arm64 — **verified**:
    xgo PR #385 (`dyld: missing LC_UUID load command`,
    abort trap), Go issue #68678, dyld's
    `Policy::enforceHasUUID` / `MachOFile::enforceFormat`;
    (f) `LC_BUILD_VERSION` (not `LC_VERSION_MIN_MACOSX`)
    for arm64, minimum 11.0 — **verified**: minicompiler M11
    spec, ld64 default, rustc book (minimum supported macOS
    10.12 x86-64, 11.0 arm64);
    (g) the CodeDirectory `0x20400` layout (flags `0x20002`,
    88-byte header, ident-first, `execSegBase`/`execSegLimit`
    / `execSegFlags` = 1) — **verified** from two sources
    that agree (Go `cmd/internal/codesign`, LLD
    `CodeSigningTypes.h`); the minicompiler M11 flags = `2`
    only data point differs and is noted in §2.6.8.
    `codesign -dvvv` on a real Mac is the real check
    (§7.7) — **assumption** until then;
    (h) the `__LINKEDIT` maxprot/initprot values on arm64 —
    **assumption**: keep `7 / 1`, as on Intel (§9 Q10(g));
    (i) whether `__unwind_info` is required on arm64 —
    **assumption**: omit in v1 (Ferra has no unwinder; dyld
    does not require it to launch — same reasoning as
    §9 Q10(d));
    (j) the pthread default stack size — **assumption**:
    512 KiB, and **moot** (the implementation passes an
    explicit 8 MiB via `_pthread_attr_setstacksize`,
    §2.6.12);
    (k) the `FCMPE` and `FCMP #0.0` encodings —
    **unverified**: a capstone sweep of the `0x1E` space
    found neither word, and neither is needed for v1
    (compare-against-zero lowers via a zero register +
    register `FCMP`; Ferra raises no FP exceptions, so
    `FCMPE` adds nothing). Do not emit either until the
    encoding is verified from the DDI;
    (l) whether dyld requires `LC_SYMTAB` / `LC_DYSYMTAB` /
    `LC_DYLD_EXPORTS_TRIE` on arm64 — **assumption**: emit
    the same set as Intel (§2.6.7), which is the safer
    choice;
    (m) the exact `LC_UUID` derivation — **decision**: any
    deterministic 16 bytes satisfy the format (dyld requires
    presence, not a particular value); §2.6.4 suggests the
    first 16 bytes of the SHA-256 of the file with the UUID
    field zeroed, but the implementer may choose another
    deterministic derivation and must record it in §2.6.4;
    (n) the `_open` variadic stack-slot rule — **verified**:
    Apple ARM64 ABI (variadic arguments go in 8-byte stack
    slots even when registers are free); `_open` is the only
    variadic import (§2.6.12);
    (o) the `sxtw` rule for `int` results — **verified**:
    Apple ARM64 ABI (bits 32–63 of `x0` unspecified for an
    `int` result); applies to every `int`-returning import
    (§2.6.12).
