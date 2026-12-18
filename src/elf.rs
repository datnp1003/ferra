// Ferra codegen v0.2 — Phase 6.
// Direct x86-64 machine-code emitter + ELF64 writer. No `as`, no
// `ld`, no libc link: the output is a complete static executable.
//
// The emitter mirrors `codegen.rs` (v0.1) instruction for
// instruction, but writes raw opcodes instead of assembly text: the
// same stack-slot temps, the same System V calls, the same runtime
// helpers, the same `.rodata` layout (length-prefixed strings, the
// length quad immediately before the bytes). Only the heap
// allocation differs: v0.1 calls libc `malloc`/`free`/`realloc`,
// v0.2 uses `mmap`/`munmap` directly (`ferra_alloc` /
// `ferra_free` / `ferra_realloc` below), so no dynamic linker is
// needed at all. Each allocation is its own page-rounded mapping
// with the mapped size stored 8 bytes before the returned pointer.
//
// Layout: one PT_LOAD segment (R+W+X) at 0x400000 holding .text
// then .rodata; entry point `_start` calls `main` and exits with
// its return value. The segment is writable so the two quads
// `ferra_argc`/`ferra_argv` appended to `.rodata` (Phase 7) can be
// written by `_start` — there is no `.bss`: the number-printing
// helper keeps its 32-byte scratch buffer on the stack instead of
// a global.
//
// The encoder is deliberately not a general assembler: it only
// knows the opcodes and registers this compiler emits (REX
// prefixes, ModR/M, immediates, RIP-relative addressing for
// `.rodata`, SIB forms for indexed addressing). Jumps, calls and
// RIP-relative references are recorded as fixups and patched once
// the final layout is known.

use crate::ir::*;
use std::collections::{HashMap, HashSet};

/// Load address of the single PT_LOAD segment.
const BASE: u64 = 0x400000;
/// File offset (== offset from BASE) where .text starts: ELF header
/// (64 bytes) + one program header (56 bytes) = 120, padded to 128.
const TEXT_OFF: u64 = 0x80;

// Register encodings (low 3 bits + REX extension bit).
const RAX: u8 = 0;
const RCX: u8 = 1;
const RDX: u8 = 2;
const RBX: u8 = 3;
const RSP: u8 = 4;
const RBP: u8 = 5;
const RSI: u8 = 6;
const RDI: u8 = 7;
const R8: u8 = 8;
const R9: u8 = 9;
const R10: u8 = 10;
const R11: u8 = 11; // v4.2: scratch in the syscall-free net parsers
// (parse_addr/parse_addr6/put_ipv6) — the `syscall` instruction
// clobbers %r11, so it is never live across a syscall.
const R12: u8 = 12;
const R13: u8 = 13;
const R14: u8 = 14;
const R15: u8 = 15; // v3.2: node pointer in the channel helpers

// Condition codes for 0F 8x (near conditional jump).
const CC_JB: u8 = 0x82;
const CC_JAE: u8 = 0x83;
const CC_JE: u8 = 0x84;
const CC_JNE: u8 = 0x85;
const CC_JBE: u8 = 0x86;
const CC_JA: u8 = 0x87;
const CC_JS: u8 = 0x88;
const CC_JNS: u8 = 0x89;
/// B0b: `jle` (signed <=), used by the file-writing helpers to
/// catch a `write` syscall returning 0 or a negative errno.
const CC_JLE: u8 = 0x8E;
/// FerOS trampoline (docs/design/FEROS-TARGET.md §3): signed
/// comparisons for the syscall-number dispatch and errno checks.
const CC_JL: u8 = 0x8C;
const CC_JGE: u8 = 0x8D;
const CC_JG: u8 = 0x8F;

/// System V argument registers, in order.
const ARG_REGS: [u8; 6] = [RDI, RSI, RDX, RCX, R8, R9];

/// Emit a whole program as a complete ELF64 file image.
pub fn emit(prog: &IrProgram) -> Result<Vec<u8>, String> {
    let mut e = Emitter::new();
    e.emit_program(prog);
    e.finish(prog)
}

/// Emit a whole program as a complete PE32+ file image (Windows
/// x86-64 console executable). Same IR, same internal System V
/// ABI — only the object format and the OS runtime differ (see
/// docs/design/WINDOWS-MACOS.md).
/// `icon` (the bytes of a `.ico`, from `[windows] icon`) adds a `.rsrc`
/// section with RT_ICON + RT_GROUP_ICON id 1; `None` keeps the image
/// byte-identical to builds without it.
pub fn emit_windows(prog: &IrProgram, icon: Option<&[u8]>) -> Result<Vec<u8>, String> {
    // `std::net` works on Windows via `ws2_32.dll` (docs/design/NET.md
    // §1.9, implemented 2026-12-17): the `emit_net_*_win` helpers.
    let mut e = Emitter::new_for(OsTarget::Windows);
    e.win_icon = icon.map(|b| b.to_vec());
    e.emit_program(prog);
    e.finish(prog)
}

/// Emit a whole program as a complete Mach-O 64-bit file image
/// (macOS x86-64 / Intel only, libSystem runtime). Same IR, same
/// internal System V ABI — only the object format and the OS
/// runtime differ (see docs/design/WINDOWS-MACOS.md §2.5/§4.5). `ident` is the
/// CodeDirectory identifier: the output file's stem (e.g. `fib`).
/// Structural only: no macOS runner exists on the Linux build
/// host, so execution is unverified (see docs/design/WINDOWS-MACOS.md §7.5).
pub fn emit_macos(prog: &IrProgram, ident: &str) -> Result<Vec<u8>, String> {
    // `std::net` (docs/design/NET.md §1) is Linux-only in v1: defence in
    // depth behind the `build_program` gate in main.rs.
    if prog_uses_net(prog) {
        return Err("std::net is not supported on macOS yet".to_string());
    }
    let mut e = Emitter::new_for(OsTarget::MacOS);
    e.emit_program(prog);
    e.finish_macos(prog, ident)
}

/// Emit a whole program as a FerOS user ELF64 image
/// (docs/design/FEROS-TARGET.md). Same IR and hosted runtime
/// as Linux; the OS primitives go through the
/// `ferra_feros_syscall` translation trampoline.
pub fn emit_feros(prog: &IrProgram, heap_size: u64) -> Result<Vec<u8>, String> {
    if prog_uses_net(prog) {
        return Err("std::net is not supported on FerOS yet".to_string());
    }
    let mut e = Emitter::new_for(OsTarget::FerOS);
    e.feros_heap = heap_size;
    e.emit_program(prog);
    e.finish(prog)
}

/// `std::net` (docs/design/NET.md §1): does the lowered IR use the socket
/// runtime — a `ferra_net_*` / `ferra_string_from_utf8` /
/// `ferra_utf8_validate` call, or a `NetSocket` drop?
fn prog_uses_net(prog: &IrProgram) -> bool {
    prog.fns.iter().any(|f| {
        f.instrs.iter().any(|ins| match ins {
            IrInstr::Call { name, .. } => {
                name.starts_with("ferra_net_")
                    || name == "ferra_string_from_utf8"
                    || name == "ferra_utf8_validate"
            }
            IrInstr::Drop { kind, .. } => {
                matches!(kind, DropKind::NetSocket)
            }
            _ => false,
        })
    })
}

/// Compile target: the object format + OS runtime the direct
/// emitter produces. The language, type checker, borrow checker
/// and IR are identical on every target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OsTarget {
    Linux,
    Windows,
    MacOS,
    /// v3.1.0: freestanding x86-64 (no OS underneath).
    Freestanding,
    /// FerOS user program (docs/design/FEROS-TARGET.md): ELF64
    /// at 0x2000000, `int 0x80` FerOS syscall ABI, bump heap in
    /// the loader-mapped region above the image.
    FerOS,
}

/// FerOS load base (kernel `USER_LOAD_BASE`): the single
/// PT_LOAD segment starts here, page-aligned as the loader
/// requires.
const FEROS_BASE: u64 = 0x200_0000;
/// File offset where `.text` starts on FerOS: ELF header (64)
/// + two program headers (2 × 56) + the 28-byte PT_NOTE,
/// padded to 0x100.
const FEROS_TEXT_OFF: u64 = 0x100;
/// Stack reserved past `p_filesz` in `p_memsz`: the kernel
/// gives a task an 8 KiB user stack, so `_start` switches to
/// this 2 MiB region (docs/design/FEROS-TARGET.md §2). It
/// was 256 KiB until Stage 4: the Ferra-written compiler's
/// codegen recursion overflowed that on FerOS, and because
/// the stack sits directly above the image, the overflow
/// silently corrupted the writable `.rodata` tail
/// (allocator state) instead of faulting — building
/// top.fer on-device died with a spurious "out of memory"
/// in runtime emission. 2 MiB leaves the 64 MiB load
/// region room for a ~5.9 MB compiler image plus the
/// 56 MiB heap cap.
const FEROS_STACK_SIZE: u64 = 2 * 1024 * 1024;
/// Default heap requested from the loader via the PT_NOTE
/// (kernel cap is 56 MiB; the load region is 64 MiB).
/// `--feros-heap <MiB>` overrides it (Stage 3: the compiler
/// itself needs more than the default).
const FEROS_HEAP_SIZE: u64 = 16 * 1024 * 1024;
/// The FerOS argv page (kernel `USER_ARGV_ADDR`): u64 argc,
/// then argc u64 pointers to NUL-terminated strings.
const FEROS_ARGV_ADDR: u64 = 0x600_0000;
/// Big-heap window (FerOS Stage 5): a `--feros-heap` request
/// above 56 MiB (the contiguous load-region cap) places the
/// heap at this base instead of above the image. The kernel
/// demand-maps it in 4 MiB chunks; 64 GiB is above the
/// kernel identity map (16 GiB), so it collides with no
/// argv/httpd/FB/SHM window and needs no PMM reservation.
/// Kernel side: USER_BIGHEAP_BASE in kernel/src/boot.fer.
const FEROS_BIGHEAP_BASE: u64 = 0x10_0000_0000; // 64 GiB
const FEROS_BIGHEAP_THRESHOLD: u64 = 56 * 1024 * 1024;

/// Windows imports (fixed list, always emitted whole — see
/// docs/design/WINDOWS-MACOS.md §4.1): (dll, function). Grouped by DLL, in
/// alphabetical order within each DLL; `build_idata` lays them
/// out in this order.
const WIN_IMPORTS: &[(&str, &str)] = &[
    // `std::fs::read_up_to("/dev/urandom")` (crypto::random_bytes).
    ("bcryptprimitives.dll", "ProcessPrng"),
    ("kernel32.dll", "AcquireSRWLockExclusive"),
    ("kernel32.dll", "CloseHandle"),
    ("kernel32.dll", "CreateFileA"),
    ("kernel32.dll", "CreateThread"),
    ("kernel32.dll", "ExitProcess"),
    ("kernel32.dll", "ExitThread"),
    ("kernel32.dll", "GetCommandLineW"),
    ("kernel32.dll", "GetCurrentProcessId"),
    ("kernel32.dll", "GetLastError"),
    ("kernel32.dll", "GetStdHandle"),
    ("kernel32.dll", "GetSystemTimeAsFileTime"),
    ("kernel32.dll", "LocalFree"),
    ("kernel32.dll", "QueryPerformanceCounter"),
    ("kernel32.dll", "QueryPerformanceFrequency"),
    ("kernel32.dll", "ReadFile"),
    ("kernel32.dll", "ReleaseSRWLockExclusive"),
    ("kernel32.dll", "Sleep"),
    ("kernel32.dll", "SleepConditionVariableSRW"),
    ("kernel32.dll", "TryAcquireSRWLockExclusive"),
    ("kernel32.dll", "VirtualAlloc"),
    ("kernel32.dll", "VirtualFree"),
    ("kernel32.dll", "WaitForSingleObject"),
    ("kernel32.dll", "WakeAllConditionVariable"),
    ("kernel32.dll", "WakeConditionVariable"),
    ("kernel32.dll", "WideCharToMultiByte"),
    ("kernel32.dll", "WriteFile"),
    ("shell32.dll", "CommandLineToArgvW"),
    // `std::net` on Windows (docs/design/NET.md §1.9): Winsock 2.
    ("ws2_32.dll", "accept"),
    ("ws2_32.dll", "bind"),
    ("ws2_32.dll", "closesocket"),
    ("ws2_32.dll", "connect"),
    ("ws2_32.dll", "getsockname"),
    ("ws2_32.dll", "ioctlsocket"),
    ("ws2_32.dll", "listen"),
    ("ws2_32.dll", "recv"),
    ("ws2_32.dll", "recvfrom"),
    ("ws2_32.dll", "send"),
    ("ws2_32.dll", "sendto"),
    ("ws2_32.dll", "setsockopt"),
    ("ws2_32.dll", "shutdown"),
    ("ws2_32.dll", "socket"),
    ("ws2_32.dll", "WSADuplicateSocketW"),
    ("ws2_32.dll", "WSAGetLastError"),
    ("ws2_32.dll", "WSAIoctl"),
    ("ws2_32.dll", "WSASocketW"),
    ("ws2_32.dll", "WSAStartup"),
];

/// macOS imports (fixed list, always emitted whole — see
/// docs/design/WINDOWS-MACOS.md §4.5.1): plain libSystem names, in
/// alphabetical order. The Mach-O writer adds the leading
/// underscore (`_mmap`, …) in the lazy-bind stream and the
/// symbol table. `dyld_stub_binder` is NOT in this list: it is
/// bound non-lazily into the `__got` slot (see `write_macho`),
/// and its bind-stream name carries no underscore.
const MAC_IMPORTS: &[&str] = &[
    "chmod",
    "clock_gettime",
    "close",
    "exit",
    "mmap",
    "munmap",
    "nanosleep",
    "open",
    "pthread_attr_destroy",
    "pthread_attr_init",
    "pthread_attr_setstacksize",
    "pthread_cond_broadcast",
    "pthread_cond_init",
    "pthread_cond_signal",
    "pthread_cond_wait",
    "pthread_create",
    "pthread_exit",
    "pthread_join",
    "pthread_mutex_init",
    "pthread_mutex_lock",
    "pthread_mutex_trylock",
    "pthread_mutex_unlock",
    "read",
    "sched_yield",
    "write",
];

/// macOS constants (see docs/design/WINDOWS-MACOS.md §2.5/§4.5).
const MAC_TEXT_VADDR: u64 = 0x1_0000_0000;
const MAC_PAGE: u64 = 0x1000;
/// File offset (== offset from MAC_TEXT_VADDR) where `__text`
/// starts: the 32-byte header + all load commands fit in the
/// first page, so `__text` starts at 0x1000.
const MAC_TEXT_OFF: u64 = 0x1000;
/// `__PAGEZERO` reservation: 4 GiB, no file bytes.
const MAC_PAGEZERO_SIZE: u64 = 0x1_0000_0000;
/// Byte length of the writable tail appended to `.rodata`
/// by `build_rodata` (allocator v2, docs/design/ALLOC-V2.md):
/// `ferra_argc`, `ferra_argv`, `ferra_buckets` (5120 bytes),
/// arena/lock/quarantine quads — 5200 bytes total. The Intel
/// Mach-O writer moves this tail into `__DATA.__data` after the
/// 8-byte image-loader-cache word, so the lazy pointers start
/// at `__data` + 8 + 5200. Mirrors
/// `MAC64_DATA_QUADS_BYTES` (`src/arm64_emit.rs`) for the ARM64
/// writer — the two must stay in sync with `build_rodata`.
/// (B1, fixed 2026-12-10: the writer previously used a 48-byte
/// tail, so `ferra_argc` resolved into read-only `__const`.)
const MAC_DATA_QUADS_BYTES: usize = 5200;

/// PE32+ constants (see docs/design/WINDOWS-MACOS.md §3.3/§5.2).
const PE_IMAGE_BASE: u64 = 0x1400_0000_00;
const PE_SECTION_ALIGN: u64 = 0x1000;
const PE_FILE_ALIGN: u64 = 0x200;
const PE_TEXT_RVA: u64 = 0x1000;

/// A relocation to patch once the layout is known. `pos` is the
/// offset in `.text` of the 4-byte rel32 field itself.
struct Fixup {
    pos: usize,
    target: Target,
}

enum Target {
    /// A code symbol: a user function or a runtime helper.
    Code(String),
    /// A `.rodata` symbol (string literal or runtime constant).
    Data(String),
    /// An IR label inside one function (labels are per-function).
    Label(usize, LabelId),
    /// A local label inside a runtime helper.
    Local(&'static str),
    /// A Windows import: an IAT slot (Windows target only).
    Import(String),
}

struct Emitter {
    /// Compile target (Linux ELF or Windows PE). Decides the
    /// object writer, the entry point, and the OS primitives in
    /// the runtime helpers; the instruction emission is shared.
    target: OsTarget,
    /// FerOS PT_NOTE heap request in bytes (`--feros-heap`);
    /// unused on other targets.
    feros_heap: u64,
    /// Windows: bytes of the `.ico` to embed as `.rsrc` (see `emit_windows`).
    win_icon: Option<Vec<u8>>,
    code: Vec<u8>,
    /// Code symbol name -> offset in `code`.
    syms: HashMap<String, usize>,
    /// (function index, IR label) -> offset in `code`.
    labels: HashMap<(usize, LabelId), usize>,
    /// Peephole: `(code position right after the store, register, temp)` of
    /// the last `mov_reg_to_slot`; a reload of the same temp emitted at that
    /// exact position is redundant. Cleared wherever a jump target may land.
    last_store: Option<(usize, u8, Temp)>,
    /// Register allocation for the function being emitted: per temp, the
    /// register (RBX/R12-R15) holding it or `regalloc::NONE` (stack slot).
    /// Empty when the function has no plan. `FERRA_NO_REGALLOC=1` disables.
    ra: Vec<u8>,
    no_regalloc: bool,
    /// (register, home slot displacement) saved in the prologue of the
    /// current function and restored before `leave`.
    saved_regs: Vec<(u8, i32)>,
    /// Names of IR functions that keep RBX/R12-R15 intact (every function
    /// without inline asm); calls to them need no spill around them.
    reg_preserving: HashSet<String>,
    /// `FERRA_NO_PEEPHOLE=1`: disable the peepholes (A/B comparison).
    no_peephole: bool,
    /// Runtime-helper-local label -> offset in `code`.
    locals: HashMap<&'static str, usize>,
    fixups: Vec<Fixup>,
    rodata: Vec<u8>,
    /// `.rodata` symbol name -> offset in `rodata`.
    data: HashMap<String, usize>,
    /// v3.1.0: freestanding `.data` buffer (mutable runtime state).
    data_buf: Vec<u8>,
    /// v3.1.0: `.data` symbol name -> offset in `data_buf`.
    data2: HashMap<String, usize>,
    /// v3.1.0: (offset of an imm64 field in `code`, absolute symbol).
    abs_fixups: Vec<(usize, String)>,
    /// v3.1.0: absolute symbol name -> value (freestanding layout).
    abs_syms: HashMap<String, u64>,
    /// v3.1.0: first error recorded by an instruction emitter that
    /// cannot return one (`emit_instr` returns `()`); checked by
    /// `finish` / `finish_macos` / the freestanding writer.
    err: Option<String>,
}

impl Emitter {
    fn new() -> Self {
        Self::new_for(OsTarget::Linux)
    }

    fn new_for(target: OsTarget) -> Self {
        Emitter {
            target,
            feros_heap: FEROS_HEAP_SIZE,
            win_icon: None,
            code: Vec::new(),
            syms: HashMap::new(),
            labels: HashMap::new(),
            last_store: None,
            no_peephole: std::env::var_os("FERRA_NO_PEEPHOLE").is_some(),
            ra: Vec::new(),
            no_regalloc: std::env::var_os("FERRA_NO_REGALLOC").is_some(),
            saved_regs: Vec::new(),
            reg_preserving: HashSet::new(),
            locals: HashMap::new(),
            fixups: Vec::new(),
            rodata: Vec::new(),
            data: HashMap::new(),
            err: None,
            data_buf: Vec::new(),
            data2: HashMap::new(),
            abs_fixups: Vec::new(),
            abs_syms: HashMap::new(),
        }
    }

    /// True on the Windows target (PE + Windows API runtime).
    fn is_windows(&self) -> bool {
        self.target == OsTarget::Windows
    }

    /// True on the macOS target (Mach-O + libSystem runtime).
    fn is_macos(&self) -> bool {
        self.target == OsTarget::MacOS
    }

    /// True on the FerOS target (ELF + `int 0x80` runtime).
    fn is_feros(&self) -> bool {
        self.target == OsTarget::FerOS
    }

    /// True when the channel wait is a condition-variable wait
    /// with the box lock held across it (Windows SRWLOCK +
    /// CONDITION_VARIABLE, macOS pthread mutex + pthread_cond_t).
    /// On those targets the sequence counters at channel offsets
    /// 56/64 are not incremented (the words hold condition
    /// variables instead), and the send/recv waits resume at
    /// `cs_check` / `cr_check`, not at the loop head (which
    /// would re-lock). Linux uses futex waits and bumps the
    /// counters instead (see docs/design/WINDOWS-MACOS.md §4.5.3/§5.1).
    fn uses_cond_wait(&self) -> bool {
        self.is_windows() || self.is_macos()
    }

    // ---------- raw output ----------

    fn b(&mut self, byte: u8) {
        self.code.push(byte);
    }

    fn bytes(&mut self, bs: &[u8]) {
        self.code.extend_from_slice(bs);
    }

    fn u32(&mut self, v: u32) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    /// Mark the current position as a code symbol.
    fn sym(&mut self, name: &str) {
        self.last_store = None;
        self.syms.insert(name.to_string(), self.code.len());
    }

    /// Mark the current position as a runtime-local label.
    fn local(&mut self, name: &'static str) {
        self.last_store = None;
        self.locals.insert(name, self.code.len());
    }

    /// Record a rel32 fixup at the current position (4 zero bytes).
    fn fixup(&mut self, target: Target) {
        let pos = self.code.len();
        self.fixups.push(Fixup { pos, target });
        self.u32(0);
    }

    // ---------- encoding helpers ----------

    /// Issue the Linux syscall whose number/arguments the
    /// caller set up. On FerOS there is no `syscall`
    /// instruction path: call the translation trampoline
    /// instead, which maps the Linux number to the FerOS
    /// `int 0x80` ABI (docs/design/FEROS-TARGET.md §3) and
    /// preserves every register except rax/rcx/r11, exactly
    /// like the Linux instruction.
    fn syscall(&mut self) {
        if self.is_feros() {
            self.call_sym("ferra_feros_syscall");
        } else {
            self.bytes(&[0x0F, 0x05]);
        }
    }

    /// FerOS only: raw `int 0x80` with the FerOS syscall
    /// number already in rax and args in rdi/rsi/rdx. The
    /// kernel preserves every register except rax.
    fn int80(&mut self) {
        self.bytes(&[0xCD, 0x80]);
    }

    fn ret(&mut self) {
        self.b(0xC3);
    }

    /// `push %reg` / `pop %reg`.
    fn push_reg(&mut self, reg: u8) {
        if reg >= 8 {
            self.b(0x41);
        }
        self.b(0x50 + (reg & 7));
    }

    fn pop_reg(&mut self, reg: u8) {
        if reg >= 8 {
            self.b(0x41);
        }
        self.b(0x58 + (reg & 7));
    }

    /// `mov $imm32, %reg` (32-bit immediate, zero/sign-extended).
    fn mov_imm32_reg(&mut self, reg: u8, imm: u32) {
        if reg >= 8 {
            self.b(0x49);
        } else {
            self.b(0x48);
        }
        self.b(0xC7);
        self.b(0xC0 + (reg & 7));
        self.u32(imm);
    }

    /// `mov $imm32, %reg32` (32-bit immediate, zero-extended to
    /// 64 bits). Unlike `mov_imm32_reg`, values with the high bit
    /// set stay positive — e.g. GENERIC_READ = 0x80000000 for
    /// `CreateFileA`, which must be exactly 0x80000000, not the
    /// sign-extended 0xFFFFFFFF80000000.
    fn mov_imm32_reg_zext(&mut self, reg: u8, imm: u32) {
        if reg >= 8 {
            self.b(0x41);
        }
        self.b(0xB8 + (reg & 7));
        self.u32(imm);
    }

    /// `mov $imm64, %reg` (full 64-bit immediate).
    fn mov_imm64_reg(&mut self, reg: u8, imm: u64) {
        if reg >= 8 {
            self.b(0x49);
        } else {
            self.b(0x48);
        }
        self.b(0xB8 + (reg & 7));
        self.u64(imm);
    }

    /// `opcode /r %reg, %rm` with mod=11 (both operands registers).
    /// `reg` is the reg field, `rm` the r/m field.
    fn rr(&mut self, opcode: &[u8], reg: u8, rm: u8) {
        self.b(rex(true, reg >= 8, rm >= 8));
        self.bytes(opcode);
        self.b(modrm(3, reg, rm));
    }

    /// `opcode /ext %reg` with mod=11 (F7/FF group: neg/not/inc/
    /// dec/div...). `ext` is the reg field.
    fn reg_op(&mut self, opcode: &[u8], ext: u8, reg: u8) {
        self.b(rex(true, false, reg >= 8));
        self.bytes(opcode);
        self.b(modrm(3, ext, reg));
    }

    /// `op $imm8, %reg` with opcode 0x83: ext 0 = add, 5 = sub,
    /// 6 = xor, 7 = cmp.
    fn imm8_reg(&mut self, ext: u8, reg: u8, imm: u8) {
        self.b(rex(true, false, reg >= 8));
        self.b(0x83);
        self.b(modrm(3, ext, reg));
        self.b(imm);
    }

    /// `shl/shr $imm8, %reg` (opcode 0xC1): ext 4 = shl, 5 = shr.
    fn shift_imm8(&mut self, ext: u8, reg: u8, imm: u8) {
        self.b(rex(true, false, reg >= 8));
        self.b(0xC1);
        self.b(modrm(3, ext, reg));
        self.b(imm);
    }

    /// `shl/shr %cl, %reg` (opcode 0xD3): ext 4 = shl, 5 = shr.
    fn shift_cl(&mut self, ext: u8, reg: u8) {
        self.b(rex(true, false, reg >= 8));
        self.b(0xD3);
        self.b(modrm(3, ext, reg));
    }

    /// `opcode /r` with a `[rbp+disp]` memory operand; `reg` is the
    /// reg field. Picks disp8 when the displacement fits, else
    /// disp32.
    fn mem_rbp(&mut self, opcode: &[u8], reg: u8, disp: i32) {
        self.b(rex(true, reg >= 8, false));
        self.bytes(opcode);
        if (-128..128).contains(&disp) {
            self.b(modrm(1, reg, RBP));
            self.b(disp as u8);
        } else {
            self.b(modrm(2, reg, RBP));
            self.u32(disp as u32);
        }
    }

    /// `opcode /r` with a `[base+disp]` memory operand (`base` is
    /// never rsp or rbp here, so no SIB is needed). `reg` is the
    /// reg field.
    fn mem_base(&mut self, opcode: &[u8], reg: u8, base: u8, disp: i32) {
        debug_assert!(base != RBP);
        self.b(rex(true, reg >= 8, base >= 8));
        self.bytes(opcode);
        // rm=100 (rsp/r12) means a SIB byte follows; the FerOS
        // syscall trampoline loads through r12, so emit the
        // scale=0/index=none/base=100 SIB (0x24) for it.
        let sib = (base & 7) == 4;
        if disp == 0 && (base & 7) == 5 {
            // v1.2: mod=00 with rm=101 is RIP-relative addressing,
            // not `[r13]` — r13 (like rbp) has no no-displacement
            // encoding, so use a disp8 of 0 instead.
            self.b(modrm(1, reg, base));
            self.b(0);
        } else if disp == 0 {
            self.b(modrm(0, reg, base));
            if sib {
                self.b(0x24);
            }
        } else if (-128..128).contains(&disp) {
            self.b(modrm(1, reg, base));
            if sib {
                self.b(0x24);
            }
            self.b(disp as u8);
        } else {
            self.b(modrm(2, reg, base));
            if sib {
                self.b(0x24);
            }
            self.u32(disp as u32);
        }
    }

    /// `movzbq (%base,%rax), %dst` — `dst` is r8/r9 in our runtime.
    /// REX is W+R (the reg field is extended; the SIB base is not,
    /// so no B bit — 0x49 here would turn the base into r12/r15).
    fn movzbq_indexed(&mut self, dst: u8, base: u8) {
        debug_assert!(dst >= 8);
        self.b(0x4C);
        self.bytes(&[0x0F, 0xB6]);
        self.b(modrm(0, dst, 4));
        // SIB: scale 1, index rax, base.
        self.b(base & 7);
    }

    /// B0b: `movzbq (%base), %dst` — a single byte at the address
    /// in `base`, zero-extended. `base` is a low register here
    /// (`%rax` in the `contains`/`find` helpers); `dst` may be an
    /// extended register (r8/r9/r10).
    fn movzbq_base(&mut self, dst: u8, base: u8) {
        debug_assert!(base < 8);
        self.b(rex(true, dst >= 8, false));
        self.bytes(&[0x0F, 0xB6]);
        self.b(modrm(0, dst, base));
    }

    /// `lea <data symbol>(%rip), %reg`.
    fn lea_rip(&mut self, reg: u8, symbol: &str) {
        self.b(rex(true, reg >= 8, false));
        self.b(0x8D);
        self.b(modrm(0, reg, 5));
        self.fixup(Target::Data(symbol.to_string()));
    }

    /// v1.2: `lea <code symbol>(%rip), %reg` — the address of a
    /// function or runtime helper (used by `FnAddr` for thread
    /// entry points). Unlike `lea_rip`, the target is a code
    /// symbol, resolved from `syms`.
    fn lea_code_rip(&mut self, reg: u8, symbol: &str) {
        self.b(rex(true, reg >= 8, false));
        self.b(0x8D);
        self.b(modrm(0, reg, 5));
        self.fixup(Target::Code(symbol.to_string()));
    }

    /// `mov %reg, <data symbol>(%rip)` (store to a `.rodata` quad,
    /// Phase 7: `_start` writes `ferra_argc`/`ferra_argv`).
    fn store_rip(&mut self, reg: u8, symbol: &str) {
        self.b(rex(true, reg >= 8, false));
        self.b(0x89);
        self.b(modrm(0, reg, 5));
        self.fixup(Target::Data(symbol.to_string()));
    }

    /// `mov <data symbol>(%rip), %reg` (load a `.rodata` quad,
    /// Phase 7: `ferra_args` reads `ferra_argc`/`ferra_argv`).
    fn load_rip(&mut self, reg: u8, symbol: &str) {
        self.b(rex(true, reg >= 8, false));
        self.b(0x8B);
        self.b(modrm(0, reg, 5));
        self.fixup(Target::Data(symbol.to_string()));
    }

    /// `call <code symbol>`.
    fn call_sym(&mut self, name: &str) {
        self.b(0xE8);
        self.fixup(Target::Code(name.to_string()));
    }

    /// Begin a Windows API call (see docs/design/WINDOWS-MACOS.md §3.2):
    /// save rbp, force 16-byte stack alignment, reserve 32 bytes
    /// of shadow space + 8 bytes per stack argument (args 5+) +
    /// 16 bytes of guard, so the shadow space never overlaps
    /// saved registers or rbp-frame locals above rbp. Call this
    /// AFTER moving the API arguments into rcx/rdx/r8/r9 — the
    /// prologue touches only rsp/rbp. `stack_args` is the number
    /// of arguments passed on the stack (0 for most APIs, 1 for
    /// WriteFile, 2 for CreateThread, 3 for CreateFileA, 4 for
    /// WideCharToMultiByte). Must be paired with exactly one
    /// `win_call`. The rsp parity at this point does not matter.
    /// RULE: the prologue re-points %rbp, so any frame-relative
    /// value (`mem_rbp`) a call needs must be loaded into a
    /// register BEFORE this call — a load after it reads the
    /// wrong slot (this bit the second WideCharToMultiByte call
    /// in `emit_init_args`: garbage buf/size, empty argv).
    fn win_prologue(&mut self, stack_args: u32) {
        self.push_reg(RBP); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.bytes(&[0x48, 0x83, 0xE4, 0xF0]); // and $-16, %rsp
        // rsp must stay 16-aligned at the call: round odd stack-arg counts up.
        let reserve = (48 + 8 * stack_args + 15) & !15;
        if reserve <= 127 {
            self.bytes(&[0x48, 0x83, 0xEC]); // sub $reserve, %rsp
            self.b(reserve as u8);
        } else {
            self.b(0x48);
            self.b(0x81);
            self.b(0xEC); // sub $reserve, %rsp
            self.u32(reserve);
        }
    }

    /// `call qword ptr [rip + IAT(name)]`, then restore rsp/rbp
    /// saved by `win_prologue`. The stack arguments (if any) must
    /// already be stored at 32(%rsp), 40(%rsp), ... — i.e. after
    /// the prologue, before this call. rax holds the API return
    /// value; all other registers are preserved except the Win64
    /// caller-saved ones (rax, rcx, rdx, r8-r11).
    fn win_call(&mut self, name: &str) {
        self.b(0xFF);
        self.b(0x15);
        self.fixup(Target::Import(name.to_string()));
        self.rr(&[0x89], RBP, RSP); // mov %rbp, %rsp
        self.pop_reg(RBP); // pop %rbp
    }

    /// `call <__stubs slot for _name>` (macOS, see
    /// docs/design/WINDOWS-MACOS.md §2.5.4/§5.3): a plain System V call —
    /// no shadow space, no alignment shim, no `rbp`-repointing
    /// prologue. The caller MUST have `%rsp % 16 == 0` before
    /// this call (the ordinary System V rule): every macOS call
    /// site in this file is audited for it, because a misaligned
    /// stack is the classic silent macOS crash (SSE in libSystem
    /// faults on a misaligned stack). At a runtime-helper entry
    /// `%rsp % 16 == 8` (a return address was pushed), so a site
    /// with no pushes since entry must push one word (or `sub
    /// $8, %rsp`) first; a site after an odd number of pushes is
    /// already aligned. `name` is the plain libSystem name
    /// (`mmap`, not `_mmap`); the writer adds the underscore.
    fn mac_call(&mut self, name: &str) {
        self.b(0xE8);
        self.fixup(Target::Import(name.to_string()));
    }

    /// `mov %reg, disp(%rsp)` (64-bit store to a stack slot — a
    /// Win64 stack argument, or a scratch slot below the shadow
    /// space). `disp` must fit in a byte.
    fn mov_reg_rsp(&mut self, reg: u8, disp: i32) {
        debug_assert!((-128..128).contains(&disp));
        self.b(rex(true, reg >= 8, false));
        self.b(0x89);
        self.b(modrm(1, reg, 4)); // mod=01, rm=100 (SIB follows)
        self.b(0x24); // SIB: scale 0, index none, base rsp
        self.b(disp as u8);
    }

    /// `movq $imm, disp(%rsp)` — store a sign-extended 32-bit
    /// immediate as a full 64-bit stack slot (a NULL Win64 stack
    /// argument). `disp` must fit in a byte.
    fn mov_imm32_rsp(&mut self, disp: i32, imm: u32) {
        debug_assert!((-128..128).contains(&disp));
        self.bytes(&[0x48, 0xC7, 0x44, 0x24]);
        self.b(disp as u8);
        self.u32(imm);
    }

    /// `mov %eax, %eax`: zero-extend the low 32 bits of %rax
    /// into the full register. Needed after loading a DWORD the
    /// OS wrote (a ReadFile/WriteFile byte count): the API writes
    /// only 4 bytes, so the upper 32 bits of the 8-byte stack
    /// slot are stale garbage — using the qword as-is corrupts
    /// lengths (the wc read bug: a garbage `len` made the second
    /// ReadFile use a wild buffer/length).
    fn zext_eax(&mut self) {
        self.bytes(&[0x89, 0xC0]); // mov %eax, %eax
    }

    /// `lea (%base, %index), %dst` — the box + offset address
    /// for the futex/CV helpers. All three registers are 0-7
    /// (rdi/rsi/rdx/rcx) at the call sites; `dst` may equal
    /// `base` (the lea reads both inputs before writing).
    fn lea_base_index(&mut self, dst: u8, base: u8, index: u8) {
        debug_assert!(dst < 8 && base < 8 && index < 8);
        self.b(0x48); // REX.W
        self.b(0x8D); // lea
        self.b(modrm(0, dst, 4)); // mod=00, rm=100 (SIB follows)
        self.b((index << 3) | base); // SIB: scale 0, index, base
    }

    /// `jmp <code symbol>` (near, rel32).
    fn jmp_code(&mut self, name: &str) {
        self.b(0xE9);
        self.fixup(Target::Code(name.to_string()));
    }

    /// `jmp <IR label>` (near, rel32).
    fn jmp_label(&mut self, f: usize, label: LabelId) {
        self.b(0xE9);
        self.fixup(Target::Label(f, label));
    }

    /// `j<cc> <IR label>` (near, rel32).
    fn jcc_label(&mut self, cc: u8, f: usize, label: LabelId) {
        self.b(0x0F);
        self.b(cc);
        self.fixup(Target::Label(f, label));
    }

    /// `j<cc> <code symbol>` (near, rel32).
    fn jcc_code(&mut self, cc: u8, name: &str) {
        self.b(0x0F);
        self.b(cc);
        self.fixup(Target::Code(name.to_string()));
    }

    /// `jmp <runtime-local label>` (near, rel32).
    fn jmp_local(&mut self, name: &'static str) {
        self.b(0xE9);
        self.fixup(Target::Local(name));
    }

    /// `j<cc> <runtime-local label>` (near, rel32).
    fn jcc_local(&mut self, cc: u8, name: &'static str) {
        self.b(0x0F);
        self.b(cc);
        self.fixup(Target::Local(name));
    }

    // ---------- stack slots ----------

    /// Stack slot of a temp: temp `t` lives at `-8*(t+1)(%rbp)`.
    fn slot_disp(t: Temp) -> i32 {
        -8 * (t as i32 + 1)
    }

    /// Register holding `t` in the current function, if allocated.
    fn reg_of(&self, t: Temp) -> Option<u8> {
        match self.ra.get(t as usize) {
            Some(&r) if r != crate::regalloc::NONE => Some(r),
            _ => None,
        }
    }

    /// Register to read `t` from: its allocated register, else
    /// `scratch` loaded from the slot.
    fn use_reg(&mut self, t: Temp, scratch: u8) -> u8 {
        match self.reg_of(t) {
            Some(r) => r,
            None => {
                self.mov_slot_to_reg(t, scratch);
                scratch
            }
        }
    }

    /// Register to compute `t` into: its allocated register, else
    /// `scratch` (then `mov_reg_to_slot(scratch, t)` stores it).
    fn def_reg(&self, t: Temp, scratch: u8) -> u8 {
        self.reg_of(t).unwrap_or(scratch)
    }

    /// Store a computed value held in `reg` into `t` unless it
    /// was computed straight into its allocated register.
    fn def_done(&mut self, t: Temp, reg: u8) {
        if self.reg_of(t) != Some(reg) {
            self.mov_reg_to_slot(reg, t);
        }
    }

    /// `mov $val, %reg` with the shortest encoding that sets all 64 bits.
    fn mov_const(&mut self, reg: u8, val: i64) {
        if (0..=u32::MAX as i64).contains(&val) {
            self.mov_imm32_reg_zext(reg, val as u32);
        } else if (i32::MIN as i64..0).contains(&val) {
            self.mov_imm32_reg(reg, val as i32 as u32);
        } else {
            self.mov_imm64_reg(reg, val as u64);
        }
    }

    /// `op reg, <temp>` where `<temp>` is a register or its slot
    /// (`opcode` is the `r64, r/m64` form: add/sub/and/or/xor/cmp/imul).
    fn op_reg_temp(&mut self, opcode: &[u8], reg: u8, t: Temp) {
        match self.reg_of(t) {
            Some(r) => self.rr(opcode, reg, r),
            None => self.mem_rbp(opcode, reg, Self::slot_disp(t)),
        }
    }

    fn mov_reg_to_slot(&mut self, reg: u8, t: Temp) {
        if let Some(r) = self.reg_of(t) {
            if r != reg {
                self.rr(&[0x89], reg, r); // mov %reg, %r
            }
            return;
        }
        self.mem_rbp(&[0x89], reg, Self::slot_disp(t));
        self.last_store = Some((self.code.len(), reg, t));
    }

    fn mov_slot_to_reg(&mut self, t: Temp, reg: u8) {
        if let Some(r) = self.reg_of(t) {
            if r != reg {
                self.rr(&[0x89], r, reg); // mov %r, %reg
            }
            return;
        }
        // Peephole: `mov %r, slot; mov slot, %r2` -> drop the reload
        // (or reg-reg move). `FERRA_NO_PEEPHOLE=1` disables, for A/B.
        if let Some((pos, r, st)) = self.last_store {
            if pos == self.code.len() && st == t && !self.no_peephole {
                if r != reg {
                    self.rr(&[0x89], r, reg); // mov %r, %reg
                }
                return;
            }
        }
        self.mem_rbp(&[0x8B], reg, Self::slot_disp(t));
    }

    /// v3.1.0: load `size` bytes from the address in `reg` back into
    /// `reg` (sign-extended when `signed`). `reg` must be a low
    /// register (RAX here). Encodings: `movzbq`/`movsbq` (0F B6/BE),
    /// `movzwq`/`movswq` (0F B7/BF), `movl` (8B, zero-extends) /
    /// `movslq` (48 63), `movq` (48 8B).
    fn load_sized_reg(&mut self, reg: u8, size: u8, signed: bool) {
        match (size, signed) {
            (1, false) => self.mem_base(&[0x0F, 0xB6], reg, reg, 0),
            (1, true) => self.mem_base(&[0x0F, 0xBE], reg, reg, 0),
            (2, false) => self.mem_base(&[0x0F, 0xB7], reg, reg, 0),
            (2, true) => self.mem_base(&[0x0F, 0xBF], reg, reg, 0),
            (4, false) => {
                self.b(0x8B);
                self.b(modrm(0, reg, reg));
            }
            (4, true) => self.mem_base(&[0x63], reg, reg, 0),
            (8, _) => self.mem_base(&[0x8B], reg, reg, 0),
            _ => unreachable!("bad sized-load width {size}"),
        }
    }

    /// v3.1.0: store the low `size` bytes of `src` to the address in
    /// `addr` (`movb`/`movw`/`movl`/`movq`). Both must be low
    /// registers (RAX/RCX here).
    fn store_sized_reg(&mut self, addr: u8, src: u8, size: u8) {
        match size {
            1 => {
                self.b(0x88);
                self.b(modrm(0, src, addr));
            }
            2 => {
                self.b(0x66);
                self.b(0x89);
                self.b(modrm(0, src, addr));
            }
            4 => {
                self.b(0x89);
                self.b(modrm(0, src, addr));
            }
            8 => {
                self.b(0x48);
                self.b(0x89);
                self.b(modrm(0, src, addr));
            }
            _ => unreachable!("bad sized-store width {size}"),
        }
    }

    // ---------- SSE (v1.1 floats) ----------

    /// `movsd [rbp+disp], %xmmN` (load) or `movsd %xmmN,
    /// [rbp+disp]` (store): F2 0F 10/11 /r, no REX (the operand
    /// size is fixed at 64 bits). `xmm` must be a low register
    /// (0/1 here).
    fn movsd_mem(&mut self, load: bool, xmm: u8, t: Temp) {
        debug_assert!(xmm < 8);
        self.b(0xF2);
        self.b(0x0F);
        self.b(if load { 0x10 } else { 0x11 });
        let disp = Self::slot_disp(t);
        if (-128..128).contains(&disp) {
            self.b(modrm(1, xmm, RBP));
            self.b(disp as u8);
        } else {
            self.b(modrm(2, xmm, RBP));
            self.u32(disp as u32);
        }
    }

    /// `movsd [rbp+disp], %xmmN` (load a slot's f64 bits).
    fn movsd_slot_to_xmm(&mut self, xmm: u8, t: Temp) {
        self.movsd_mem(true, xmm, t);
    }

    /// `movsd %xmmN, [rbp+disp]` (store f64 bits into a slot).
    fn movsd_xmm_to_slot(&mut self, xmm: u8, t: Temp) {
        self.movsd_mem(false, xmm, t);
    }

    /// `cvtsi2sd %xmmN, [rbp+disp]` (64-bit int in the slot):
    /// F2 REX.W 0F 2A /r.
    fn cvtsi2sd_slot_to_xmm(&mut self, xmm: u8, t: Temp) {
        debug_assert!(xmm < 8);
        self.b(0xF2);
        self.b(0x48);
        self.bytes(&[0x0F, 0x2A]);
        let disp = Self::slot_disp(t);
        if (-128..128).contains(&disp) {
            self.b(modrm(1, xmm, RBP));
            self.b(disp as u8);
        } else {
            self.b(modrm(2, xmm, RBP));
            self.u32(disp as u32);
        }
    }

    // ---------- layout ----------

    /// Build `.rodata`, mirroring codegen.rs: each interned string
    /// is an 8-byte length quad followed by the bytes, aligned to 8,
    /// with the label pointing at the first byte; then the runtime
    /// constants (`true`, `false`, newline, panic messages).
    fn build_rodata(&mut self, prog: &IrProgram) {
        for s in &prog.strings {
            while self.rodata.len() % 8 != 0 {
                self.rodata.push(0);
            }
            self.rodata
                .extend_from_slice(&(s.bytes.len() as u64).to_le_bytes());
            self.data.insert(s.label.clone(), self.rodata.len());
            self.rodata.extend_from_slice(&s.bytes);
        }
        for (label, bytes) in [
            (".Lferra_true", b"true".as_slice()),
            (".Lferra_false", b"false".as_slice()),
            (".Lferra_nl", b"\n".as_slice()),
            (".Lferra_divzero", b"attempt to divide by zero\n".as_slice()),
            (".Lferra_index", b"index out of bounds\n".as_slice()),
            (".Lferra_oom", b"out of memory\n".as_slice()),
            // v1.3: channel panics (see docs/design/V1.3.md §2.4).
            (
                ".Lferra_chan_closed",
                b"send on closed channel\n".as_slice(),
            ),
            (
                ".Lferra_chan_cap",
                b"channel capacity must be positive\n".as_slice(),
            ),
            // v3.2: `Mutex` poisoning (see docs/design/V3.2.md §5.2).
            (
                ".Lferra_mutex_poisoned",
                b"mutex is poisoned\n".as_slice(),
            ),
        ] {
            self.data.insert(label.to_string(), self.rodata.len());
            self.rodata.extend_from_slice(bytes);
        }
        // Phase 7: the `Err` payloads of `std::fs::read_to_string`,
        // length-prefixed like the interned strings (they are read
        // through `ferra_string_from`). B0b adds the `Err` payloads
        // of `std::fs::write` / `write_bytes` and `set_executable`.
        for (label, bytes) in [
            (".Lferra_open_err", b"cannot open file".as_slice()),
            (".Lferra_read_err", b"cannot read file".as_slice()),
            (".Lferra_write_err", b"cannot write file".as_slice()),
            (
                ".Lferra_chmod_err",
                b"cannot set executable".as_slice(),
            ),
            // v2.0 port (P0): the `Err` payloads of the three new
            // std functions `create_dir_all` / `read_dir` /
            // `current_dir`.
            (
                ".Lferra_mkdir_err",
                b"cannot create directory".as_slice(),
            ),
            (
                ".Lferra_readdir_err",
                b"cannot read directory".as_slice(),
            ),
            (
                ".Lferra_getcwd_err",
                b"cannot get current directory".as_slice(),
            ),
            // v3.4 (docs/design/V3.4.md §7): the `Err` payloads
            // of the two new std functions `remove_file` /
            // `remove_dir` (`file not found` is shared).
            (
                ".Lferra_notfound_err",
                b"file not found".as_slice(),
            ),
            (
                ".Lferra_remove_err",
                b"cannot remove file".as_slice(),
            ),
            (
                ".Lferra_rmdir_err",
                b"cannot remove directory".as_slice(),
            ),
            // LSP port (P0): the `Err` payloads of the two new
            // stdin std functions.
            (".Lferra_stdin_eof", b"eof".as_slice()),
            (
                ".Lferra_stdin_read_err",
                b"cannot read stdin".as_slice(),
            ),
            (
                ".Lferra_stdin_size_err",
                b"invalid read size".as_slice(),
            ),
            // v4.7: std::io fd Err payloads.
            (".Lferra_io_read_err", b"cannot read fd".as_slice()),
            (".Lferra_io_write_err", b"cannot write fd".as_slice()),
            (".Lferra_io_close_err", b"cannot close fd".as_slice()),
            // `std::net` (docs/design/NET.md §1.4): the `Err` payloads of the
            // socket builtins, length-prefixed like the interned
            // strings (read through `ferra_string_from`).
            (".Lferra_net_invalid_addr", b"invalid address".as_slice()),
            (
                ".Lferra_net_bind_err",
                b"cannot bind address".as_slice(),
            ),
            (
                ".Lferra_net_connect_err",
                b"cannot connect".as_slice(),
            ),
            (".Lferra_net_accept_err", b"accept failed".as_slice()),
            (".Lferra_net_read_err", b"read failed".as_slice()),
            (
                ".Lferra_net_readsize_err",
                b"invalid read size".as_slice(),
            ),
            (".Lferra_net_write_err", b"write failed".as_slice()),
            (".Lferra_net_send_err", b"send failed".as_slice()),
            (".Lferra_net_recv_err", b"recv failed".as_slice()),
            (".Lferra_net_utf8_err", b"invalid utf-8".as_slice()),
            // v4.2 (docs/design/V4.2.md §1.4): the new `std::net`
            // error strings.
            (".Lferra_net_shutdown_err", b"shutdown failed".as_slice()),
            (
                ".Lferra_net_invalid_shutdown",
                b"invalid shutdown".as_slice(),
            ),
            (".Lferra_net_clone_err", b"clone failed".as_slice()),
            (
                ".Lferra_net_invalid_timeout",
                b"invalid timeout".as_slice(),
            ),
            (
                ".Lferra_net_set_timeout_err",
                b"cannot set timeout".as_slice(),
            ),
            (
                ".Lferra_net_set_nb_err",
                b"cannot set nonblocking".as_slice(),
            ),
            (".Lferra_net_would_block", b"would block".as_slice()),
            (".Lferra_net_timed_out", b"timed out".as_slice()),
            (
                ".Lferra_net_local_addr_err",
                b"cannot get local address".as_slice(),
            ),
        ] {
            while self.rodata.len() % 8 != 0 {
                self.rodata.push(0);
            }
            self.rodata
                .extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            self.data.insert(label.to_string(), self.rodata.len());
            self.rodata.extend_from_slice(bytes);
        }
        // Phase 7: two writable quads for argc/argv, written by
        // `_start` and read by `ferra_args`. The single segment is
        // R+W+X, so these are writable at runtime even though they
        // live in `.rodata`.
        // v4.0: `dyn Trait` vtables (§8.2) — one region per
        // (trait, concrete type) pair, `[kind, drop, method_0, ...]`,
        // 8 bytes per slot. The slots start zeroed and are filled
        // by `ferra_dyn_vtables_init` at startup: rodata holds no
        // relocations, so the function addresses cannot be baked
        // in here (see `emit_dyn_vtables_init`).
        for (tr, concrete, _kind, fns) in &prog.dyn_vtables {
            while self.rodata.len() % 8 != 0 {
                self.rodata.push(0);
            }
            let label = format!(
                "__vtable_{tr}_{}",
                crate::ast::type_mangle(concrete)
            );
            self.data.insert(label, self.rodata.len());
            self.rodata
                .extend_from_slice(&vec![0u8; 8 * (fns.len() + 1)]);
        }
        while self.rodata.len() % 8 != 0 {
            self.rodata.push(0);
        }
        let argc_off = self.rodata.len();
        self.data.insert("ferra_argc".to_string(), argc_off);
        self.data.insert("ferra_argv".to_string(), argc_off + 8);
        // Allocator v2 state (docs/design/ALLOC-V2.md):
        // `ferra_buckets` (640 size-class free-list heads),
        // bump-chunk pointers, allocator lock, quarantine
        // FIFO head/tail/count/bytes. All start zeroed.
        self.data.insert("ferra_buckets".to_string(), argc_off + 16);
        self.data.insert("ferra_arena_cur".to_string(), argc_off + 5136);
        self.data.insert("ferra_arena_end".to_string(), argc_off + 5144);
        self.data.insert("ferra_alloc_lock".to_string(), argc_off + 5152);
        self.data.insert("ferra_q_ring".to_string(), argc_off + 5160);
        self.data.insert("ferra_q_head".to_string(), argc_off + 5168);
        self.data.insert("ferra_q_tail".to_string(), argc_off + 5176);
        self.data.insert("ferra_q_count".to_string(), argc_off + 5184);
        self.data.insert("ferra_q_bytes".to_string(), argc_off + 5192);
        self.rodata.extend_from_slice(&[0u8; 5200]);
        if self.is_feros() {
            // FerOS heap bump pointer/end (initialised by
            // `_start` from the image end + stack reservation),
            // then `ferra_image_end`: the first byte past the
            // file image, from which `_start` derives the stack
            // top and heap bounds (docs/design/FEROS-TARGET.md
            // §2). These two quads are FerOS-only, so the
            // 5200-byte tail the macOS writer assumes is unchanged
            // on every other target.
            self.data
                .insert("ferra_feros_heap_cur".to_string(), argc_off + 5200);
            self.data
                .insert("ferra_feros_heap_end".to_string(), argc_off + 5208);
            self.rodata.extend_from_slice(&[0u8; 16]);
            self.data
                .insert("ferra_image_end".to_string(), self.rodata.len());
        }
        if self.is_windows() {
            // Winsock lazy-init state (docs/design/NET.md §1.9):
            // an SRWLOCK plus a ready flag, both zero-initialised.
            // Windows-only quads past the 5200-byte tail, so the
            // Linux/macOS layouts (and the Ferra-written compiler
            // mirror) are unchanged.
            self.data
                .insert("ferra_wsa_lock".to_string(), argc_off + 5200);
            self.data
                .insert("ferra_wsa_ready".to_string(), argc_off + 5208);
            self.rodata.extend_from_slice(&[0u8; 16]);
        }
    }

    /// Resolve all fixups against the final layout and write the
    /// object file (ELF for Linux, PE for Windows).
    fn finish(mut self, prog: &IrProgram) -> Result<Vec<u8>, String> {
        if let Some(e) = self.err.take() {
            return Err(e);
        }
        self.build_rodata(prog);
        if self.is_windows() {
            let text_rva = PE_TEXT_RVA;
            let rdata_rva = align_up(text_rva + self.code.len() as u64, PE_SECTION_ALIGN);
            let idata_rva = align_up(rdata_rva + self.rodata.len() as u64, PE_SECTION_ALIGN);
            let (idata, iat) = build_idata(idata_rva);
            let text_vaddr = PE_IMAGE_BASE + text_rva;
            let data_vaddr = PE_IMAGE_BASE + rdata_rva;
            self.resolve_fixups(text_vaddr, data_vaddr, Some((&iat, PE_IMAGE_BASE + idata_rva)))?;
            let rsrc = match &self.win_icon {
                Some(ico) => {
                    let rva = align_up(idata_rva + idata.len() as u64, PE_SECTION_ALIGN);
                    Some((build_rsrc(ico, rva)?, rva))
                }
                None => None,
            };
            return Ok(write_pe(
                &self.code,
                &self.rodata,
                &idata,
                text_rva,
                rdata_rva,
                idata_rva,
                rsrc.as_ref().map(|(b, r)| (b.as_slice(), *r)),
            ));
        }
        // Align `.rodata` to 16 bytes: its tail holds the
        // writable quads (`ferra_argc`, arena pointers,
        // `ferra_alloc_lock`), and an unaligned allocator lock
        // word can cross a cache line, turning every `xchg`
        // into a split lock (~15x slower allocation-heavy
        // programs; found via the v4.6 TLS timeouts). The pad
        // sits after the runtime, never executed.
        while self.code.len() % 16 != 0 {
            self.b(0xCC);
        }
        if self.is_feros() {
            let text_vaddr = FEROS_BASE + FEROS_TEXT_OFF;
            let data_vaddr = text_vaddr + self.code.len() as u64;
            self.resolve_fixups(text_vaddr, data_vaddr, None)?;
            return Ok(write_elf_feros(&self.code, &self.rodata, self.feros_heap));
        }
        let text_vaddr = BASE + TEXT_OFF;
        let data_vaddr = text_vaddr + self.code.len() as u64;
        self.resolve_fixups(text_vaddr, data_vaddr, None)?;
        Ok(write_elf(&self.code, &self.rodata))
    }

    /// macOS finish: resolve fixups against the Mach-O layout
    /// (`macho_layout`) and write the Mach-O file. `ident` is
    /// the CodeDirectory identifier (the output file's stem).
    fn finish_macos(mut self, prog: &IrProgram, ident: &str) -> Result<Vec<u8>, String> {
        if let Some(e) = self.err.take() {
            return Err(e);
        }
        self.build_rodata(prog);
        let layout = macho_layout(self.code.len(), self.rodata.len());
        let main_off = *self
            .syms
            .get("main")
            .ok_or_else(|| "internal error: unresolved code symbol `main`".to_string())?;
        self.resolve_fixups_macos(&layout)?;
        Ok(write_macho(
            &self.code,
            &self.rodata,
            &layout,
            main_off,
            ident,
        ))
    }

    /// Patch every rel32 fixup for the macOS target. Code and
    /// local labels resolve against `__text` (as on Linux);
    /// `.rodata` symbols resolve against `__const`, EXCEPT the
    /// writable tail at the rodata end (allocator v2 state),
    /// which live in `__DATA.__data` after the 8-byte
    /// image-loader-cache word; imports resolve to the `__stubs`
    /// slot for that symbol (not an IAT slot as on Windows).
    fn resolve_fixups_macos(&mut self, layout: &MachoLayout) -> Result<(), String> {
        // The writable tail is the last 5200 bytes of the
        // rodata buffer (`build_rodata` appends them last).
        let quads_base = self.rodata.len() - MAC_DATA_QUADS_BYTES;
        for fx in &self.fixups {
            let target = match &fx.target {
                Target::Code(name) => match self.syms.get(name) {
                    Some(&off) => layout.text_vaddr + off as u64,
                    None => {
                        return Err(format!(
                            "internal error: unresolved code symbol `{name}` \
                             (no such function — is `main` missing?)"
                        ))
                    }
                },
                Target::Data(name) => match self.data.get(name) {
                    Some(&off) => {
                        if off >= quads_base {
                            layout.data_vaddr + 8 + (off - quads_base) as u64
                        } else {
                            layout.const_vaddr + off as u64
                        }
                    }
                    None => {
                        return Err(format!(
                            "internal error: unresolved data symbol `{name}`"
                        ))
                    }
                },
                Target::Label(f, l) => match self.labels.get(&(*f, *l)) {
                    Some(&off) => layout.text_vaddr + off as u64,
                    None => {
                        return Err(format!(
                            "internal error: unresolved label L{l} in function {f}"
                        ))
                    }
                },
                Target::Local(name) => match self.locals.get(name) {
                    Some(&off) => layout.text_vaddr + off as u64,
                    None => {
                        return Err(format!(
                            "internal error: unresolved local label `{name}`"
                        ))
                    }
                },
                Target::Import(name) => match MAC_IMPORTS.iter().position(|n| *n == name) {
                    Some(i) => layout.stubs_vaddr + (i * 6) as u64,
                    None => {
                        return Err(format!(
                            "internal error: unresolved macOS import `{name}`"
                        ))
                    }
                }
            };
            // rel32 is relative to the address just past the field.
            let rel = target as i64 - (layout.text_vaddr + fx.pos as u64 + 4) as i64;
            let rel32 = i32::try_from(rel)
                .map_err(|_| "internal error: jump/call target out of range".to_string())?;
            self.code[fx.pos..fx.pos + 4].copy_from_slice(&rel32.to_le_bytes());
        }
        Ok(())
    }

    /// Patch every rel32 fixup. `text_vaddr` / `data_vaddr` are the
    /// virtual addresses of `.text` / `.rodata`; `iat` (Windows
    /// only) maps an import name to its IAT slot's offset within
    /// `.idata`, plus `.idata`'s virtual address.
    fn resolve_fixups(
        &mut self,
        text_vaddr: u64,
        data_vaddr: u64,
        iat: Option<(&HashMap<String, u64>, u64)>,
    ) -> Result<(), String> {
        for fx in &self.fixups {
            let target = match &fx.target {
                Target::Code(name) => match self.syms.get(name) {
                    Some(&off) => text_vaddr + off as u64,
                    None => {
                        return Err(format!(
                            "internal error: unresolved code symbol `{name}` \
                             (no such function — is `main` missing?)"
                        ))
                    }
                },
                Target::Data(name) => match self.data.get(name) {
                    Some(&off) => data_vaddr + off as u64,
                    None => {
                        return Err(format!(
                            "internal error: unresolved data symbol `{name}`"
                        ))
                    }
                },
                Target::Label(f, l) => match self.labels.get(&(*f, *l)) {
                    Some(&off) => text_vaddr + off as u64,
                    None => {
                        return Err(format!(
                            "internal error: unresolved label L{l} in function {f}"
                        ))
                    }
                },
                Target::Local(name) => match self.locals.get(name) {
                    Some(&off) => text_vaddr + off as u64,
                    None => {
                        return Err(format!(
                            "internal error: unresolved local label `{name}`"
                        ))
                    }
                },
                Target::Import(name) => match iat {
                    Some((map, idata_vaddr)) => match map.get(name) {
                        Some(&off) => idata_vaddr + off,
                        None => {
                            return Err(format!(
                                "internal error: unresolved import `{name}`"
                            ))
                        }
                    },
                    None => {
                        return Err(format!(
                            "internal error: import `{name}` used on a non-Windows target"
                        ))
                    }
                }
            };
            // rel32 is relative to the address just past the field.
            let rel = target as i64 - (text_vaddr + fx.pos as u64 + 4) as i64;
            let rel32 = i32::try_from(rel)
                .map_err(|_| "internal error: jump/call target out of range".to_string())?;
            self.code[fx.pos..fx.pos + 4].copy_from_slice(&rel32.to_le_bytes());
        }
        Ok(())
    }
}

/// REX prefix: W + R (reg field extended) + B (r/m field extended).
/// The X bit is never needed: no SIB index is ever extended here.
fn rex(w: bool, r: bool, b: bool) -> u8 {
    0x40 | if w { 8 } else { 0 } | if r { 4 } else { 0 } | if b { 1 } else { 0 }
}

fn modrm(mode: u8, reg: u8, rm: u8) -> u8 {
    (mode << 6) | ((reg & 7) << 3) | (rm & 7)
}

fn put_u16(out: &mut [u8], off: usize, v: u16) {
    out[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

fn put_u32(out: &mut [u8], off: usize, v: u32) {
    out[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

/// Big-endian u32 write: the Mach-O code signature (SuperBlob
/// and CodeDirectory) is big-endian, unlike the rest of the
/// Mach-O file (see docs/design/WINDOWS-MACOS.md §2.5.6).
fn put_u32_be(out: &mut [u8], off: usize, v: u32) {
    out[off..off + 4].copy_from_slice(&v.to_be_bytes());
}

fn put_u64(out: &mut [u8], off: usize, v: u64) {
    out[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

/// ELF64 header + one PT_LOAD program header (R+W+X) + .text +
/// .rodata. No section headers: the kernel only needs the program
/// header to load and run the file.
fn write_elf(code: &[u8], rodata: &[u8]) -> Vec<u8> {
    let total = TEXT_OFF as usize + code.len() + rodata.len();
    let mut out = vec![0u8; total];
    // e_ident: ELF magic, 64-bit, little-endian, version 1, System V.
    out[0] = 0x7F;
    out[1] = b'E';
    out[2] = b'L';
    out[3] = b'F';
    out[4] = 2;
    out[5] = 1;
    out[6] = 1;
    put_u16(&mut out, 16, 2); // e_type: ET_EXEC
    put_u16(&mut out, 18, 62); // e_machine: EM_X86_64
    put_u32(&mut out, 20, 1); // e_version
    put_u64(&mut out, 24, BASE + TEXT_OFF); // e_entry: _start
    put_u64(&mut out, 32, 64); // e_phoff
    put_u64(&mut out, 40, 0); // e_shoff: no sections
    put_u32(&mut out, 48, 0); // e_flags
    put_u16(&mut out, 52, 64); // e_ehsize
    put_u16(&mut out, 54, 56); // e_phentsize
    put_u16(&mut out, 56, 1); // e_phnum
    // Program header at offset 64.
    put_u32(&mut out, 64, 1); // p_type: PT_LOAD
    put_u32(&mut out, 68, 7); // p_flags: R + W + X (Phase 7: the
    // `ferra_argc`/`ferra_argv` quads in .rodata are writable)
    put_u64(&mut out, 72, 0); // p_offset
    put_u64(&mut out, 80, BASE); // p_vaddr
    put_u64(&mut out, 88, BASE); // p_paddr
    put_u64(&mut out, 96, total as u64); // p_filesz
    put_u64(&mut out, 104, total as u64); // p_memsz
    put_u64(&mut out, 112, 0x1000); // p_align
    out[TEXT_OFF as usize..TEXT_OFF as usize + code.len()].copy_from_slice(code);
    out[TEXT_OFF as usize + code.len()..].copy_from_slice(rodata);
    out
}

/// FerOS ELF64: header + PT_LOAD (R+W+X at FEROS_BASE,
/// `p_memsz` extends FEROS_STACK_SIZE past the file for the
/// program stack) + PT_NOTE "FerOS" type 1 requesting
/// `heap_size` of heap above the image top, then .text +
/// .rodata at FEROS_TEXT_OFF. The note sits between the
/// program headers and .text (offset 64 + 2*56 = 176, 28
/// bytes: namesz 6, descsz 8, type 1, "FerOS\0" padded to 8,
/// u64 heap size) — the exact shape the FerOS loader scans
/// for (docs/design/FEROS-TARGET.md §2).
fn write_elf_feros(code: &[u8], rodata: &[u8], heap_size: u64) -> Vec<u8> {
    let total = FEROS_TEXT_OFF as usize + code.len() + rodata.len();
    let mut out = vec![0u8; total];
    out[0] = 0x7F;
    out[1] = b'E';
    out[2] = b'L';
    out[3] = b'F';
    out[4] = 2;
    out[5] = 1;
    out[6] = 1;
    put_u16(&mut out, 16, 2); // e_type: ET_EXEC
    put_u16(&mut out, 18, 62); // e_machine: EM_X86_64
    put_u32(&mut out, 20, 1); // e_version
    put_u64(&mut out, 24, FEROS_BASE + FEROS_TEXT_OFF); // e_entry: _start
    put_u64(&mut out, 32, 64); // e_phoff
    put_u64(&mut out, 40, 0); // e_shoff: no sections
    put_u32(&mut out, 48, 0); // e_flags
    put_u16(&mut out, 52, 64); // e_ehsize
    put_u16(&mut out, 54, 56); // e_phentsize
    put_u16(&mut out, 56, 2); // e_phnum
    // Program header 0 at offset 64: PT_LOAD.
    put_u32(&mut out, 64, 1); // p_type: PT_LOAD
    put_u32(&mut out, 68, 7); // p_flags: R + W + X
    put_u64(&mut out, 72, 0); // p_offset
    put_u64(&mut out, 80, FEROS_BASE); // p_vaddr
    put_u64(&mut out, 88, FEROS_BASE); // p_paddr
    put_u64(&mut out, 96, total as u64); // p_filesz
    put_u64(&mut out, 104, total as u64 + FEROS_STACK_SIZE); // p_memsz
    put_u64(&mut out, 112, 0x1000); // p_align
    // Program header 1 at offset 120: PT_NOTE.
    put_u32(&mut out, 120, 4); // p_type: PT_NOTE
    put_u32(&mut out, 124, 4); // p_flags: R
    put_u64(&mut out, 128, 176); // p_offset: right after the phdrs
    put_u64(&mut out, 136, FEROS_BASE + 176); // p_vaddr
    put_u64(&mut out, 144, FEROS_BASE + 176); // p_paddr
    put_u64(&mut out, 152, 28); // p_filesz
    put_u64(&mut out, 160, 28); // p_memsz
    put_u64(&mut out, 168, 4); // p_align
    // The note itself at offset 176.
    put_u32(&mut out, 176, 6); // namesz: "FerOS\0"
    put_u32(&mut out, 180, 8); // descsz: one u64
    put_u32(&mut out, 184, 1); // type 1: requested heap size
    out[188..194].copy_from_slice(b"FerOS\0");
    put_u64(&mut out, 196, heap_size);
    out[FEROS_TEXT_OFF as usize..FEROS_TEXT_OFF as usize + code.len()]
        .copy_from_slice(code);
    out[FEROS_TEXT_OFF as usize + code.len()..].copy_from_slice(rodata);
    out
}

/// Round `v` up to a multiple of `align` (`align` a power of two).
fn align_up(v: u64, align: u64) -> u64 {
    (v + align - 1) & !(align - 1)
}

/// Build the `.idata` section for the Windows target: the import
/// directory table, the ILT/IAT arrays, the hint/name entries and
/// the DLL names, for every import in `WIN_IMPORTS`. Returns the
/// section bytes and a map from function name to its IAT slot's
/// offset within `.idata` (the fixup resolver adds the section's
/// virtual address). The layout is computed twice (once for the
/// offsets, once for the bytes) so every RVA is known up front.
fn build_idata(idata_rva: u64) -> (Vec<u8>, HashMap<String, u64>) {
    // Group the imports by DLL, preserving WIN_IMPORTS order.
    let mut dlls: Vec<(&str, Vec<&str>)> = Vec::new();
    for (dll, func) in WIN_IMPORTS {
        match dlls.iter_mut().find(|(d, _)| d == dll) {
            Some((_, fns)) => fns.push(func),
            None => dlls.push((dll, vec![*func])),
        }
    }
    let n_dlls = dlls.len();
    // Import directory: one 20-byte entry per DLL + a null entry.
    let dir_size = (n_dlls + 1) * 20;
    let mut off = dir_size;
    // ILT then IAT per DLL (8 bytes per function + a null entry).
    let mut ilt_rvas = Vec::new();
    let mut iat_rvas = Vec::new();
    let mut iat_map: HashMap<String, u64> = HashMap::new();
    for (_, fns) in &dlls {
        ilt_rvas.push(off);
        off += (fns.len() + 1) * 8;
    }
    for (_, fns) in &dlls {
        iat_rvas.push(off);
        for f in fns {
            iat_map.insert(f.to_string(), off as u64);
            off += 8;
        }
        off += 8; // null IAT entry
    }
    // Hint/name entries (2-byte hint + name + NUL, padded to even).
    let mut hint_rvas: Vec<Vec<usize>> = Vec::new();
    for (_, fns) in &dlls {
        let mut per_dll = Vec::new();
        for f in fns {
            per_dll.push(off);
            off += align_up(2 + f.len() as u64 + 1, 2) as usize;
        }
        hint_rvas.push(per_dll);
    }
    // DLL names (NUL-terminated ASCII).
    let mut name_rvas = Vec::new();
    for (dll, _) in &dlls {
        name_rvas.push(off);
        off += dll.len() + 1;
    }
    let mut out = vec![0u8; off];
    // Import directory entries.
    for (i, (_, fns)) in dlls.iter().enumerate() {
        let base = i * 20;
        let _ = fns;
        put_u32(&mut out, base, (idata_rva + ilt_rvas[i] as u64) as u32); // OriginalFirstThunk
        put_u32(&mut out, base + 4, 0); // TimeDateStamp
        put_u32(&mut out, base + 8, 0); // ForwarderChain
        put_u32(&mut out, base + 12, (idata_rva + name_rvas[i] as u64) as u32); // Name
        put_u32(&mut out, base + 16, (idata_rva + iat_rvas[i] as u64) as u32); // FirstThunk
    }
    // ILT and IAT entries: the RVA of the hint/name entry.
    for (i, (_, fns)) in dlls.iter().enumerate() {
        for (j, _) in fns.iter().enumerate() {
            let hint_rva = (idata_rva + hint_rvas[i][j] as u64) as u32;
            put_u32(&mut out, ilt_rvas[i] + j * 8, hint_rva);
            put_u32(&mut out, ilt_rvas[i] + j * 8 + 4, 0);
            put_u32(&mut out, iat_rvas[i] + j * 8, hint_rva);
            put_u32(&mut out, iat_rvas[i] + j * 8 + 4, 0);
        }
    }
    // Hint/name entries: hint 0, then the name + NUL.
    for (i, (_, fns)) in dlls.iter().enumerate() {
        for (j, f) in fns.iter().enumerate() {
            let at = hint_rvas[i][j];
            put_u16(&mut out, at, 0);
            out[at + 2..at + 2 + f.len()].copy_from_slice(f.as_bytes());
        }
    }
    // DLL names.
    for (i, (dll, _)) in dlls.iter().enumerate() {
        let at = name_rvas[i];
        out[at..at + dll.len()].copy_from_slice(dll.as_bytes());
    }
    (out, iat_map)
}

/// Build a `.rsrc` section (placed at `rva`) from the bytes of a `.ico`
/// file: one RT_ICON per ICONDIR entry (ids 1..=n) plus RT_GROUP_ICON id 1,
/// the id Explorer and `LoadImageW(hInst, MAKEINTRESOURCE(1), ..)` use.
/// The entries are copied verbatim (PNG or BMP frames alike); no size,
/// count or content of any particular icon is assumed.
fn build_rsrc(ico: &[u8], rva: u64) -> Result<Vec<u8>, String> {
    fn rd16(b: &[u8], o: usize) -> usize {
        u16::from_le_bytes([b[o], b[o + 1]]) as usize
    }
    fn rd32(b: &[u8], o: usize) -> usize {
        u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as usize
    }
    // IMAGE_RESOURCE_DIRECTORY with `n` ID entries, then the entries.
    fn dir(out: &mut Vec<u8>, entries: &[(u32, u32, bool)]) {
        out.extend_from_slice(&[0u8; 12]);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for &(id, off, sub) in entries {
            out.extend_from_slice(&id.to_le_bytes());
            out.extend_from_slice(&(off | if sub { 0x8000_0000 } else { 0 }).to_le_bytes());
        }
    }
    if ico.len() < 6 || rd16(ico, 0) != 0 || rd16(ico, 2) != 1 {
        return Err("icon: not an .ico file (bad ICONDIR header)".to_string());
    }
    let n = rd16(ico, 4);
    if n == 0 || ico.len() < 6 + 16 * n {
        return Err("icon: .ico has no images or a truncated directory".to_string());
    }
    let mut imgs: Vec<(usize, usize, usize)> = Vec::new(); // (entry offset, data offset, size)
    for i in 0..n {
        let e = 6 + 16 * i;
        let (size, off) = (rd32(ico, e + 8), rd32(ico, e + 12));
        if size == 0 || off.checked_add(size).map_or(true, |end| end > ico.len()) {
            return Err(format!("icon: image {i} lies outside the .ico file"));
        }
        imgs.push((e, off, size));
    }
    const LANG: u32 = 0x0409;
    let icon_dir = 32usize;
    let grp_dir = icon_dir + 16 + 8 * n;
    let lang0 = grp_dir + 24;
    let grp_lang = lang0 + 24 * n;
    let de0 = grp_lang + 24;
    let mut blob = (de0 + 16 * (n + 1) + 3) & !3;
    let mut blobs: Vec<(usize, usize)> = Vec::new(); // (offset in section, size)
    for &(_, _, size) in &imgs {
        blobs.push((blob, size));
        blob = (blob + size + 3) & !3;
    }
    let grp_size = 6 + 14 * n;
    blobs.push((blob, grp_size));
    let total = (blob + grp_size + 3) & !3;
    let mut out: Vec<u8> = Vec::with_capacity(total);
    dir(&mut out, &[(3, icon_dir as u32, true), (14, grp_dir as u32, true)]);
    let ids: Vec<(u32, u32, bool)> = (0..n).map(|i| (i as u32 + 1, (lang0 + 24 * i) as u32, true)).collect();
    dir(&mut out, &ids);
    dir(&mut out, &[(1, grp_lang as u32, true)]);
    for i in 0..n {
        dir(&mut out, &[(LANG, (de0 + 16 * i) as u32, false)]);
    }
    dir(&mut out, &[(LANG, (de0 + 16 * n) as u32, false)]);
    for &(off, size) in &blobs {
        out.extend_from_slice(&((rva as usize + off) as u32).to_le_bytes());
        out.extend_from_slice(&(size as u32).to_le_bytes());
        out.extend_from_slice(&[0u8; 8]); // CodePage, Reserved
    }
    out.resize(blobs[0].0, 0);
    for (i, &(_, off, size)) in imgs.iter().enumerate() {
        out.extend_from_slice(&ico[off..off + size]);
        out.resize(blobs[i + 1].0, 0);
    }
    // GRPICONDIR: reserved, type 1, count; then per image the first 8
    // ICONDIRENTRY bytes, the size, and the RT_ICON id.
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(n as u16).to_le_bytes());
    for (i, &(e, _, size)) in imgs.iter().enumerate() {
        out.extend_from_slice(&ico[e..e + 8]);
        out.extend_from_slice(&(size as u32).to_le_bytes());
        out.extend_from_slice(&(i as u16 + 1).to_le_bytes());
    }
    out.resize(total, 0);
    Ok(out)
}

/// PE32+ header + 3 sections (.text, .rdata, .idata), plus `.rsrc` when an
/// icon is given. No debug
/// directory, no resources, no relocations (the image is loaded
/// at its preferred base; ASLR still applies via the
/// DllCharacteristics flag — the loader rebases by fixing up the
/// IAT, and the code is fully RIP-relative, so no base relocs
/// are needed). Entry point is the first byte of .text.
fn write_pe(
    code: &[u8],
    rodata: &[u8],
    idata: &[u8],
    text_rva: u64,
    rdata_rva: u64,
    idata_rva: u64,
    rsrc: Option<(&[u8], u64)>,
) -> Vec<u8> {
    let nsec: u64 = if rsrc.is_some() { 4 } else { 3 };
    let headers_size = align_up(0x80 + 4 + 20 + 240 + nsec * 40, PE_FILE_ALIGN);
    let text_off = headers_size;
    let text_raw = align_up(code.len() as u64, PE_FILE_ALIGN);
    let rdata_off = text_off + text_raw;
    let rdata_raw = align_up(rodata.len() as u64, PE_FILE_ALIGN);
    let idata_off = rdata_off + rdata_raw;
    let idata_raw = align_up(idata.len() as u64, PE_FILE_ALIGN);
    let rsrc_off = idata_off + idata_raw;
    let rsrc_raw = rsrc.map_or(0, |(b, _)| align_up(b.len() as u64, PE_FILE_ALIGN));
    let total = (rsrc_off + rsrc_raw) as usize;
    let image_end = match rsrc {
        Some((b, rva)) => rva + b.len() as u64,
        None => idata_rva + idata.len() as u64,
    };
    let size_of_image = align_up(image_end, PE_SECTION_ALIGN) as u32;
    let mut out = vec![0u8; total];
    // DOS header: MZ, e_lfanew = 0x80.
    out[0] = b'M';
    out[1] = b'Z';
    put_u32(&mut out, 0x3C, 0x80);
    // DOS stub message at 0x40.
    let stub = b"This program cannot be run in DOS mode.\r\n$";
    out[0x40..0x40 + stub.len()].copy_from_slice(stub);
    // PE signature at 0x80.
    out[0x80..0x84].copy_from_slice(b"PE\0\0");
    // COFF header at 0x84.
    put_u16(&mut out, 0x84, 0x8664); // Machine: x86-64
    put_u16(&mut out, 0x86, nsec as u16); // NumberOfSections
    put_u32(&mut out, 0x88, 0); // TimeDateStamp
    put_u32(&mut out, 0x8C, 0); // PointerToSymbolTable
    put_u32(&mut out, 0x90, 0); // NumberOfSymbols
    put_u16(&mut out, 0x94, 240); // SizeOfOptionalHeader
    put_u16(&mut out, 0x96, 0x0022); // Characteristics: executable, large-address-aware
    // Optional header (PE32+) at 0x98.
    let o = 0x98usize;
    put_u16(&mut out, o, 0x20B); // Magic: PE32+
    out[o + 2] = 0; // MajorLinkerVersion
    out[o + 3] = 0; // MinorLinkerVersion
    put_u32(&mut out, o + 4, align_up(code.len() as u64, PE_FILE_ALIGN) as u32); // SizeOfCode
    put_u32(&mut out, o + 8, (align_up(rodata.len() as u64, PE_FILE_ALIGN) + align_up(idata.len() as u64, PE_FILE_ALIGN) + rsrc_raw) as u32); // SizeOfInitializedData
    put_u32(&mut out, o + 12, 0); // SizeOfUninitializedData
    put_u32(&mut out, o + 16, text_rva as u32); // AddressOfEntryPoint
    put_u32(&mut out, o + 20, text_rva as u32); // BaseOfCode
    put_u64(&mut out, o + 24, PE_IMAGE_BASE); // ImageBase
    put_u32(&mut out, o + 32, PE_SECTION_ALIGN as u32); // SectionAlignment
    put_u32(&mut out, o + 36, PE_FILE_ALIGN as u32); // FileAlignment
    put_u16(&mut out, o + 40, 6); // MajorOperatingSystemVersion
    put_u16(&mut out, o + 42, 0);
    put_u16(&mut out, o + 44, 0); // MajorImageVersion
    put_u16(&mut out, o + 46, 0);
    put_u16(&mut out, o + 48, 6); // MajorSubsystemVersion
    put_u16(&mut out, o + 50, 0);
    put_u32(&mut out, o + 52, 0); // Win32VersionValue
    put_u32(&mut out, o + 56, size_of_image); // SizeOfImage
    put_u32(&mut out, o + 60, headers_size as u32); // SizeOfHeaders
    put_u32(&mut out, o + 64, 0); // CheckSum (optional for executables)
    put_u16(&mut out, o + 68, 3); // Subsystem: console
    put_u16(&mut out, o + 70, 0x8160); // DllCharacteristics: NX + ASLR + ...
    // 64 MiB reserve (virtual only): Ferra frames run to
    // hundreds of KiB (one 8-byte slot per temp), so the old
    // 1 MiB reserve overflowed on deep browser call chains;
    // CreateThread with size 0 inherits these values too.
    put_u64(&mut out, o + 72, 0x4000000); // SizeOfStackReserve (64 MiB)
    put_u64(&mut out, o + 80, 0x10000); // SizeOfStackCommit (64 KiB)
    put_u64(&mut out, o + 88, 0x100000); // SizeOfHeapReserve (1 MiB)
    put_u64(&mut out, o + 96, 0x1000); // SizeOfHeapCommit (4 KiB)
    put_u32(&mut out, o + 104, 0); // LoaderFlags
    put_u32(&mut out, o + 108, 16); // NumberOfRvaAndSizes
    // Data directories: [0] export (empty), [1] import.
    put_u32(&mut out, o + 112 + 8, idata_rva as u32); // Import RVA
    put_u32(&mut out, o + 112 + 12, idata.len() as u32); // Import size
    if let Some((b, rva)) = rsrc {
        put_u32(&mut out, o + 112 + 16, rva as u32); // Resource RVA
        put_u32(&mut out, o + 112 + 20, b.len() as u32); // Resource size
    }
    // Section headers at o + 240.
    let sh = o + 240;
    // .text: code, execute + read.
    out[sh..sh + 8].copy_from_slice(b".text\0\0\0");
    put_u32(&mut out, sh + 8, code.len() as u32); // VirtualSize
    put_u32(&mut out, sh + 12, text_rva as u32); // VirtualAddress
    put_u32(&mut out, sh + 16, text_raw as u32); // SizeOfRawData
    put_u32(&mut out, sh + 20, text_off as u32); // PointerToRawData
    put_u32(&mut out, sh + 36, 0x6000_0020); // Characteristics: CODE | EXECUTE | READ
    // .rdata: rodata + writable quads (the `ferra_argc` /
    // `ferra_argv` / arena quads are written at runtime, as in the
    // single R+W+X ELF segment) — so this section is writable.
    out[sh + 40..sh + 48].copy_from_slice(b".rdata\0\0");
    put_u32(&mut out, sh + 48, rodata.len() as u32);
    put_u32(&mut out, sh + 52, rdata_rva as u32);
    put_u32(&mut out, sh + 56, rdata_raw as u32);
    put_u32(&mut out, sh + 60, rdata_off as u32);
    put_u32(&mut out, sh + 76, 0xC000_0040); // INITIALIZED | READ | WRITE
    // .idata: import directory, ILT/IAT, hint/name entries.
    out[sh + 80..sh + 88].copy_from_slice(b".idata\0\0");
    put_u32(&mut out, sh + 88, idata.len() as u32);
    put_u32(&mut out, sh + 92, idata_rva as u32);
    put_u32(&mut out, sh + 96, idata_raw as u32);
    put_u32(&mut out, sh + 100, idata_off as u32);
    put_u32(&mut out, sh + 116, 0x4000_0040); // INITIALIZED | READ
    if let Some((b, rva)) = rsrc {
        // .rsrc: resource directory tree + icon data, read-only.
        out[sh + 120..sh + 128].copy_from_slice(b".rsrc\0\0\0");
        put_u32(&mut out, sh + 128, b.len() as u32);
        put_u32(&mut out, sh + 132, rva as u32);
        put_u32(&mut out, sh + 136, rsrc_raw as u32);
        put_u32(&mut out, sh + 140, rsrc_off as u32);
        put_u32(&mut out, sh + 156, 0x4000_0040); // INITIALIZED | READ
        out[rsrc_off as usize..rsrc_off as usize + b.len()].copy_from_slice(b);
    }
    out[text_off as usize..text_off as usize + code.len()].copy_from_slice(code);
    out[rdata_off as usize..rdata_off as usize + rodata.len()].copy_from_slice(rodata);
    out[idata_off as usize..idata_off as usize + idata.len()].copy_from_slice(idata);
    out
}

// ---------- Mach-O writer (macOS x86-64) ----------

/// Layout of a Mach-O file produced by `write_macho`, computed
/// once from the code + rodata sizes so `resolve_fixups_macos`
/// and `write_macho` agree on every address (see
/// docs/design/WINDOWS-MACOS.md §2.5.3/§5.3). `__text` starts at file
/// offset 0x1000 (the header + load commands occupy the first
/// page); `__DATA` follows at the next page boundary, then
/// `__LINKEDIT`. All segment file offsets equal their vmaddr
/// minus `MAC_TEXT_VADDR`, so a file offset inside `__TEXT`
/// maps 1:1 onto `vmaddr - 0x100000000`.
struct MachoLayout {
    /// Virtual address of `__text` (== first code byte).
    text_vaddr: u64,
    /// Offset of `__stubs` within `__text` (== code length:
    /// the stubs follow the code).
    stubs_off: usize,
    stubs_vaddr: u64,
    /// Offset / address of `__stub_helper` within `__text`.
    helper_off: usize,
    helper_vaddr: u64,
    /// Offset / address of `__const` within `__text`, and its
    /// length (rodata without the 5200-byte writable tail,
    /// which lives in `__DATA` instead).
    const_off: usize,
    const_vaddr: u64,
    const_len: usize,
    /// `__TEXT` segment file size (== vmsize), page-rounded.
    text_filesz: u64,
    /// File offset / virtual address of `__DATA`.
    data_fileoff: u64,
    data_vaddr: u64,
    /// `__DATA` segment file size (== vmsize), page-rounded.
    /// Allocator v2's 5200-byte writable tail makes this two
    /// pages (5208 + lazy pointers + `__got` > 4096).
    data_filesz: u64,
    /// Address of the first `__la_symbol_ptr` slot.
    la_vaddr: u64,
    /// Address of the single `__got` slot (`dyld_stub_binder`).
    got_vaddr: u64,
    /// File offset / virtual address of `__LINKEDIT`.
    linkedit_fileoff: u64,
    linkedit_vaddr: u64,
}

fn macho_layout(code_len: usize, rodata_len: usize) -> MachoLayout {
    let stubs_len = MAC_IMPORTS.len() * 6;
    let helper_len = 15 + MAC_IMPORTS.len() * 10;
    let const_len = rodata_len - MAC_DATA_QUADS_BYTES;
    let text_vaddr = MAC_TEXT_VADDR + MAC_TEXT_OFF;
    let stubs_off = code_len;
    let helper_off = stubs_off + stubs_len;
    let const_off = helper_off + helper_len;
    let text_filesz = align_up(MAC_TEXT_OFF + (const_off + const_len) as u64, MAC_PAGE);
    let data_fileoff = text_filesz;
    let data_vaddr = MAC_TEXT_VADDR + data_fileoff;
    let data_filesz = align_up(
        8 + MAC_DATA_QUADS_BYTES as u64 + MAC_IMPORTS.len() as u64 * 8 + 8,
        MAC_PAGE,
    );
    MachoLayout {
        text_vaddr,
        stubs_off,
        stubs_vaddr: text_vaddr + stubs_off as u64,
        helper_off,
        helper_vaddr: text_vaddr + helper_off as u64,
        const_off,
        const_vaddr: text_vaddr + const_off as u64,
        const_len,
        text_filesz,
        data_fileoff,
        data_vaddr,
        // `__data` is 8 (cache word) + 5200 (writable tail)
        // bytes, so lazy pointers start at data + 5208.
        la_vaddr: data_vaddr + 8 + MAC_DATA_QUADS_BYTES as u64,
        got_vaddr: data_vaddr + 8 + MAC_DATA_QUADS_BYTES as u64 + MAC_IMPORTS.len() as u64 * 8,
        data_filesz,
        linkedit_fileoff: data_fileoff + data_filesz,
        linkedit_vaddr: MAC_TEXT_VADDR + data_fileoff + data_filesz,
    }
}

/// Append `v` as an unsigned LEB128 to `out`.
fn uleb(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let mut b = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

/// SHA-256 (FIPS 180-4), hand-written: the standard library has
/// no hash function, and Ferra takes no crates. Used only for
/// the Mach-O CodeDirectory page hashes (`write_macho`).
/// Tested against the FIPS vectors in `tests::sha256_vectors`.
pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bitlen = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bitlen.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for i in 0..8 {
        out[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    out
}

/// Write one 80-byte `section_64` into `out` at `at`.
#[allow(clippy::too_many_arguments)]
fn put_section(
    out: &mut [u8],
    at: usize,
    sectname: &str,
    segname: &str,
    addr: u64,
    size: u64,
    offset: u64,
    align: u32,
    flags: u32,
    reserved1: u32,
    reserved2: u32,
) {
    out[at..at + 16].copy_from_slice(&{
        let mut b = [0u8; 16];
        b[..sectname.len()].copy_from_slice(sectname.as_bytes());
        b
    });
    out[at + 16..at + 32].copy_from_slice(&{
        let mut b = [0u8; 16];
        b[..segname.len()].copy_from_slice(segname.as_bytes());
        b
    });
    put_u64(out, at + 32, addr);
    put_u64(out, at + 40, size);
    put_u32(out, at + 48, offset as u32);
    put_u32(out, at + 52, align);
    put_u32(out, at + 56, 0); // reloff
    put_u32(out, at + 60, 0); // nreloc
    put_u32(out, at + 64, flags);
    put_u32(out, at + 68, reserved1);
    put_u32(out, at + 72, reserved2);
    put_u32(out, at + 76, 0); // reserved3
}

/// Build the minimal export trie containing exactly `_main` at
/// `main_vaddr` (see docs/design/WINDOWS-MACOS.md §2.5.4): root node with
/// one child, the child node with a terminal entry (flags 0 =
/// EXPORT_SYMBOL_FLAGS_KIND_REGULAR, address = main's vmaddr).
fn build_export_trie(main_vaddr: u64) -> Vec<u8> {
    let mut addr = Vec::new();
    uleb(main_vaddr, &mut addr);
    let terminal_size = 1 + addr.len(); // flags ULEB + address ULEB
    // Root node: [terminal_size=0][nchildren=1]["_main\0"]
    // [child_off]. The child node starts right after it, at
    // offset 2 + 6 + 1 = 9 (the offset fits in one ULEB byte).
    let child_off = 9usize;
    let mut trie = vec![0u8, 1u8];
    trie.extend_from_slice(b"_main\0");
    uleb(child_off as u64, &mut trie);
    debug_assert_eq!(trie.len(), child_off);
    uleb(terminal_size as u64, &mut trie);
    trie.push(0); // flags
    trie.extend_from_slice(&addr);
    trie.push(0); // nchildren
    trie
}

/// Mach-O 64-bit header + load commands + segments for the
/// macOS target (see docs/design/WINDOWS-MACOS.md §2.5). `main_off` is the
/// offset of `main` in `code` (for the `_main` export and
/// symtab entry); `ident` is the CodeDirectory identifier
/// (the output file's stem). The code signature is computed
/// last, after every other byte is final (§2.5.6).
fn write_macho(
    code: &[u8],
    rodata: &[u8],
    layout: &MachoLayout,
    main_off: usize,
    ident: &str,
) -> Vec<u8> {
    let main_vaddr = layout.text_vaddr + main_off as u64;
    let n_imports = MAC_IMPORTS.len();
    // --- dyld info streams (in __LINKEDIT, in this order) ---
    // Rebase: one REBASE_TYPE_POINTER entry per __la_symbol_ptr
    // slot — each slot initially holds an absolute address (its
    // __stub_helper entry), so dyld must add the ASLR slide.
    // Segment indices are 0-based over the LC_SEGMENT_64s in
    // file order (__PAGEZERO=0, __TEXT=1, __DATA=2, __LINKEDIT=3).
    let mut rebase = vec![0x11u8]; // REBASE_OPCODE_SET_TYPE_IMM(1)
    rebase.push(0x20); // REBASE_OPCODE_SET_SEGMENT_AND_OFFSET_ULEB
    uleb(2, &mut rebase); // __DATA
    uleb(8 + MAC_DATA_QUADS_BYTES as u64, &mut rebase); // offset of the first lazy-pointer slot
    rebase.push(0x60); // REBASE_OPCODE_DO_REBASE_ULEB_TIMES
    uleb(n_imports as u64, &mut rebase);
    rebase.push(0x00); // REBASE_OPCODE_DONE
    // Bind: NOT empty — the single `__got` slot holds
    // `dyld_stub_binder`, bound non-lazily at load time from
    // libSystem (ordinal 1). The bind-stream name carries no
    // leading underscore (see docs/design/WINDOWS-MACOS.md §2.5.4).
    let mut bind = vec![0x70u8]; // BIND_OPCODE_SET_SEGMENT_AND_OFFSET_ULEB
    uleb(2, &mut bind); // __DATA
    uleb(8 + MAC_DATA_QUADS_BYTES as u64 + n_imports as u64 * 8, &mut bind); // offset of the __got slot
    bind.push(0x11); // BIND_OPCODE_SET_DYLIB_ORDINAL_IMM(1)
    bind.push(0x40); // BIND_OPCODE_SET_SYMBOL_TRAILING_FLAGS_IMM(0)
    bind.extend_from_slice(b"dyld_stub_binder\0");
    bind.push(0x90); // BIND_OPCODE_DO_BIND
    bind.push(0x00); // BIND_OPCODE_DONE
    // Weak bind: empty (DONE only). No weak imports.
    let weak_bind = vec![0x00u8];
    // Lazy bind: one DONE-terminated block per import, in the
    // same order as the __stubs / __la_symbol_ptr slots.
    // Record each block's byte offset from lazy_bind_off: the
    // __stub_helper entry for that import pushes it.
    let mut lazy_bind = Vec::new();
    let mut lazy_offs = Vec::new();
    for (i, name) in MAC_IMPORTS.iter().enumerate() {
        lazy_offs.push(lazy_bind.len());
        lazy_bind.push(0x70); // BIND_OPCODE_SET_SEGMENT_AND_OFFSET_ULEB
        uleb(2, &mut lazy_bind); // __DATA
        uleb((8 + MAC_DATA_QUADS_BYTES + i * 8) as u64, &mut lazy_bind); // this slot's offset
        lazy_bind.push(0x11); // BIND_OPCODE_SET_DYLIB_ORDINAL_IMM(1)
        lazy_bind.push(0x40); // BIND_OPCODE_SET_SYMBOL_TRAILING_FLAGS_IMM(0)
        lazy_bind.extend_from_slice(format!("_{name}\0").as_bytes());
        lazy_bind.push(0x90); // BIND_OPCODE_DO_BIND
        lazy_bind.push(0x00); // BIND_OPCODE_DONE
    }
    // Export trie: exactly `_main`.
    let export = build_export_trie(main_vaddr);
    // --- symbol table + string table ---
    // Entries, in order: `_main` (defined), one undefined entry
    // per import (underscored name), `dyld_stub_binder`
    // (undefined, no underscore — matching the bind stream).
    let mut strtab = vec![0u8];
    let mut str_offs: Vec<u32> = Vec::new();
    str_offs.push(strtab.len() as u32);
    strtab.extend_from_slice(b"_main\0");
    for name in MAC_IMPORTS {
        str_offs.push(strtab.len() as u32);
        strtab.extend_from_slice(format!("_{name}\0").as_bytes());
    }
    str_offs.push(strtab.len() as u32);
    strtab.extend_from_slice(b"dyld_stub_binder\0");
    let nsyms = (1 + n_imports + 1) as u32;
    let mut symtab = Vec::with_capacity(nsyms as usize * 16);
    let mut nlist = |strx: u32, n_type: u8, n_sect: u8, n_desc: u16, n_value: u64| {
        symtab.extend_from_slice(&strx.to_le_bytes());
        symtab.push(n_type);
        symtab.push(n_sect);
        symtab.extend_from_slice(&n_desc.to_le_bytes());
        symtab.extend_from_slice(&n_value.to_le_bytes());
    };
    nlist(str_offs[0], 0x0F, 1, 0, main_vaddr); // _main: N_SECT|N_EXT, __text
    for i in 0..n_imports {
        // Undefined, library ordinal 1, REFERENCE_FLAG_UNDEFINED_LAZY.
        nlist(str_offs[1 + i], 0x01, 0, (1 << 8) | 0x01, 0);
    }
    // dyld_stub_binder: undefined, ordinal 1, UNDEFINED_NON_LAZY.
    nlist(str_offs[1 + n_imports], 0x01, 0, (1 << 8) | 0x00, 0);
    // --- indirect symbol table ---
    // Stubs then lazy pointers (symtab indices 1..=n_imports, in
    // import order), then the __got entry (symtab index
    // n_imports + 1).
    let mut indirect = Vec::with_capacity((2 * n_imports + 1) * 4);
    for i in 1..=n_imports as u32 {
        indirect.extend_from_slice(&i.to_le_bytes());
    }
    for i in 1..=n_imports as u32 {
        indirect.extend_from_slice(&i.to_le_bytes());
    }
    indirect.extend_from_slice(&(1 + n_imports as u32).to_le_bytes());
    // --- __LINKEDIT layout (before the signature) ---
    let le = layout.linkedit_fileoff;
    let rebase_off = le;
    let bind_off = rebase_off + rebase.len() as u64;
    let weak_off = bind_off + bind.len() as u64;
    let lazy_off = weak_off + weak_bind.len() as u64;
    let export_off = lazy_off + lazy_bind.len() as u64;
    let symoff = export_off + export.len() as u64;
    let stroff = symoff + symtab.len() as u64;
    let indirect_off = stroff + strtab.len() as u64;
    let sig_off = align_up(indirect_off + indirect.len() as u64, 16);
    let code_limit = sig_off;
    let n_code_slots = code_limit.div_ceil(4096) as u32;
    let ident = if ident.is_empty() { "ferra" } else { ident };
    let cd_len = 52 + 32 * n_code_slots as usize + ident.len() + 1;
    let sig_len = align_up(20 + cd_len as u64, 16);
    let total = sig_off + sig_len;
    let linkedit_filesz = total - le;
    let linkedit_vmsize = align_up(linkedit_filesz, MAC_PAGE);
    // --- load commands (12, in the §2.5.2 order) ---
    let mut cmds = Vec::new();
    let mut seg = |cmds: &mut Vec<u8>, name: &str, vmaddr: u64, vmsize: u64, fileoff: u64,
                   filesize: u64, maxprot: u32, initprot: u32, nsects: u32| {
        let at = cmds.len();
        // The segment command is 72 bytes, followed immediately by
        // one 80-byte section_64 per section.
        cmds.resize(at + 72 + nsects as usize * 80, 0);
        put_u32(cmds, at, 0x19); // LC_SEGMENT_64
        put_u32(cmds, at + 4, 72 + nsects * 80);
        cmds[at + 8..at + 8 + name.len()].copy_from_slice(name.as_bytes());
        put_u64(cmds, at + 24, vmaddr);
        put_u64(cmds, at + 32, vmsize);
        put_u64(cmds, at + 40, fileoff);
        put_u64(cmds, at + 48, filesize);
        put_u32(cmds, at + 56, maxprot);
        put_u32(cmds, at + 60, initprot);
        put_u32(cmds, at + 64, nsects);
        put_u32(cmds, at + 68, 0);
    };
    seg(&mut cmds, "__PAGEZERO", 0, MAC_PAGEZERO_SIZE, 0, 0, 0, 0, 0);
    let text_at = cmds.len();
    seg(
        &mut cmds,
        "__TEXT",
        MAC_TEXT_VADDR,
        layout.text_filesz,
        0,
        layout.text_filesz,
        5,
        5,
        4,
    );
    put_section(
        &mut cmds,
        text_at + 72,
        "__text",
        "__TEXT",
        layout.text_vaddr,
        code.len() as u64,
        MAC_TEXT_OFF,
        4,
        0x80000400,
        0,
        0,
    );
    put_section(
        &mut cmds,
        text_at + 72 + 80,
        "__stubs",
        "__TEXT",
        layout.stubs_vaddr,
        (n_imports * 6) as u64,
        MAC_TEXT_OFF + layout.stubs_off as u64,
        1,
        0x80000408, // S_SYMBOL_STUBS | S_ATTR_PURE_INSTRUCTIONS | S_ATTR_SOME_INSTRUCTIONS
        6,          // reserved1: stub size
        n_imports as u32, // reserved2: stub count
    );
    put_section(
        &mut cmds,
        text_at + 72 + 160,
        "__stub_helper",
        "__TEXT",
        layout.helper_vaddr,
        (15 + n_imports * 10) as u64,
        MAC_TEXT_OFF + layout.helper_off as u64,
        2,
        0,
        0,
        0,
    );
    put_section(
        &mut cmds,
        text_at + 72 + 240,
        "__const",
        "__TEXT",
        layout.const_vaddr,
        layout.const_len as u64,
        MAC_TEXT_OFF + layout.const_off as u64,
        3,
        0,
        0,
        0,
    );
    let data_at = cmds.len();
    seg(
        &mut cmds,
        "__DATA",
        layout.data_vaddr,
        layout.data_filesz,
        layout.data_fileoff,
        layout.data_filesz,
        3,
        3,
        3,
    );
    put_section(
        &mut cmds,
        data_at + 72,
        "__data",
        "__DATA",
        layout.data_vaddr,
        8 + MAC_DATA_QUADS_BYTES as u64,
        layout.data_fileoff,
        3,
        0,
        0,
        0,
    );
    put_section(
        &mut cmds,
        data_at + 72 + 80,
        "__la_symbol_ptr",
        "__DATA",
        layout.la_vaddr,
        (n_imports * 8) as u64,
        layout.data_fileoff + 8 + MAC_DATA_QUADS_BYTES as u64,
        3,
        0x7, // S_LAZY_SYMBOL_POINTERS
        n_imports as u32, // reserved1: first indirect-symbol index
        0,
    );
    put_section(
        &mut cmds,
        data_at + 72 + 160,
        "__got",
        "__DATA",
        layout.got_vaddr,
        8,
        layout.data_fileoff + 8 + MAC_DATA_QUADS_BYTES as u64 + n_imports as u64 * 8,
        3,
        0x6, // S_NON_LAZY_SYMBOL_POINTERS
        (2 * n_imports) as u32, // reserved1: first indirect-symbol index
        0,
    );
    seg(
        &mut cmds,
        "__LINKEDIT",
        layout.linkedit_vaddr,
        linkedit_vmsize,
        layout.linkedit_fileoff,
        linkedit_filesz,
        7,
        1,
        0,
    );
    let mut lc = |cmds: &mut Vec<u8>, cmd: u32, size: u32| {
        let at = cmds.len();
        cmds.resize(at + size as usize, 0);
        put_u32(cmds, at, cmd);
        put_u32(cmds, at + 4, size);
        at
    };
    let at = lc(&mut cmds, 0x80000022, 48); // LC_DYLD_INFO_ONLY
    put_u32(&mut cmds, at + 8, rebase_off as u32);
    put_u32(&mut cmds, at + 12, rebase.len() as u32);
    put_u32(&mut cmds, at + 16, bind_off as u32);
    put_u32(&mut cmds, at + 20, bind.len() as u32);
    put_u32(&mut cmds, at + 24, weak_off as u32);
    put_u32(&mut cmds, at + 28, weak_bind.len() as u32);
    put_u32(&mut cmds, at + 32, lazy_off as u32);
    put_u32(&mut cmds, at + 36, lazy_bind.len() as u32);
    put_u32(&mut cmds, at + 40, export_off as u32);
    put_u32(&mut cmds, at + 44, export.len() as u32);
    let at = lc(&mut cmds, 0x2, 24); // LC_SYMTAB
    put_u32(&mut cmds, at + 8, symoff as u32);
    put_u32(&mut cmds, at + 12, nsyms);
    put_u32(&mut cmds, at + 16, stroff as u32);
    put_u32(&mut cmds, at + 20, strtab.len() as u32);
    let at = lc(&mut cmds, 0xb, 80); // LC_DYSYMTAB
    put_u32(&mut cmds, at + 8, 0); // ilocalsym
    put_u32(&mut cmds, at + 12, 0); // nlocalsym
    put_u32(&mut cmds, at + 16, 0); // iextdefsym
    put_u32(&mut cmds, at + 20, 1); // nextdefsym (_main)
    put_u32(&mut cmds, at + 24, 1); // iundefsym
    put_u32(&mut cmds, at + 28, (n_imports + 1) as u32); // nundefsym
    put_u32(&mut cmds, at + 32, 0); // tocoff
    put_u32(&mut cmds, at + 36, 0); // ntoc
    put_u32(&mut cmds, at + 40, 0); // modtaboff
    put_u32(&mut cmds, at + 44, 0); // nmodtab
    put_u32(&mut cmds, at + 48, 0); // extrefsymoff
    put_u32(&mut cmds, at + 52, 0); // nextrefsyms
    put_u32(&mut cmds, at + 56, indirect_off as u32);
    // nindirectsyms is the ENTRY count (43), not the byte length.
    put_u32(&mut cmds, at + 60, (2 * n_imports + 1) as u32);
    put_u32(&mut cmds, at + 64, 0); // extreloff
    put_u32(&mut cmds, at + 68, 0); // nextrel
    put_u32(&mut cmds, at + 72, 0); // locreloff
    put_u32(&mut cmds, at + 76, 0); // nlocrel
    let at = lc(&mut cmds, 0xe, 32); // LC_LOAD_DYLINKER
    put_u32(&mut cmds, at + 8, 12);
    cmds[at + 12..at + 12 + 14].copy_from_slice(b"/usr/lib/dyld\0");
    let at = lc(&mut cmds, 0xc, 56); // LC_LOAD_DYLIB
    put_u32(&mut cmds, at + 8, 24);
    put_u32(&mut cmds, at + 12, 0); // timestamp
    put_u32(&mut cmds, at + 16, 0); // current_version
    put_u32(&mut cmds, at + 20, 0); // compatibility_version
    cmds[at + 24..at + 24 + 27].copy_from_slice(b"/usr/lib/libSystem.B.dylib\0");
    let at = lc(&mut cmds, 0x24, 16); // LC_VERSION_MIN_MACOSX
    put_u32(&mut cmds, at + 8, 0x000A0D00); // version 10.13
    put_u32(&mut cmds, at + 12, 0); // sdk
    let at = lc(&mut cmds, 0x80000028, 24); // LC_MAIN
    put_u64(&mut cmds, at + 8, MAC_TEXT_OFF); // entryoff: first byte of __text
    put_u64(&mut cmds, at + 16, 0); // stacksize
    let at = lc(&mut cmds, 0x1d, 16); // LC_CODE_SIGNATURE
    put_u32(&mut cmds, at + 8, sig_off as u32);
    put_u32(&mut cmds, at + 12, sig_len as u32);
    // --- assemble the file ---
    let mut out = vec![0u8; total as usize];
    put_u32(&mut out, 0, 0xFEEDFACF); // MH_MAGIC_64
    put_u32(&mut out, 4, 0x01000007); // CPU_TYPE_X86_64
    put_u32(&mut out, 8, 3); // CPU_SUBTYPE_X86_64_ALL
    put_u32(&mut out, 12, 2); // MH_EXECUTE
    put_u32(&mut out, 16, 12); // ncmds
    put_u32(&mut out, 20, cmds.len() as u32); // sizeofcmds
    put_u32(
        &mut out,
        24,
        0x1 | 0x4 | 0x80 | 0x200000, // MH_NOUNDEFS | MH_DYLDLINK | MH_TWOLEVEL | MH_PIE
    );
    put_u32(&mut out, 28, 0); // reserved
    out[32..32 + cmds.len()].copy_from_slice(&cmds);
    // __text: the emitted code.
    let text_base = MAC_TEXT_OFF as usize;
    out[text_base..text_base + code.len()].copy_from_slice(code);
    // __stubs: one 6-byte `jmp *slot(%rip)` per import.
    for i in 0..n_imports {
        let at = text_base + layout.stubs_off + i * 6;
        let stub_vaddr = layout.stubs_vaddr + (i * 6) as u64;
        let slot_vaddr = layout.la_vaddr + (i * 8) as u64;
        out[at] = 0xFF;
        out[at + 1] = 0x25;
        let rel = slot_vaddr as i64 - (stub_vaddr + 6) as i64;
        out[at + 2..at + 6].copy_from_slice(&(rel as i32).to_le_bytes());
    }
    // __stub_helper: a 15-byte shared header, then one 10-byte
    // entry per import (`push $lazy_bind_offset; jmp header`).
    // Header: `lea imageLoaderCache(%rip), %r11` (the cache word
    // is the first quad of __data), `push %r11`,
    // `jmp *__got_slot(%rip)` (dyld_stub_binder, bound at load).
    let hbase = text_base + layout.helper_off;
    out[hbase] = 0x4C;
    out[hbase + 1] = 0x8D;
    out[hbase + 2] = 0x1D;
    let rel = layout.data_vaddr as i64 - (layout.helper_vaddr + 7) as i64;
    out[hbase + 3..hbase + 7].copy_from_slice(&(rel as i32).to_le_bytes());
    out[hbase + 7] = 0x41; // push %r11
    out[hbase + 8] = 0x53;
    out[hbase + 9] = 0xFF;
    out[hbase + 10] = 0x25;
    let rel = layout.got_vaddr as i64 - (layout.helper_vaddr + 15) as i64;
    out[hbase + 11..hbase + 15].copy_from_slice(&(rel as i32).to_le_bytes());
    for i in 0..n_imports {
        let at = hbase + 15 + i * 10;
        let entry_vaddr = layout.helper_vaddr + 15 + (i * 10) as u64;
        out[at] = 0x68; // push $imm32 (the lazy-bind offset)
        out[at + 1..at + 5].copy_from_slice(&(lazy_offs[i] as u32).to_le_bytes());
        out[at + 5] = 0xE9; // jmp header
        let rel = layout.helper_vaddr as i64 - (entry_vaddr + 10) as i64;
        out[at + 6..at + 10].copy_from_slice(&(rel as i32).to_le_bytes());
    }
    // __const: rodata without the writable tail.
    out[text_base + layout.const_off..text_base + layout.const_off + layout.const_len]
        .copy_from_slice(&rodata[..layout.const_len]);
    // __data: the image-loader-cache word (zero; dyld fills it
    // in) followed by the writable tail (allocator v2).
    let dbase = layout.data_fileoff as usize;
    out[dbase + 8..dbase + 8 + MAC_DATA_QUADS_BYTES]
        .copy_from_slice(&rodata[rodata.len() - MAC_DATA_QUADS_BYTES..]);
    // __la_symbol_ptr: each slot initially points at its
    // __stub_helper entry (dyld rebases these at load time,
    // then patches them with the bound address on first call).
    for i in 0..n_imports {
        let at = dbase + 8 + MAC_DATA_QUADS_BYTES + i * 8;
        let v = layout.helper_vaddr + 15 + (i * 10) as u64;
        out[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }
    // __got: zero — dyld binds dyld_stub_binder here at load time.
    // __LINKEDIT streams and tables.
    out[rebase_off as usize..rebase_off as usize + rebase.len()].copy_from_slice(&rebase);
    out[bind_off as usize..bind_off as usize + bind.len()].copy_from_slice(&bind);
    out[weak_off as usize..weak_off as usize + weak_bind.len()].copy_from_slice(&weak_bind);
    out[lazy_off as usize..lazy_off as usize + lazy_bind.len()].copy_from_slice(&lazy_bind);
    out[export_off as usize..export_off as usize + export.len()].copy_from_slice(&export);
    out[symoff as usize..symoff as usize + symtab.len()].copy_from_slice(&symtab);
    out[stroff as usize..stroff as usize + strtab.len()].copy_from_slice(&strtab);
    out[indirect_off as usize..indirect_off as usize + indirect.len()]
        .copy_from_slice(&indirect);
    // --- code signature (last: the hashes cover [0..codeLimit)) ---
    // SuperBlob (magic 0xFADE0CC0, length, count=1, one index
    // entry {type 0, offset 20}) containing a single
    // CodeDirectory (magic 0xFADE0C02, SHA-256, page size 4096,
    // flags CS_ADHOC, identifier = the output file's stem).
    // Version 0x20200: scatterOffset and teamOffset are present
    // (both 0); the 0x20300/0x20400 fields are not.
    let mut cd = vec![0u8; cd_len];
    let hash_off = 52usize;
    let ident_off = hash_off + 32 * n_code_slots as usize;
    put_u32_be(&mut cd, 0, 0xFADE0C02);
    put_u32_be(&mut cd, 4, cd_len as u32);
    put_u32_be(&mut cd, 8, 0x20200);
    put_u32_be(&mut cd, 12, 0x2); // CS_ADHOC
    put_u32_be(&mut cd, 16, hash_off as u32);
    put_u32_be(&mut cd, 20, ident_off as u32);
    put_u32_be(&mut cd, 24, 0); // nSpecialSlots
    put_u32_be(&mut cd, 28, n_code_slots);
    put_u32_be(&mut cd, 32, code_limit as u32);
    cd[36] = 32; // hashSize
    cd[37] = 2; // hashType: SHA-256
    cd[38] = 0; // platform
    cd[39] = 12; // pageSize: 1 << 12 = 4096
    put_u32_be(&mut cd, 40, 0); // spare2
    put_u32_be(&mut cd, 44, 0); // scatterOffset
    put_u32_be(&mut cd, 48, 0); // teamOffset
    for p in 0..n_code_slots as usize {
        let start = p * 4096;
        let end = (start + 4096).min(code_limit as usize);
        let hash = sha256(&out[start..end]);
        cd[hash_off + p * 32..hash_off + (p + 1) * 32].copy_from_slice(&hash);
    }
    cd[ident_off..ident_off + ident.len()].copy_from_slice(ident.as_bytes());
    let mut sig = vec![0u8; sig_len as usize];
    put_u32_be(&mut sig, 0, 0xFADE0CC0);
    put_u32_be(&mut sig, 4, sig_len as u32);
    put_u32_be(&mut sig, 8, 1);
    put_u32_be(&mut sig, 12, 0); // type: CSSLOT_CODEDIRECTORY
    // The single CodeDirectory starts right after the 20-byte
    // SuperBlob header (12 bytes + one 8-byte index entry).
    put_u32_be(&mut sig, 16, 20); // offset
    sig[20..20 + cd_len].copy_from_slice(&cd);
    out[sig_off as usize..sig_off as usize + sig_len as usize].copy_from_slice(&sig);
    out
}

// ---------- program emission (mirrors codegen.rs) ----------

impl Emitter {
    fn emit_program(&mut self, prog: &IrProgram) {
        if self.is_windows() {
            // PE entry point (first bytes of .text): build argc/argv
            // from the Windows command line, call main, exit with
            // its return value. rsp is 16-byte aligned at process
            // entry (Windows guarantee).
            self.sym("ferra_win_entry");
            self.call_sym("ferra_init_args");
            // v4.0: fill the `dyn Trait` vtables before any user
            // code can coerce a value (§8.2).
            if !prog.dyn_vtables.is_empty() {
                self.call_sym("ferra_dyn_vtables_init");
            }
            self.call_sym("main");
            self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (exit code)
            self.call_sym("ferra_exit"); // ExitProcess: never returns
            for (i, f) in prog.fns.iter().enumerate() {
                self.emit_fn(prog, i, f);
            }
            self.emit_runtime(prog);
            return;
        }
        if self.is_macos() {
            // LC_MAIN entry point (first bytes of __text; see
            // docs/design/WINDOWS-MACOS.md §4.6): dyld enters with
            // rdi=argc, rsi=argv, rdx=envp, rcx=apple, and rsp
            // 16-byte MISALIGNED (rsp%16==8 — dyld pushes one
            // word for the return address) — verified against
            // dyld's `dyldStartup.s`. So `push %rbp` first: it
            // both saves rbp and restores 16-byte alignment for
            // every call below. Then save argc/argv for
            // `std::env::args()`, call main, exit with its return
            // value. The stack is then aligned at every call:
            // after the push, rsp%16==0, so a `call` leaves the
            // callee entry at rsp%16==8 as System V expects.
            self.sym("ferra_macos_entry");
            self.b(0x55); // push %rbp
            self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax (argc)
            self.store_rip(RAX, "ferra_argc");
            self.rr(&[0x89], RSI, RAX); // mov %rsi, %rax (argv)
            self.store_rip(RAX, "ferra_argv");
            self.call_sym("ferra_init_args");
            // v4.0: fill the `dyn Trait` vtables before any user
            // code can coerce a value (§8.2).
            if !prog.dyn_vtables.is_empty() {
                self.call_sym("ferra_dyn_vtables_init");
            }
            self.call_sym("main");
            self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (exit code)
            self.call_sym("ferra_exit"); // _exit: never returns
            for (i, f) in prog.fns.iter().enumerate() {
                self.emit_fn(prog, i, f);
            }
            self.emit_runtime(prog);
            return;
        }
        if self.is_feros() {
            // FerOS entry (docs/design/FEROS-TARGET.md §2): the
            // kernel stack is only 8 KiB, so switch rsp to the
            // 2 MiB stack reserved past p_filesz, initialise
            // the heap bump pointer/end in the loader-mapped
            // region above the image top, copy argc/argv from
            // the argv page at 0x6000000, call main, exit with
            // its return value. No SIGPIPE setup: FerOS has no
            // signals.
            self.sym("_start");
            // rax = image_end + stack size = stack top / image
            // top (p_vaddr + p_memsz).
            self.lea_rip(RAX, "ferra_image_end");
            self.bytes(&[0x48, 0x05]); // add $FEROS_STACK_SIZE, %rax
            self.u32(FEROS_STACK_SIZE as u32);
            self.bytes(&[0x48, 0x89, 0xC4]); // mov %rax, %rsp
            self.bytes(&[0x48, 0x83, 0xE4, 0xF0]); // and $-16, %rsp
            if self.feros_heap > FEROS_BIGHEAP_THRESHOLD {
                // Big heap: heap_cur = FEROS_BIGHEAP_BASE,
                // heap_end = base + heap - 4096. The kernel
                // demand-maps the window on page faults.
                self.mov_imm64_reg(RAX, FEROS_BIGHEAP_BASE);
                self.store_rip(RAX, "ferra_feros_heap_cur");
                self.bytes(&[0x48, 0x05]); // add $(heap - 4096), %rax
                self.u32((self.feros_heap - 4096) as u32);
                self.store_rip(RAX, "ferra_feros_heap_end");
            } else {
                // heap_cur = align_up(image_top, 4096);
                // heap_end = heap_cur + heap - 4096 (one
                // page of slack for the loader's page rounding).
                self.bytes(&[0x48, 0x05]); // add $4095, %rax
                self.u32(4095);
                self.bytes(&[0x48, 0x25, 0x00, 0xF0, 0xFF, 0xFF]); // and $-4096, %rax
                self.store_rip(RAX, "ferra_feros_heap_cur");
                self.bytes(&[0x48, 0x05]); // add $(heap - 4096), %rax
                self.u32((self.feros_heap - 4096) as u32);
                self.store_rip(RAX, "ferra_feros_heap_end");
            }
            // argc/argv from the argv page.
            self.mov_imm64_reg(RAX, FEROS_ARGV_ADDR);
            self.mem_base(&[0x8B], RCX, RAX, 0); // mov (%rax), %rcx (argc)
            self.store_rip(RCX, "ferra_argc");
            self.mem_base(&[0x8D], RCX, RAX, 8); // lea 8(%rax), %rcx (argv)
            self.store_rip(RCX, "ferra_argv");
            if !prog.dyn_vtables.is_empty() {
                self.call_sym("ferra_dyn_vtables_init");
            }
            self.call_sym("main");
            self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (exit code)
            self.call_sym("ferra_exit"); // SYS_EXIT: never returns
            for (i, f) in prog.fns.iter().enumerate() {
                self.emit_fn(prog, i, f);
            }
            self.emit_runtime(prog);
            return;
        }
        // _start: save argc/argv for `std::env::args()` (Phase 7),
        // call main, exit with its return value. At `_start` (%rsp)
        // is argc and 8(%rsp) is argv[0].
        self.sym("_start");
        self.bytes(&[0x48, 0x8B, 0x04, 0x24]); // mov (%rsp), %rax (argc)
        self.store_rip(RAX, "ferra_argc");
        self.bytes(&[0x48, 0x8D, 0x44, 0x24, 0x08]); // lea 8(%rsp), %rax (argv)
        self.store_rip(RAX, "ferra_argv");
        // `std::net` (docs/design/NET.md §1): ignore SIGPIPE, so a write to a
        // closed socket returns an error instead of killing the
        // process. `rt_sigaction` (13): signum 13 (SIGPIPE), a
        // 40-byte `struct sigaction` on the stack (handler =
        // SIG_IGN (1), flags/restorer/mask = 0), no old action,
        // sigsetsize 8.
        self.bytes(&[0x48, 0x83, 0xEC, 0x28]); // sub $40, %rsp
        self.mov_imm32_reg(RDI, 1); // mov $1, %rdi (SIG_IGN)
        self.bytes(&[0x48, 0x89, 0x3C, 0x24]); // mov %rdi, (%rsp)
        self.bytes(&[0x48, 0xC7, 0x44, 0x24, 0x08, 0, 0, 0, 0]); // movq $0, 8(%rsp)
        self.bytes(&[0x48, 0xC7, 0x44, 0x24, 0x10, 0, 0, 0, 0]); // movq $0, 16(%rsp)
        self.bytes(&[0x48, 0xC7, 0x44, 0x24, 0x18, 0, 0, 0, 0]); // movq $0, 24(%rsp)
        self.bytes(&[0x48, 0xC7, 0x44, 0x24, 0x20, 0, 0, 0, 0]); // movq $0, 32(%rsp)
        self.bytes(&[0x48, 0x89, 0xE6]); // mov %rsp, %rsi (act)
        self.mov_imm32_reg(RDI, 13); // mov $13, %rdi (SIGPIPE)
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx (no oldact)
        self.mov_imm32_reg(R10, 8); // mov $8, %r10 (sigsetsize)
        self.mov_imm32_reg(RAX, 13); // mov $13, %rax (rt_sigaction)
        self.syscall();
        self.bytes(&[0x48, 0x83, 0xC4, 0x28]); // add $40, %rsp
        // v4.0: fill the `dyn Trait` vtables before any user code
        // can coerce a value (§8.2).
        if !prog.dyn_vtables.is_empty() {
            self.call_sym("ferra_dyn_vtables_init");
        }
        self.call_sym("main");
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        // v1.2: `exit_group` (231), not `exit` (60): `main`
        // returning ends the whole process, including any
        // still-running threads. Single-threaded behaviour is
        // identical (same exit code).
        self.mov_imm32_reg(RAX, 231); // mov $231, %rax
        self.syscall();
        for (i, f) in prog.fns.iter().enumerate() {
            self.emit_fn(prog, i, f);
        }
        self.emit_runtime(prog);
    }

    fn emit_fn(&mut self, prog: &IrProgram, idx: usize, f: &IrFn) {
        // Frame: one 8-byte slot per temp, rounded up to a multiple
        // of 16 so %rsp stays 16-byte aligned at every call.
        if self.reg_preserving.is_empty() {
            self.reg_preserving = prog
                .fns
                .iter()
                .filter(|g| !g.instrs.iter().any(|i| matches!(i, IrInstr::Asm { .. })))
                .map(|g| g.name.clone())
                .collect();
        }
        let fused = if self.no_peephole {
            vec![false; f.instrs.len()]
        } else {
            crate::regalloc::fused_pairs(f)
        };
        // Register allocation (Linux/Windows direct emitter only).
        let plan = if self.no_regalloc
            || !matches!(self.target, OsTarget::Linux | OsTarget::Windows)
        {
            None
        } else {
            crate::regalloc::plan(f, &fused, &|name: &str| {
                self.reg_preserving.contains(name)
            })
        };
        self.ra.clear();
        self.saved_regs.clear();
        let mut around: HashMap<usize, Vec<(Temp, u8)>> = HashMap::new();
        let mut nsave = 0usize;
        if let Some(p) = plan {
            for (k, r) in p.used.iter().enumerate() {
                self.saved_regs
                    .push((*r, Self::slot_disp(f.ntemps + k as u32)));
            }
            nsave = p.used.len();
            around = p.around;
            self.ra = p.ra;
        }
        let frame = ((f.ntemps as usize + nsave) * 8).next_multiple_of(16);
        self.sym(&f.name);
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        if frame > 4096 {
            // Stack probe: Windows commits stack pages lazily
            // behind a single guard page, so jumping straight
            // to `sub $frame, %rsp` and touching the frame
            // bottom (first call pushes there) skips the guard
            // page and faults instead of growing the stack
            // (ferbrowser-gui.exe AV at main, frame 0x86a0,
            // 2026-12-17). Touch every page of the frame in
            // descending order first: `orq $0, -off(%rbp)`.
            // No register is clobbered, so incoming argument
            // registers survive. Mirrored in codegen.rs (asm
            // text) and ferra-src-clean/codegen_codegen.fer.
            let mut off = 4096usize;
            while off <= frame {
                self.bytes(&[0x48, 0x83, 0x8D]); // orq $0, disp32(%rbp)
                self.u32((-(off as i64)) as u32);
                self.b(0x00);
                off += 4096;
            }
        }
        if frame > 0 {
            self.b(0x48);
            self.b(0x81);
            self.b(0xEC); // sub $frame, %rsp
            self.u32(frame as u32);
        }
        // Callee-saved registers this function allocates (restored at Return).
        for (r, disp) in self.saved_regs.clone() {
            self.mem_rbp(&[0x89], r, disp);
        }
        // Incoming arguments: first 6 in registers, the rest on the
        // stack at 16(%rbp), 24(%rbp), ...
        for (i, t) in f.param_temps.iter().enumerate() {
            if i < 6 {
                self.mov_reg_to_slot(ARG_REGS[i], *t);
            } else {
                let off = 16 + 8 * (i - 6);
                self.mem_rbp(&[0x8B], RAX, off as i32);
                self.mov_reg_to_slot(RAX, *t);
            }
        }
        // B0a: a struct/tuple return's hidden out-pointer arrives as
        // an extra last argument, after all declared parameters.
        if let Some(t) = f.ret_ptr_temp {
            let i = f.param_temps.len();
            if i < 6 {
                self.mov_reg_to_slot(ARG_REGS[i], t);
            } else {
                let off = 16 + 8 * (i - 6);
                self.mem_rbp(&[0x8B], RAX, off as i32);
                self.mov_reg_to_slot(RAX, t);
            }
        }
        // Peephole: an integer comparison whose only reader is the
        // conditional jump right after it becomes `cmp; jcc` (no
        // setcc/movzx/store/reload/test); see `regalloc::fused_pairs`.
        let mut i = 0;
        while i < f.instrs.len() {
            let spill = around.get(&i);
            if let Some(list) = spill {
                for (t, r) in list {
                    self.mem_rbp(&[0x89], *r, Self::slot_disp(*t)); // home slot <- reg
                }
            }
            if fused[i] {
                if let (
                    IrInstr::Bin { op, lhs, rhs, .. },
                    IrInstr::JumpIf { label, .. } | IrInstr::JumpIfNot { label, .. },
                ) = (&f.instrs[i], &f.instrs[i + 1])
                {
                    let jump_if = matches!(f.instrs[i + 1], IrInstr::JumpIf { .. });
                    // jump when cond is true (jump_if) or false (!jump_if)
                    let cc = match (op, jump_if) {
                        (IrBinOp::Eq, true) | (IrBinOp::Ne, false) => CC_JE,
                        (IrBinOp::Ne, true) | (IrBinOp::Eq, false) => CC_JNE,
                        (IrBinOp::Lt, true) | (IrBinOp::Ge, false) => CC_JL,
                        (IrBinOp::Ge, true) | (IrBinOp::Lt, false) => CC_JGE,
                        (IrBinOp::Le, true) | (IrBinOp::Gt, false) => CC_JLE,
                        _ => CC_JG,
                    };
                    let l = self.use_reg(*lhs, RAX);
                    self.op_reg_temp(&[0x3B], l, *rhs); // cmp rhs, lhs
                    self.jcc_label(cc, idx, *label);
                    i += 2;
                    continue;
                }
            }
            self.emit_instr(prog, idx, &f.instrs[i]);
            if let Some(list) = spill {
                for (t, r) in list {
                    self.mem_rbp(&[0x8B], *r, Self::slot_disp(*t)); // reg <- home slot
                }
                self.last_store = None;
            }
            i += 1;
        }
        self.ra.clear();
        self.saved_regs.clear();
    }

    fn emit_instr(&mut self, prog: &IrProgram, f: usize, ins: &IrInstr) {
        match ins {
            IrInstr::Const { dest, val } => {
                let r = self.def_reg(*dest, RAX);
                self.mov_const(r, *val);
                self.def_done(*dest, r);
            }
            // v1.1 (floats): the bit pattern goes straight into the
            // slot as an integer — no rodata pool needed.
            IrInstr::FloatConst { dest, bits } => {
                self.mov_imm64_reg(RAX, *bits);
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::IntToFloat { dest, src } => {
                self.cvtsi2sd_slot_to_xmm(0, *src);
                self.movsd_xmm_to_slot(0, *dest);
            }
            IrInstr::FloatToInt { dest, src } => {
                self.movsd_slot_to_xmm(0, *src);
                // cvttsd2si %rax, %xmm0: F2 48 0F 2C C0
                self.bytes(&[0xF2, 0x48, 0x0F, 0x2C, 0xC0]);
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::FloatToFloat { dest, src } => {
                // `as f32`: round to single precision, then widen.
                self.movsd_slot_to_xmm(0, *src);
                self.bytes(&[0xF2, 0x0F, 0x5A, 0xC0]); // cvtsd2ss
                self.bytes(&[0xF3, 0x0F, 0x5A, 0xC0]); // cvtss2sd
                self.movsd_xmm_to_slot(0, *dest);
            }
            IrInstr::StrConst { dest, label } => {
                self.lea_rip(RAX, label);
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::Copy { dest, src } => {
                if dest != src {
                    self.mov_slot_to_reg(*src, RAX);
                    self.mov_reg_to_slot(RAX, *dest);
                }
            }
            IrInstr::Bin {
                dest,
                op,
                lhs,
                rhs,
            } => self.emit_bin(*dest, *op, *lhs, *rhs),
            IrInstr::Un { dest, op, src } => match op {
                IrUnOp::Neg => {
                    self.mov_slot_to_reg(*src, RAX);
                    self.reg_op(&[0xF7], 3, RAX); // neg %rax
                    self.mov_reg_to_slot(RAX, *dest);
                }
                IrUnOp::NotBool => {
                    self.mov_slot_to_reg(*src, RAX);
                    self.imm8_reg(6, RAX, 1); // xor $1, %rax
                    self.mov_reg_to_slot(RAX, *dest);
                }
                IrUnOp::NotInt => {
                    self.mov_slot_to_reg(*src, RAX);
                    self.reg_op(&[0xF7], 2, RAX); // not %rax
                    self.mov_reg_to_slot(RAX, *dest);
                }
                IrUnOp::NegFloat => {
                    // `-x` flips the sign bit (so `-0.0` is -0.0,
                    // not +0.0 as `0.0 - x` would give).
                    // movq %xmm1, %rax: 66 48 0F 6E C8; xorpd
                    // %xmm1, %xmm0: 66 0F EF C1.
                    self.movsd_slot_to_xmm(0, *src);
                    self.mov_imm64_reg(RAX, 0x8000_0000_0000_0000);
                    self.bytes(&[0x66, 0x48, 0x0F, 0x6E, 0xC8]);
                    self.bytes(&[0x66, 0x0F, 0xEF, 0xC1]);
                    self.movsd_xmm_to_slot(0, *dest);
                }
            },
            IrInstr::Load { dest, addr } => {
                let a = self.use_reg(*addr, RAX);
                let d = self.def_reg(*dest, RAX);
                self.mem_base(&[0x8B], d, a, 0); // mov (%a), %d
                self.def_done(*dest, d);
            }
            // v3.1.0: sized load through a raw pointer
            // (`*p` / `p.read()` on a narrow scalar).
            IrInstr::LoadSized {
                dest,
                addr,
                size,
                signed,
            } => {
                self.mov_slot_to_reg(*addr, RAX);
                self.load_sized_reg(RAX, *size, *signed);
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::StoreSized { addr, src, size } => {
                self.mov_slot_to_reg(*src, RCX);
                self.mov_slot_to_reg(*addr, RAX);
                self.store_sized_reg(RAX, RCX, *size);
            }
            // v3.1.0: volatile load/store — exactly one `mov` of the
            // right width at this program point, never folded, no
            // `lock` prefix, no fence (see docs/design/V3.1.md §4.2/§4.4).
            IrInstr::VolatileLoad {
                dest,
                src,
                size,
                signed,
            } => {
                self.mov_slot_to_reg(*src, RAX);
                self.load_sized_reg(RAX, *size, *signed);
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::VolatileStore { src, val, size } => {
                self.mov_slot_to_reg(*val, RCX);
                self.mov_slot_to_reg(*src, RAX);
                self.store_sized_reg(RAX, RCX, *size);
            }
            // v4.8: SIMD (docs/design/V4.8.md §6).
            IrInstr::Simd {
                dest,
                op,
                kind,
                a,
                b,
                c,
            } => self.emit_simd(*dest, *op, *kind, *a, *b, *c),
            // v3.1.0: inline asm — the whitelist encoder below.
            IrInstr::Asm {
                template,
                operands,
                options,
            } => {
                if let Err(e) =
                    self.emit_asm_block(template, operands, options)
                {
                    if self.err.is_none() {
                        self.err = Some(e);
                    }
                }
            }
            IrInstr::Store { addr, src } => {
                let a = self.use_reg(*addr, RAX);
                let s = self.use_reg(*src, RCX);
                self.mem_base(&[0x89], s, a, 0); // mov %s, (%a)
            }
            IrInstr::LoadOff { dest, base, offset } => {
                // B0a: dest = *(base + offset).
                let b = self.use_reg(*base, RAX);
                let d = self.def_reg(*dest, RAX);
                self.mem_base(&[0x8B], d, b, *offset as i32);
                self.def_done(*dest, d);
            }
            IrInstr::StoreOff { base, offset, src } => {
                // B0a: *(base + offset) = src.
                let b = self.use_reg(*base, RAX);
                let s = self.use_reg(*src, RCX);
                self.mem_base(&[0x89], s, b, *offset as i32);
            }
            IrInstr::AddrOf { dest, src } => {
                self.mem_rbp(&[0x8D], RAX, Self::slot_disp(*src));
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::FnAddr { dest, name } => {
                // v1.2: address of a thread function, for
                // `ferra_thread_spawn` (a code symbol, not data).
                self.lea_code_rip(RAX, name);
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::VTableAddr {
                dest,
                trait_name,
                concrete,
            } => {
                // v4.0: address of the vtable for the (trait,
                // concrete type) pair (§8.2) — a rodata symbol
                // filled by `ferra_dyn_vtables_init` at startup.
                let label = format!(
                    "__vtable_{trait_name}_{}",
                    crate::ast::type_mangle(concrete)
                );
                self.lea_rip(RAX, &label);
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::StrFrom { dest, src } => {
                self.mov_slot_to_reg(*src, RDI);
                self.call_sym("ferra_string_from");
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::BoxNew { dest, src } => {
                self.mov_slot_to_reg(*src, RDI);
                self.call_sym("ferra_box_new");
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::IndexAddr {
                dest,
                base,
                index,
                len,
            } => {
                // Bounds check first (unsigned: a negative index
                // panics too), then `&base[index]`. Array elements
                // live in consecutive temps below the base slot.
                self.mov_slot_to_reg(*index, RAX);
                if *len <= 127 {
                    self.imm8_reg(7, RAX, *len as u8); // cmp $len, %rax
                } else {
                    self.b(0x48);
                    self.b(0x3D); // cmp $len, %rax (imm32)
                    self.u32(*len as u32);
                }
                self.jcc_code(CC_JAE, "ferra_panic_index");
                self.mem_rbp(&[0x8D], RAX, Self::slot_disp(*base));
                self.mov_slot_to_reg(*index, RCX);
                self.shift_imm8(4, RCX, 3); // shl $3, %rcx
                self.rr(&[0x29], RCX, RAX); // sub %rcx, %rax
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::StrLen { dest, src } => {
                // Length is the quad immediately before the bytes.
                self.mov_slot_to_reg(*src, RAX);
                self.mem_base(&[0x8B], RAX, RAX, -8);
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::VecNew { dest } => {
                self.call_sym("ferra_vec_new");
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::VecPush { vec, elem } => {
                // `ferra_vec_push` returns the (possibly moved) Vec.
                self.mov_slot_to_reg(*vec, RDI);
                self.mov_slot_to_reg(*elem, RSI);
                self.call_sym("ferra_vec_push");
                self.mov_reg_to_slot(RAX, *vec);
            }
            IrInstr::VecLen { dest, src } => {
                // Length is the header's first quad.
                self.mov_slot_to_reg(*src, RAX);
                self.mem_base(&[0x8B], RAX, RAX, 0);
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::VecData { dest, src } => {
                // Elements start 16 bytes past the header base.
                self.mov_slot_to_reg(*src, RAX);
                self.imm8_reg(0, RAX, 16); // add $16, %rax
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::VecIndexAddr { dest, base, index } => {
                // Bounds check against the runtime length, then
                // `base + 16 + index*8`.
                self.mov_slot_to_reg(*base, RAX);
                self.mem_base(&[0x8B], RCX, RAX, 0);
                self.mov_slot_to_reg(*index, RDX);
                self.rr(&[0x39], RCX, RDX); // cmp %rcx, %rdx
                self.jcc_code(CC_JAE, "ferra_panic_index");
                self.bytes(&[0x48, 0x8D, 0x44, 0xD0, 0x10]); // lea 16(%rax,%rdx,8), %rax
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::SliceNew {
                dest,
                data,
                len,
                start,
                end,
            } => {
                self.mov_slot_to_reg(*data, RDI);
                self.mov_slot_to_reg(*len, RSI);
                self.mov_slot_to_reg(*start, RDX);
                self.mov_slot_to_reg(*end, RCX);
                self.call_sym("ferra_slice_new");
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::SliceLen { dest, src } => {
                // Length is the box's second quad.
                self.mov_slot_to_reg(*src, RAX);
                self.mem_base(&[0x8B], RAX, RAX, 8);
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::SliceOfArray {
                dest,
                data,
                len,
                start,
                end,
            } => {
                self.mov_slot_to_reg(*data, RDI);
                self.mov_slot_to_reg(*len, RSI);
                self.mov_slot_to_reg(*start, RDX);
                self.mov_slot_to_reg(*end, RCX);
                self.call_sym("ferra_slice_of_array");
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::SliceData { dest, src } => {
                // Data pointer is the box's first quad.
                self.mov_slot_to_reg(*src, RAX);
                self.mem_base(&[0x8B], RAX, RAX, 0);
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::SliceIndexAddr { dest, base, index } => {
                // Bounds check against the box's length, then
                // `*base + index*8`.
                self.mov_slot_to_reg(*base, RAX);
                self.mem_base(&[0x8B], RCX, RAX, 8);
                self.mov_slot_to_reg(*index, RDX);
                self.rr(&[0x39], RCX, RDX); // cmp %rcx, %rdx
                self.jcc_code(CC_JAE, "ferra_panic_index");
                self.mem_base(&[0x8B], RAX, RAX, 0);
                self.bytes(&[0x48, 0x8D, 0x04, 0xD0]); // lea (%rax,%rdx,8), %rax
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::EnumNew {
                dest,
                tag,
                payload,
            } => {
                // Phase 7: a new enum box `[tag:8][payload:8]`
                // (`ferra_enum_new`: tag in %rdi, payload in %rsi).
                self.mov_imm64_reg(RDI, *tag as u64);
                self.mov_slot_to_reg(*payload, RSI);
                self.call_sym("ferra_enum_new");
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::EnumTag { dest, src } => {
                // The tag is the box's first quad.
                self.mov_slot_to_reg(*src, RAX);
                self.mem_base(&[0x8B], RAX, RAX, 0);
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::EnumPayload { dest, src } => {
                // The payload is the box's second quad.
                self.mov_slot_to_reg(*src, RAX);
                self.mem_base(&[0x8B], RAX, RAX, 8);
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::EnumNewMulti {
                dest,
                tag,
                payloads,
            } => {
                // B0a: a new user-enum box `[tag:8][payload
                // slots...]` via `ferra_alloc` (`8 * (1 +
                // payloads.len())` bytes). Payloads are stack slots,
                // so they survive the call.
                let size = 8 * (1 + payloads.len());
                self.mov_imm32_reg(RDI, size as u32);
                self.call_sym("ferra_alloc");
                self.rr(&[0x85], RAX, RAX); // test %rax, %rax
                self.jcc_code(CC_JE, "ferra_panic_oom");
                self.mov_imm64_reg(RCX, *tag as u64);
                self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) (tag)
                for (i, p) in payloads.iter().enumerate() {
                    self.mov_slot_to_reg(*p, RCX);
                    self.mem_base(&[0x89], RCX, RAX, (8 + 8 * i) as i32);
                }
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::StrIndex {
                dest,
                base,
                index,
            } => {
                // Phase 7: the byte at `index` of a `String`/`&str`,
                // zero-extended. Bounds check against the length
                // prefix (unsigned: a negative index panics too).
                // The index must be in %rax for `movzbq_indexed`.
                self.mov_slot_to_reg(*base, RCX);
                self.mem_base(&[0x8B], RDX, RCX, -8); // len
                self.mov_slot_to_reg(*index, RAX);
                self.rr(&[0x39], RDX, RAX); // cmp %rdx, %rax
                self.jcc_code(CC_JAE, "ferra_panic_index");
                self.movzbq_indexed(R8, RCX); // movzbq (%rcx,%rax), %r8
                self.mov_reg_to_slot(R8, *dest);
            }
            IrInstr::Drop { src, kind } => {
                // Free the heap value; the helper no-ops on a null
                // pointer and the slot is zeroed, so a repeated
                // drop is harmless. Phase 7: an enum box is freed
                // like any other box (`ferra_drop_box` — the IR
                // already dropped the live payload first); a
                // `Vec<String>` drops its elements first
                // (`ferra_drop_vec_string`).
                let helper = match kind {
                    DropKind::String => "ferra_drop_string",
                    DropKind::Box => "ferra_drop_box",
                    DropKind::Vec => "ferra_drop_vec",
                    DropKind::Slice => "ferra_drop_slice",
                    DropKind::Enum => "ferra_drop_box",
                    DropKind::VecStr => "ferra_drop_vec_string",
                    // v1.2: unlocking stores 0 to the mutex box's
                    // lock word (a null guard is a no-op — see
                    // `ferra_mutex_unlock`).
                    DropKind::MutexGuard => "ferra_mutex_unlock",
                    // v1.3: channel handle drops (both null-safe).
                    DropKind::Sender => "ferra_channel_sender_drop",
                    DropKind::Receiver => "ferra_channel_receiver_drop",
                    // `std::net`: closing the fd (null-safe).
                    DropKind::NetSocket => "ferra_net_close",
                    // v4.0: a trait object drops via its vtable
                    // (the drop function, then freeing the box).
                    DropKind::Dyn => "ferra_dyn_drop",
                    // v4.11: a closure drops via its
                    // environment drop function.
                    DropKind::Closure => "ferra_closure_drop",
                };
                self.mov_slot_to_reg(*src, RDI);
                self.call_sym(helper);
                if let Some(r) = self.reg_of(*src) {
                    self.mov_imm32_reg_zext(r, 0); // mov $0, %r32
                } else {
                    self.mem_rbp(&[0xC7], 0, Self::slot_disp(*src)); // movq $0, slot
                    self.u32(0);
                }
            }
            IrInstr::Call { dest, name, args } => {
                self.emit_call(name, args);
                if let Some(d) = dest {
                    self.mov_reg_to_slot(RAX, *d);
                }
            }
            IrInstr::DynCall {
                dest,
                fn_ptr,
                args,
            } => {
                // v4.0: an indirect call through a function
                // pointer (`dyn Trait` dispatch, §8.2) — the same
                // argument passing as `emit_call`, but the target
                // comes from a temp, loaded into %rax after the
                // arguments are placed (`call *%rax`).
                self.emit_dyn_call(*fn_ptr, args);
                if let Some(d) = dest {
                    self.mov_reg_to_slot(RAX, *d);
                }
            }
            IrInstr::Print { kind, src, stderr } => {
                // v3.1.0: no stdout exists in freestanding mode —
                // halt rather than emit a write syscall.
                if self.is_freestanding() {
                    self.emit_halt();
                    return;
                }
                let fd = if *stderr { 2 } else { 1 };
                let helper = match kind {
                    PrintKind::Int => "ferra_write_i64",
                    PrintKind::Bool => "ferra_write_bool",
                    PrintKind::Str => "ferra_write_str",
                };
                self.mov_slot_to_reg(*src, RDI);
                self.mov_imm32_reg(RSI, fd);
                self.call_sym(helper);
            }
            IrInstr::PrintLit { label, stderr } => {
                if self.is_freestanding() {
                    self.emit_halt();
                    return;
                }
                let fd = if *stderr { 2 } else { 1 };
                let len = prog
                    .str_len(label)
                    .expect("internal error: PrintLit label not interned");
                // `ferra_write_fd(fd, label, len)` — the write
                // syscall on Linux, GetStdHandle + WriteFile on
                // Windows (see `emit_write_fd`).
                self.mov_imm32_reg(RDI, fd);
                self.lea_rip(RSI, label);
                self.mov_imm32_reg(RDX, len as u32);
                self.call_sym("ferra_write_fd");
            }
            IrInstr::PrintNewline { stderr } => {
                if self.is_freestanding() {
                    self.emit_halt();
                    return;
                }
                let fd = if *stderr { 2 } else { 1 };
                self.mov_imm32_reg(RDI, fd);
                self.lea_rip(RSI, ".Lferra_nl");
                self.mov_imm32_reg(RDX, 1);
                self.call_sym("ferra_write_fd");
            }
            IrInstr::Jump { label } => {
                self.jmp_label(f, *label);
            }
            IrInstr::JumpIf { cond, label } => {
                let c = self.use_reg(*cond, RAX);
                self.rr(&[0x85], c, c); // test %c, %c
                self.jcc_label(CC_JNE, f, *label);
            }
            IrInstr::JumpIfNot { cond, label } => {
                let c = self.use_reg(*cond, RAX);
                self.rr(&[0x85], c, c); // test %c, %c
                self.jcc_label(CC_JE, f, *label);
            }
            IrInstr::Label(l) => {
                self.last_store = None;
                self.labels.insert((f, *l), self.code.len());
            }
            IrInstr::Return { src } => {
                match src {
                    Some(t) => self.mov_slot_to_reg(*t, RAX),
                    None => self.bytes(&[0x31, 0xC0]), // xor %eax, %eax
                }
                for (r, disp) in self.saved_regs.clone() {
                    self.mem_rbp(&[0x8B], r, disp); // restore callee-saved
                }
                self.b(0xC9); // leave
                self.b(0xC3); // ret
            }
            IrInstr::Exit { code } => {
                // v3.1.0: in freestanding mode there is no exit
                // syscall — halt instead (a panic in freestanding
                // code lowers to `ferra_panic_halt`, so reaching
                // this arm means a compiler bug, not a program
                // error; halting is the safe failure mode).
                if self.is_freestanding() {
                    self.emit_halt();
                    return;
                }
                // `ferra_exit(code)`: a panic in any thread ends
                // the whole process (exit 101) instead of hanging
                // a joiner. `exit_group` on Linux, `ExitProcess`
                // on Windows. Never returns.
                self.mov_imm32_reg(RDI, *code as i32 as u32);
                self.call_sym("ferra_exit");
            }
        }
    }

    fn emit_bin(&mut self, dest: Temp, op: IrBinOp, lhs: Temp, rhs: Temp) {
        match op {
            IrBinOp::Add
            | IrBinOp::Sub
            | IrBinOp::Mul
            | IrBinOp::BitAnd
            | IrBinOp::BitOr
            | IrBinOp::BitXor => {
                let opcode: &[u8] = match op {
                    IrBinOp::Add => &[0x03],
                    IrBinOp::Sub => &[0x2B],
                    IrBinOp::Mul => &[0x0F, 0xAF],
                    IrBinOp::BitAnd => &[0x23],
                    IrBinOp::BitOr => &[0x0B],
                    IrBinOp::BitXor => &[0x33],
                    _ => unreachable!(),
                };
                // Compute straight into dest's register unless rhs lives there.
                let d = match self.reg_of(dest) {
                    Some(r) if self.reg_of(rhs) != Some(r) => r,
                    _ => RAX,
                };
                self.mov_slot_to_reg(lhs, d);
                self.op_reg_temp(opcode, d, rhs);
                self.def_done(dest, d);
            }
            IrBinOp::Div | IrBinOp::Mod => {
                // Division by zero is a panic in Ferra (exit 101),
                // not a SIGFPE: check the divisor first.
                match self.reg_of(rhs) {
                    Some(r) => self.rr(&[0x85], r, r), // test %r, %r
                    None => {
                        self.mem_rbp(&[0x83], 7, Self::slot_disp(rhs)); // cmpq $0, slot
                        self.b(0);
                    }
                }
                self.jcc_code(CC_JE, "ferra_panic_divzero");
                self.mov_slot_to_reg(lhs, RAX);
                self.bytes(&[0x48, 0x99]); // cqo
                match self.reg_of(rhs) {
                    Some(r) => self.reg_op(&[0xF7], 7, r), // idiv %r
                    None => self.mem_rbp(&[0xF7], 7, Self::slot_disp(rhs)), // idivq slot
                }
                let reg = if op == IrBinOp::Div { RAX } else { RDX };
                self.mov_reg_to_slot(reg, dest);
            }
            IrBinOp::Eq
            | IrBinOp::Ne
            | IrBinOp::Lt
            | IrBinOp::Le
            | IrBinOp::Gt
            | IrBinOp::Ge => {
                let setcc = match op {
                    IrBinOp::Eq => 0x94,
                    IrBinOp::Ne => 0x95,
                    IrBinOp::Lt => 0x9C,
                    IrBinOp::Le => 0x9E,
                    IrBinOp::Gt => 0x9F,
                    IrBinOp::Ge => 0x9D,
                    _ => unreachable!(),
                };
                let l = self.use_reg(lhs, RAX);
                self.op_reg_temp(&[0x3B], l, rhs); // cmp rhs, lhs
                self.bytes(&[0x0F, setcc, 0xC0]); // setcc %al
                self.bytes(&[0x48, 0x0F, 0xB6, 0xC0]); // movzbq %al, %rax
                self.mov_reg_to_slot(RAX, dest);
            }
            IrBinOp::Shl | IrBinOp::Shr => {
                let ext = if op == IrBinOp::Shl { 4 } else { 5 };
                self.mov_slot_to_reg(rhs, RCX);
                self.mov_slot_to_reg(lhs, RAX);
                self.shift_cl(ext, RAX);
                self.mov_reg_to_slot(RAX, dest);
            }
            IrBinOp::StrEq | IrBinOp::StrNe => {
                self.mov_slot_to_reg(lhs, RDI);
                self.mov_slot_to_reg(rhs, RSI);
                self.call_sym("ferra_str_eq");
                if op == IrBinOp::StrNe {
                    self.imm8_reg(6, RAX, 1); // xor $1, %rax
                }
                self.mov_reg_to_slot(RAX, dest);
            }
            // v1.1 (DOGFOOD item 2): lexicographic comparison, -1/0/1.
            IrBinOp::StrCmp => {
                self.mov_slot_to_reg(lhs, RDI);
                self.mov_slot_to_reg(rhs, RSI);
                self.call_sym("ferra_str_cmp");
                self.mov_reg_to_slot(RAX, dest);
            }
            // v1.1 (floats): f64 arithmetic in %xmm0/%xmm1.
            // addsd/subsd/mulsd/divsd %xmm1, %xmm0: F2 0F <op> C1.
            IrBinOp::FAdd | IrBinOp::FSub | IrBinOp::FMul | IrBinOp::FDiv => {
                let opcode: u8 = match op {
                    IrBinOp::FAdd => 0x58,
                    IrBinOp::FSub => 0x5C,
                    IrBinOp::FMul => 0x59,
                    IrBinOp::FDiv => 0x5E,
                    _ => unreachable!(),
                };
                self.movsd_slot_to_xmm(0, lhs);
                self.movsd_slot_to_xmm(1, rhs);
                self.bytes(&[0xF2, 0x0F, opcode, 0xC1]);
                self.movsd_xmm_to_slot(0, dest);
            }
            // v1.1 (floats): `ucomisd %xmm1, %xmm0` (66 0F 2E C1)
            // sets PF=1 when unordered (NaN); the primary
            // condition is combined with `setnp` (NaN comparisons
            // are false) or `setp` for `!=` (NaN != x is true).
            // `and/or %cl, %al` is 20/08 C8; `movzbq %al, %rax`
            // is 48 0F B6 C0.
            IrBinOp::FEq
            | IrBinOp::FNe
            | IrBinOp::FLt
            | IrBinOp::FLe
            | IrBinOp::FGt
            | IrBinOp::FGe => {
                let (setcc, setpf, combine) = match op {
                    IrBinOp::FEq => (0x94, 0x9B, 0x20), // sete, setnp, and
                    IrBinOp::FNe => (0x95, 0x9A, 0x08), // setne, setp, or
                    IrBinOp::FLt => (0x92, 0x9B, 0x20), // setb, setnp, and
                    IrBinOp::FLe => (0x96, 0x9B, 0x20), // setbe, setnp, and
                    IrBinOp::FGt => (0x97, 0x9B, 0x20), // seta, setnp, and
                    IrBinOp::FGe => (0x93, 0x9B, 0x20), // setae, setnp, and
                    _ => unreachable!(),
                };
                self.movsd_slot_to_xmm(0, lhs);
                self.movsd_slot_to_xmm(1, rhs);
                self.bytes(&[0x66, 0x0F, 0x2E, 0xC1]);
                self.bytes(&[0x0F, setcc, 0xC0]);
                self.bytes(&[0x0F, setpf, 0xC1]);
                self.bytes(&[combine, 0xC8]);
                self.bytes(&[0x48, 0x0F, 0xB6, 0xC0]);
                self.mov_reg_to_slot(RAX, dest);
            }
        }
    }

    // ---------- v4.8: SIMD (docs/design/V4.8.md §6) ----------

    /// Stack displacement of lane `i` of the vector whose base
    /// temp is `base`: lanes start at the second slot (temps grow
    /// downward), lane 0 at the lowest address.
    fn simd_lane_disp(base: Temp, kind: SimdKind, i: usize) -> i32 {
        Self::slot_disp(base + 1) + (i * kind.lane_bytes()) as i32
    }

    /// `movups [rbp+disp], %xmmN` (load) / `movups %xmmN,
    /// [rbp+disp]` (store) for a whole 16-byte vector value.
    fn simd_movups(&mut self, load: bool, xmm: u8, base: Temp) {
        self.b(0x0F);
        self.b(if load { 0x10 } else { 0x11 });
        let disp = Self::slot_disp(base + 1);
        if (-128..128).contains(&disp) {
            self.b(modrm(1, xmm, RBP));
            self.b(disp as u8);
        } else {
            self.b(modrm(2, xmm, RBP));
            self.u32(disp as u32);
        }
    }

    /// One SSE register-register instruction: optional prefix,
    /// `0F opcode`, modrm(3, dst, src).
    fn sse_rr(&mut self, prefix: Option<u8>, opcode: u8, dst: u8, src: u8) {
        if let Some(p) = prefix {
            self.b(p);
        }
        self.bytes(&[0x0F, opcode, modrm(3, dst, src)]);
    }

    /// `sse_rr` with an imm8 (shuffles, compare predicates).
    fn sse_rri(&mut self, prefix: Option<u8>, opcode: u8, dst: u8, src: u8, imm: u8) {
        self.sse_rr(prefix, opcode, dst, src);
        self.b(imm);
    }

    /// 32-bit store of `%eax`/`%ecx` to `[rbp+disp]` (no REX.W).
    fn mov_eax_rbp(&mut self, reg: u8, disp: i32) {
        self.b(0x89);
        if (-128..128).contains(&disp) {
            self.b(modrm(1, reg, RBP));
            self.b(disp as u8);
        } else {
            self.b(modrm(2, reg, RBP));
            self.u32(disp as u32);
        }
    }

    /// 32-bit load of `[rbp+disp]` into `%eax`/`%ecx` (zero-extends).
    fn mov_rbp_eax(&mut self, reg: u8, disp: i32) {
        self.b(0x8B);
        if (-128..128).contains(&disp) {
            self.b(modrm(1, reg, RBP));
            self.b(disp as u8);
        } else {
            self.b(modrm(2, reg, RBP));
            self.u32(disp as u32);
        }
    }

    /// `cmpq $0, [rbp+disp]` / `cmpl $0, [rbp+disp]`, then jump to
    /// the divide-by-zero panic when equal.
    fn simd_divzero_check(&mut self, disp: i32, wide: bool) {
        if wide {
            self.b(0x48);
        }
        self.b(0x83);
        if (-128..128).contains(&disp) {
            self.b(modrm(1, 7, RBP));
            self.b(disp as u8);
        } else {
            self.b(modrm(2, 7, RBP));
            self.u32(disp as u32);
        }
        self.b(0);
        self.jcc_code(CC_JE, "ferra_panic_divzero");
    }

    fn emit_simd(
        &mut self,
        dest: Temp,
        op: SimdOp,
        kind: SimdKind,
        a: Temp,
        b: Temp,
        c: Temp,
    ) {
        use SimdKind::*;
        use SimdOp::*;
        // Packed-arithmetic opcode table (prefix, opcode).
        let arith = |op: SimdOp, kind: SimdKind| -> (Option<u8>, u8) {
            match (kind, op) {
                (F32x4, Add) => (None, 0x58),
                (F32x4, Sub) => (None, 0x5C),
                (F32x4, Mul) => (None, 0x59),
                (F32x4, Div) => (None, 0x5E),
                (F64x2, Add) => (Some(0x66), 0x58),
                (F64x2, Sub) => (Some(0x66), 0x5C),
                (F64x2, Mul) => (Some(0x66), 0x59),
                (F64x2, Div) => (Some(0x66), 0x5E),
                (I32x4, Add) => (Some(0x66), 0xFE), // paddd
                (I32x4, Sub) => (Some(0x66), 0xFA), // psubd
                (I64x2, Add) => (Some(0x66), 0xD4), // paddq
                (I64x2, Sub) => (Some(0x66), 0xFB), // psubq
                _ => unreachable!("arith table"),
            }
        };
        match op {
            Add | Sub | Mul | Div
                if kind.is_float() || matches!(op, Add | Sub) =>
            {
                let (prefix, opcode) = arith(op, kind);
                self.simd_movups(true, 0, a);
                self.simd_movups(true, 1, b);
                self.sse_rr(prefix, opcode, 0, 1);
                self.simd_movups(false, 0, dest);
            }
            Mul if kind == I32x4 => {
                // pmulld is SSE4.1; SSE2 pmuludq decomposition:
                // even lanes directly, odd lanes via pshufd,
                // recombine low dwords with punpckldq.
                self.simd_movups(true, 0, a);
                self.simd_movups(true, 1, b);
                self.sse_rr(Some(0x66), 0x28, 2, 0); // movapd xmm2, xmm0
                self.sse_rri(Some(0x66), 0x70, 2, 2, 0x31); // pshufd xmm2, xmm2, 0x31
                self.sse_rr(Some(0x66), 0x28, 3, 1); // movapd xmm3, xmm1
                self.sse_rri(Some(0x66), 0x70, 3, 3, 0x31); // pshufd xmm3, xmm3, 0x31
                self.sse_rr(Some(0x66), 0xF4, 0, 1); // pmuludq xmm0, xmm1
                self.sse_rr(Some(0x66), 0xF4, 2, 3); // pmuludq xmm2, xmm3
                // Gather the low dwords: [e0, e2] and [o1, o3].
                self.sse_rri(Some(0x66), 0x70, 0, 0, 0x08); // pshufd xmm0, xmm0, 0x08
                self.sse_rri(Some(0x66), 0x70, 2, 2, 0x08); // pshufd xmm2, xmm2, 0x08
                self.sse_rr(Some(0x66), 0x62, 0, 2); // punpckldq xmm0, xmm2
                self.simd_movups(false, 0, dest);
            }
            Mul => {
                // i64x2: no SSE2 lane multiply; scalarize.
                for i in 0..2 {
                    self.mem_rbp(&[0x8B], RAX, Self::simd_lane_disp(a, kind, i));
                    self.mem_rbp(&[0x0F, 0xAF], RAX, Self::simd_lane_disp(b, kind, i));
                    self.mem_rbp(&[0x89], RAX, Self::simd_lane_disp(dest, kind, i));
                }
            }
            Div => {
                // Integer lane divide: scalarized idiv per lane,
                // zero divisor panics like scalar `/`.
                for i in 0..kind.lanes() {
                    let bd = Self::simd_lane_disp(b, kind, i);
                    self.simd_divzero_check(bd, kind == I64x2);
                    if kind == I32x4 {
                        // Divide in 64 bits and truncate: i32::MIN
                        // / -1 wraps instead of trapping.
                        self.mem_rbp(&[0x63], RAX, Self::simd_lane_disp(a, kind, i)); // movslq
                        self.mem_rbp(&[0x63], RCX, bd); // movslq
                        self.bytes(&[0x48, 0x99]); // cqo
                        self.bytes(&[0x48, 0xF7, 0xF9]); // idiv %rcx
                        self.mov_eax_rbp(RAX, Self::simd_lane_disp(dest, kind, i));
                    } else {
                        self.mem_rbp(&[0x8B], RAX, Self::simd_lane_disp(a, kind, i));
                        self.mem_rbp(&[0x8B], RCX, bd);
                        // rcx == -1: result is -rax (wrapping,
                        // incl. i64::MIN / -1); else idiv.
                        self.bytes(&[0x48, 0x83, 0xF9, 0xFF]); // cmp $-1, %rcx
                        self.bytes(&[0x75, 0x05]); // jne +5
                        self.bytes(&[0x48, 0xF7, 0xD8]); // neg %rax
                        self.bytes(&[0xEB, 0x05]); // jmp +5
                        self.bytes(&[0x48, 0x99]); // cqo
                        self.bytes(&[0x48, 0xF7, 0xF9]); // idiv %rcx
                        self.mem_rbp(&[0x89], RAX, Self::simd_lane_disp(dest, kind, i));
                    }
                }
            }
            BitAnd | BitOr | BitXor => {
                let opcode = match op {
                    BitAnd => 0xDB, // pand
                    BitOr => 0xEB,  // por
                    _ => 0xEF,      // pxor
                };
                self.simd_movups(true, 0, a);
                self.simd_movups(true, 1, b);
                self.sse_rr(Some(0x66), opcode, 0, 1);
                self.simd_movups(false, 0, dest);
            }
            Neg => {
                if kind.is_float() {
                    // Flip sign bits (xorps/xorpd with mask).
                    self.simd_movups(true, 0, a);
                    let mask: u64 = if kind == F32x4 {
                        0x8000_0000_8000_0000
                    } else {
                        0x8000_0000_0000_0000
                    };
                    self.mov_imm64_reg(RAX, mask);
                    self.bytes(&[0x66, 0x48, 0x0F, 0x6E, 0xC8]); // movq %xmm1, %rax
                    self.sse_rr(Some(0x66), 0x6C, 1, 1); // punpcklqdq xmm1, xmm1
                    let prefix = if kind == F32x4 { None } else { Some(0x66) };
                    self.sse_rr(prefix, 0x57, 0, 1); // xorps/xorpd
                    self.simd_movups(false, 0, dest);
                } else {
                    self.sse_rr(Some(0x66), 0xEF, 0, 0); // pxor xmm0, xmm0
                    self.simd_movups(true, 1, a);
                    let (prefix, opcode) = arith(Sub, kind);
                    self.sse_rr(prefix, opcode, 0, 1);
                    self.simd_movups(false, 0, dest);
                }
            }
            CmpEq | CmpNe | CmpLt | CmpLe | CmpGt | CmpGe => {
                if kind.is_float() {
                    // cmpps/cmppd predicate; gt/ge swap operands
                    // so only eq/ne/lt/le predicates are needed
                    // (NaN-correct in every case).
                    let (swap, imm) = match op {
                        CmpEq => (false, 0),
                        CmpLt => (false, 1),
                        CmpLe => (false, 2),
                        CmpNe => (false, 4),
                        CmpGt => (true, 1),
                        _ => (true, 2), // CmpGe
                    };
                    let (lhs, rhs) = if swap { (b, a) } else { (a, b) };
                    self.simd_movups(true, 0, lhs);
                    self.simd_movups(true, 1, rhs);
                    let prefix = if kind == F32x4 { None } else { Some(0x66) };
                    self.sse_rri(prefix, 0xC2, 0, 1, imm);
                    self.simd_movups(false, 0, dest);
                } else if kind == I32x4 {
                    // pcmpeqd / pcmpgtd; lt swaps, ne/le/ge invert.
                    let (swap, opcode, invert) = match op {
                        CmpEq => (false, 0x76, false),
                        CmpNe => (false, 0x76, true),
                        CmpGt => (false, 0x66, false),
                        CmpLt => (true, 0x66, false),
                        CmpLe => (false, 0x66, true),
                        _ => (true, 0x66, true), // CmpGe
                    };
                    let (lhs, rhs) = if swap { (b, a) } else { (a, b) };
                    self.simd_movups(true, 0, lhs);
                    self.simd_movups(true, 1, rhs);
                    self.sse_rr(Some(0x66), opcode, 0, 1);
                    if invert {
                        self.sse_rr(Some(0x66), 0x76, 1, 1); // pcmpeqd xmm1, xmm1 (ones)
                        self.sse_rr(Some(0x66), 0xEF, 0, 1); // pxor
                    }
                    self.simd_movups(false, 0, dest);
                } else {
                    // i64x2: pcmpgtq is SSE4.2; scalarize.
                    let setcc = match op {
                        CmpEq => 0x94,
                        CmpNe => 0x95,
                        CmpLt => 0x9C,
                        CmpLe => 0x9E,
                        CmpGt => 0x9F,
                        _ => 0x9D,
                    };
                    for i in 0..2 {
                        self.mem_rbp(&[0x8B], RAX, Self::simd_lane_disp(a, kind, i));
                        self.mem_rbp(&[0x3B], RAX, Self::simd_lane_disp(b, kind, i)); // cmp
                        self.bytes(&[0x0F, setcc, 0xC0]); // setcc %al
                        self.bytes(&[0x48, 0x0F, 0xB6, 0xC0]); // movzbq %al, %rax
                        self.bytes(&[0x48, 0xF7, 0xD8]); // neg %rax (0 / -1)
                        self.mem_rbp(&[0x89], RAX, Self::simd_lane_disp(dest, kind, i));
                    }
                }
            }
            Splat => {
                match kind {
                    F32x4 => {
                        self.movsd_slot_to_xmm(0, a);
                        self.bytes(&[0xF2, 0x0F, 0x5A, 0xC0]); // cvtsd2ss
                        self.sse_rri(None, 0xC6, 0, 0, 0); // shufps xmm0, xmm0, 0
                    }
                    F64x2 => {
                        self.movsd_slot_to_xmm(0, a);
                        self.sse_rr(Some(0x66), 0x14, 0, 0); // unpcklpd
                    }
                    I32x4 => {
                        self.mov_slot_to_reg(a, RAX);
                        self.bytes(&[0x66, 0x0F, 0x6E, 0xC0]); // movd %xmm0, %eax
                        self.sse_rri(Some(0x66), 0x70, 0, 0, 0); // pshufd 0
                    }
                    I64x2 => {
                        self.mov_slot_to_reg(a, RAX);
                        self.bytes(&[0x66, 0x48, 0x0F, 0x6E, 0xC0]); // movq %xmm0, %rax
                        self.sse_rr(Some(0x66), 0x6C, 0, 0); // punpcklqdq
                    }
                }
                self.simd_movups(false, 0, dest);
            }
            Extract => {
                // rax = &lane[index] (bounds checked in lowering).
                self.mem_rbp(&[0x8D], RAX, Self::slot_disp(a + 1)); // lea
                self.mov_slot_to_reg(b, RCX);
                if kind.lane_bytes() == 4 {
                    self.bytes(&[0x48, 0x8D, 0x04, 0x88]); // lea (%rax,%rcx,4), %rax
                } else {
                    self.bytes(&[0x48, 0x8D, 0x04, 0xC8]); // lea (%rax,%rcx,8), %rax
                }
                match kind {
                    F32x4 => {
                        self.bytes(&[0xF3, 0x0F, 0x10, 0x00]); // movss (%rax), %xmm0
                        self.bytes(&[0xF3, 0x0F, 0x5A, 0xC0]); // cvtss2sd
                        self.movsd_xmm_to_slot(0, dest);
                    }
                    I32x4 => {
                        self.bytes(&[0x48, 0x63, 0x00]); // movslq (%rax), %rax
                        self.mov_reg_to_slot(RAX, dest);
                    }
                    _ => {
                        self.mem_base(&[0x8B], RAX, RAX, 0); // mov (%rax), %rax
                        self.mov_reg_to_slot(RAX, dest);
                    }
                }
            }
            Insert => {
                self.simd_movups(true, 0, a);
                self.simd_movups(false, 0, dest);
                self.mem_rbp(&[0x8D], RAX, Self::slot_disp(dest + 1)); // lea
                self.mov_slot_to_reg(b, RCX);
                if kind.lane_bytes() == 4 {
                    self.bytes(&[0x48, 0x8D, 0x04, 0x88]);
                } else {
                    self.bytes(&[0x48, 0x8D, 0x04, 0xC8]);
                }
                match kind {
                    F32x4 => {
                        self.movsd_slot_to_xmm(0, c);
                        self.bytes(&[0xF2, 0x0F, 0x5A, 0xC0]); // cvtsd2ss
                        self.bytes(&[0xF3, 0x0F, 0x11, 0x00]); // movss %xmm0, (%rax)
                    }
                    I32x4 => {
                        self.mov_slot_to_reg(c, RCX);
                        self.bytes(&[0x89, 0x08]); // mov %ecx, (%rax)
                    }
                    _ => {
                        self.mov_slot_to_reg(c, RCX);
                        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax)
                    }
                }
            }
            ReduceAdd => {
                self.simd_movups(true, 0, a);
                match kind {
                    F32x4 => {
                        self.sse_rr(None, 0x28, 1, 0); // movaps xmm1, xmm0
                        self.sse_rri(None, 0xC6, 1, 1, 0x4E); // shufps 0x4E
                        self.sse_rr(None, 0x58, 0, 1); // addps
                        self.sse_rr(None, 0x28, 1, 0);
                        self.sse_rri(None, 0xC6, 1, 1, 0xB1); // shufps 0xB1
                        self.sse_rr(None, 0x58, 0, 1);
                        self.bytes(&[0xF3, 0x0F, 0x5A, 0xC0]); // cvtss2sd
                        self.movsd_xmm_to_slot(0, dest);
                    }
                    F64x2 => {
                        self.sse_rr(Some(0x66), 0x28, 1, 0); // movapd
                        self.sse_rr(Some(0x66), 0x15, 1, 1); // unpckhpd
                        self.bytes(&[0xF2, 0x0F, 0x58, 0xC1]); // addsd
                        self.movsd_xmm_to_slot(0, dest);
                    }
                    I32x4 => {
                        self.sse_rri(Some(0x66), 0x70, 1, 0, 0x4E); // pshufd
                        self.sse_rr(Some(0x66), 0xFE, 0, 1); // paddd
                        self.sse_rri(Some(0x66), 0x70, 1, 0, 0xB1);
                        self.sse_rr(Some(0x66), 0xFE, 0, 1);
                        self.bytes(&[0x66, 0x0F, 0x7E, 0xC0]); // movd %eax, %xmm0
                        self.bytes(&[0x48, 0x63, 0xC0]); // movslq %eax, %rax
                        self.mov_reg_to_slot(RAX, dest);
                    }
                    I64x2 => {
                        self.sse_rr(Some(0x66), 0x28, 1, 0); // movapd xmm1, xmm0
                        self.sse_rr(Some(0x66), 0x6D, 1, 1); // punpckhqdq xmm1, xmm1
                        self.sse_rr(Some(0x66), 0xD4, 0, 1); // paddq
                        self.bytes(&[0x66, 0x48, 0x0F, 0x7E, 0xC0]); // movq %rax, %xmm0
                        self.mov_reg_to_slot(RAX, dest);
                    }
                }
            }
            Any | All => {
                self.simd_movups(true, 0, a);
                match kind {
                    F32x4 => self.bytes(&[0x0F, 0x50, 0xC0]), // movmskps
                    F64x2 => self.bytes(&[0x66, 0x0F, 0x50, 0xC0]), // movmskpd
                    _ => self.bytes(&[0x66, 0x0F, 0xD7, 0xC0]), // pmovmskb
                }
                let mask: i32 = match kind {
                    F32x4 => 0xF,
                    F64x2 => 0x3,
                    _ => 0xFFFF,
                };
                // cmp $imm, %eax (3D imm32); sete/setne %al.
                self.b(0x3D);
                self.u32(if op == All { mask as u32 } else { 0 });
                self.bytes(&[0x0F, if op == All { 0x94 } else { 0x95 }, 0xC0]);
                self.bytes(&[0x48, 0x0F, 0xB6, 0xC0]); // movzbq
                self.mov_reg_to_slot(RAX, dest);
            }
            Select => {
                self.simd_movups(true, 0, b); // then
                self.simd_movups(true, 1, a); // mask
                self.sse_rr(Some(0x66), 0xDB, 0, 1); // pand
                self.simd_movups(true, 2, c); // else
                self.sse_rr(Some(0x66), 0xDF, 1, 2); // pandn xmm1, xmm2
                self.sse_rr(Some(0x66), 0xEB, 0, 1); // por
                self.simd_movups(false, 0, dest);
            }
            Load => {
                // Gather lanes from 8-byte element slots (V4.8.md
                // §5): rax = data + offset*8.
                self.mov_slot_to_reg(a, RAX);
                self.mov_slot_to_reg(b, RCX);
                self.bytes(&[0x48, 0x8D, 0x04, 0xC8]); // lea (%rax,%rcx,8), %rax
                for i in 0..kind.lanes() {
                    let disp = Self::simd_lane_disp(dest, kind, i);
                    match kind {
                        F32x4 => {
                            // movsd i*8(%rax), %xmm0; cvtsd2ss;
                            // movss %xmm0, disp(%rbp)
                            self.bytes(&[0xF2, 0x0F, 0x10, 0x40, (i * 8) as u8]);
                            self.bytes(&[0xF2, 0x0F, 0x5A, 0xC0]);
                            self.b(0xF3);
                            self.bytes(&[0x0F, 0x11]);
                            if (-128..128).contains(&disp) {
                                self.b(modrm(1, 0, RBP));
                                self.b(disp as u8);
                            } else {
                                self.b(modrm(2, 0, RBP));
                                self.u32(disp as u32);
                            }
                        }
                        I32x4 => {
                            self.bytes(&[0x8B, 0x48, (i * 8) as u8]); // mov i*8(%rax), %ecx
                            self.mov_eax_rbp(RCX, disp);
                        }
                        _ => {
                            self.bytes(&[0x48, 0x8B, 0x48, (i * 8) as u8]); // mov i*8(%rax), %rcx
                            self.mem_rbp(&[0x89], RCX, disp);
                        }
                    }
                }
            }
            Store => {
                // Scatter lanes to 8-byte element slots.
                self.mov_slot_to_reg(b, RAX);
                self.mov_slot_to_reg(c, RCX);
                self.bytes(&[0x48, 0x8D, 0x04, 0xC8]); // lea (%rax,%rcx,8), %rax
                for i in 0..kind.lanes() {
                    let disp = Self::simd_lane_disp(a, kind, i);
                    match kind {
                        F32x4 => {
                            // movss disp(%rbp), %xmm0; cvtss2sd;
                            // movsd %xmm0, i*8(%rax)
                            self.b(0xF3);
                            self.bytes(&[0x0F, 0x10]);
                            if (-128..128).contains(&disp) {
                                self.b(modrm(1, 0, RBP));
                                self.b(disp as u8);
                            } else {
                                self.b(modrm(2, 0, RBP));
                                self.u32(disp as u32);
                            }
                            self.bytes(&[0xF3, 0x0F, 0x5A, 0xC0]);
                            self.bytes(&[0xF2, 0x0F, 0x11, 0x40, (i * 8) as u8]);
                        }
                        I32x4 => {
                            self.mov_rbp_eax(RCX, disp);
                            // movslq %ecx, %rcx: sign-extend lane
                            self.bytes(&[0x48, 0x63, 0xC9]);
                            self.bytes(&[0x48, 0x89, 0x48, (i * 8) as u8]);
                        }
                        _ => {
                            self.mem_rbp(&[0x8B], RCX, disp);
                            self.bytes(&[0x48, 0x89, 0x48, (i * 8) as u8]);
                        }
                    }
                }
            }
            // Covered by the guarded first arm / Mul / Div arms.
            Add | Sub | Mul | Div => unreachable!("simd arith dispatch"),
        }
    }

    /// Emit a call following the System V ABI: the first 6 arguments
    /// in registers, the rest on the stack (with padding so %rsp
    /// stays 16-byte aligned at the call).
    fn emit_call(&mut self, name: &str, args: &[Temp]) {
        let n_stack = args.len().saturating_sub(6);
        // %rsp is 0 mod 16 here; pushing n_stack words must keep it so.
        let pad = if n_stack % 2 == 1 { 8 } else { 0 };
        if pad > 0 {
            self.imm8_reg(5, RSP, 8); // sub $8, %rsp
        }
        for arg in args.iter().skip(6).rev() {
            self.mov_slot_to_reg(*arg, RAX);
            self.push_reg(RAX);
        }
        for (i, arg) in args.iter().take(6).enumerate() {
            self.mov_slot_to_reg(*arg, ARG_REGS[i]);
        }
        self.call_sym(name);
        let cleanup = n_stack * 8 + pad;
        if cleanup > 0 {
            if cleanup <= 127 {
                self.imm8_reg(0, RSP, cleanup as u8); // add $cleanup, %rsp
            } else {
                self.b(0x48);
                self.b(0x81);
                self.b(0xC4); // add $cleanup, %rsp
                self.u32(cleanup as u32);
            }
        }
    }

    /// v4.0: an indirect call through the function pointer in
    /// the `fn_ptr` temp (`dyn Trait` dispatch, §8.2) — the same
    /// argument passing and stack discipline as `emit_call`, but
    /// the target is loaded into %rax after the arguments are
    /// placed (`call *%rax`), so %rax is free as the call target
    /// (it is not an argument register).
    fn emit_dyn_call(&mut self, fn_ptr: Temp, args: &[Temp]) {
        let n_stack = args.len().saturating_sub(6);
        let pad = if n_stack % 2 == 1 { 8 } else { 0 };
        if pad > 0 {
            self.imm8_reg(5, RSP, 8); // sub $8, %rsp
        }
        for arg in args.iter().skip(6).rev() {
            self.mov_slot_to_reg(*arg, RAX);
            self.push_reg(RAX);
        }
        for (i, arg) in args.iter().take(6).enumerate() {
            self.mov_slot_to_reg(*arg, ARG_REGS[i]);
        }
        self.mov_slot_to_reg(fn_ptr, RAX);
        self.bytes(&[0xFF, 0xD0]); // call *%rax
        let cleanup = n_stack * 8 + pad;
        if cleanup > 0 {
            if cleanup <= 127 {
                self.imm8_reg(0, RSP, cleanup as u8); // add $cleanup, %rsp
            } else {
                self.b(0x48);
                self.b(0x81);
                self.b(0xC4); // add $cleanup, %rsp
                self.u32(cleanup as u32);
            }
        }
    }
}

// ---------- runtime ----------

impl Emitter {
    fn emit_runtime(&mut self, prog: &IrProgram) {
        if self.is_feros() {
            // Every `syscall()` site in the helpers below calls
            // this trampoline on FerOS (see `Emitter::syscall`).
            self.emit_feros_syscall();
        }
        self.emit_alloc();
        self.emit_free();
        self.emit_realloc();
        // Windows port (docs/design/WINDOWS-MACOS.md §5.1): the four OS
        // primitives factored out of the inline syscall sites, one
        // implementation per target.
        self.emit_write_fd();
        if self.is_windows() {
            // v4.11: `std::io` fd resolution + EOF-translating
            // `ReadFile` wrapper (Windows only; see below).
            self.emit_win_fd_handle();
            self.emit_win_read();
        }
        self.emit_exit();
        self.emit_futex_wait();
        self.emit_futex_wake();
        self.emit_write_i64();
        self.emit_write_bool();
        self.emit_write_str();
        self.emit_str_eq();
        self.emit_str_cmp();
        self.emit_str_case(true);
        self.emit_str_case(false);
        self.emit_char_case(true);
        self.emit_char_case(false);
        self.emit_panic(
            "ferra_panic_divzero",
            ".Lferra_divzero",
            b"attempt to divide by zero\n".len(),
        );
        self.emit_string_from();
        self.emit_box_new();
        self.emit_drop_string();
        self.emit_drop("ferra_drop_box", "db_done");
        self.emit_vec_new();
        self.emit_vec_push();
        self.emit_slice_new();
        self.emit_slice_of_array();
        self.emit_drop("ferra_drop_vec", "dv_done");
        self.emit_drop("ferra_drop_slice", "dslice_done");
        self.emit_enum_new();
        self.emit_drop_vec_string();
        self.emit_string_from_cstr();
        self.emit_string_from_bytes();
        self.emit_str_concat();
        self.emit_str_slice();
        self.emit_stdlib_batch();
        self.emit_string_from_char();
        self.emit_int_to_string();
        self.emit_bool_to_string();
        self.emit_str_contains();
        self.emit_str_find();
        self.emit_path_to_cstr();
        self.emit_write_to_string(false);
        self.emit_write_bytes(false);
        // v4.6: `std::fs::append` / `append_bytes`.
        self.emit_write_to_string(true);
        self.emit_write_bytes(true);
        self.emit_set_executable();
        self.emit_args();
        self.emit_read_to_string();
        // v4.2 (docs/design/V4.2.md §1.5): `std::fs::read_bytes`
        // and `std::time::unix_now`.
        self.emit_read_bytes();
        self.emit_unix_now();
        // v4.6: `ferra_clock_nanos` for the rest of `std::time`.
        self.emit_clock_nanos();
        // v4.2: `std::fs::read_up_to` (at most `n` bytes;
        // docs/design/V4.2.md §4.7 `crypto::random_bytes`).
        self.emit_read_up_to();
        // v2.0 port (P0): the three new std functions.
        self.emit_create_dir_all();
        self.emit_read_dir();
        self.emit_current_dir();
        // v3.4 (docs/design/V3.4.md §7): the two new std
        // functions `remove_file` / `remove_dir`.
        self.emit_remove_file();
        self.emit_remove_dir();
        // LSP port (P0): the two new stdin std functions.
        self.emit_read_stdin_line();
        self.emit_read_stdin_bytes();
        // v4.7: std::io fd helpers + std::process spawn/wait.
        self.emit_io_read_fd();
        self.emit_io_write_fd();
        self.emit_io_close_fd();
        self.emit_io_open();
        self.emit_process_spawn();
        self.emit_process_wait();
        self.emit_process_id();
        self.emit_process_exit();
        // v4.5 (docs/design/V4.5.md §7): process capture.
        self.emit_process_run_capture();
        // v1.2: threads and mutexes (see docs/design/V1.2.md §3–§4).
        self.emit_mutex_new();
        self.emit_mutex_lock();
        self.emit_mutex_unlock();
        // v3.2: `try_lock` / poisoning (docs/design/V3.2.md §5).
        self.emit_mutex_try_lock();
        self.emit_mutex_lock_poisoned();
        self.emit_mutex_is_poisoned();
        self.emit_thread_spawn();
        self.emit_thread_join();
        // v3.2: `sleep` / `yield_now` (docs/design/V3.2.md §2).
        self.emit_thread_sleep();
        self.emit_thread_yield();
        // v3.2: atomics (docs/design/V3.2.md §1).
        self.emit_atomic_new();
        self.emit_atomic_load();
        self.emit_atomic_store();
        self.emit_atomic_compare_exchange();
        // v1.3: channels (see docs/design/V1.3.md §5).
        self.emit_channel_new();
        self.emit_channel_send();
        self.emit_channel_recv();
        self.emit_channel_clone_sender();
        self.emit_channel_sender_drop();
        self.emit_channel_receiver_drop();
        // v3.2: channel upgrades (docs/design/V3.2.md §4).
        self.emit_channel_try_send();
        self.emit_channel_try_recv();
        self.emit_channel_new_unbounded();
        self.emit_channel_select2();
        // `std::net` (docs/design/NET.md §1): the socket runtime.
        // Address parsing/formatting and the box layout are
        // shared; the OS-touching helpers are Linux raw syscalls
        // (`emit_net_*`) or Winsock calls (`emit_net_*_win`,
        // docs/design/NET.md §1.9). macOS/FerOS reject `std::net`
        // before emission, so their (unreachable) helpers stay
        // the Linux-shaped ones.
        self.emit_net_parse_addr();
        self.emit_net_parse_addr6();
        self.emit_net_sockaddr();
        self.emit_net_sockaddr6();
        self.emit_net_put_u32();
        self.emit_net_put_ipv6();
        self.emit_net_box_new();
        if self.is_windows() {
            self.emit_win_wsa_init();
            self.emit_net_tcp_bind_win();
            self.emit_net_udp_bind_win();
            self.emit_net_tcp_accept_win();
            self.emit_net_tcp_connect_win();
            self.emit_net_tcp_read_win();
            self.emit_net_tcp_write_all_win();
            self.emit_net_tcp_write_str_win();
            self.emit_net_udp_send_to_win();
            self.emit_net_udp_recv_from_win();
            self.emit_net_close_win();
            self.emit_net_shutdown_win();
            self.emit_net_clone_win();
            self.emit_net_set_timeout_win(true);
            self.emit_net_set_timeout_win(false);
            self.emit_net_set_nonblocking_win();
            self.emit_net_local_addr_win();
        } else {
            self.emit_net_tcp_bind();
            self.emit_net_udp_bind();
            self.emit_net_tcp_accept();
            self.emit_net_tcp_connect();
            self.emit_net_tcp_read();
            self.emit_net_tcp_write_all();
            self.emit_net_tcp_write_str();
            self.emit_net_udp_send_to();
            self.emit_net_udp_recv_from();
            self.emit_net_close();
            // v4.2 (docs/design/V4.2.md §1.5/§4.1): socket extensions.
            self.emit_net_shutdown();
            self.emit_net_clone();
            self.emit_net_set_timeout(true);
            self.emit_net_set_timeout(false);
            self.emit_net_set_nonblocking();
            self.emit_net_local_addr();
        }
        self.emit_net_utf8_validate();
        self.emit_string_from_utf8();
        self.emit_panic(
            "ferra_panic_chan_closed",
            ".Lferra_chan_closed",
            b"send on closed channel\n".len(),
        );
        self.emit_panic(
            "ferra_panic_chan_cap",
            ".Lferra_chan_cap",
            b"channel capacity must be positive\n".len(),
        );
        // v3.2: `Mutex` poisoning (docs/design/V3.2.md §5.2).
        self.emit_panic(
            "ferra_panic_mutex_poisoned",
            ".Lferra_mutex_poisoned",
            b"mutex is poisoned\n".len(),
        );
        self.emit_panic(
            "ferra_panic_index",
            ".Lferra_index",
            b"index out of bounds\n".len(),
        );
        self.emit_panic("ferra_panic_oom", ".Lferra_oom", b"out of memory\n".len());
        // v4.0: `dyn Trait` (§8.2) — the vtable initializer (only
        // when the program has vtables) and the drop helper.
        if !prog.dyn_vtables.is_empty() {
            self.emit_dyn_vtables_init(prog);
        }
        self.emit_dyn_drop();
        // v4.11: closure environment drop helper.
        self.emit_closure_drop();
        // v4.0: `Condvar` (§6/§8.4) — the condition-variable
        // runtime (futex generation counter on Linux,
        // CONDITION_VARIABLE on Windows, pthread_cond_t on
        // macOS).
        self.emit_condvar_new();
        self.emit_condvar_wait();
        self.emit_condvar_notify_one();
        self.emit_condvar_notify_all();
        // Windows/macOS-only helpers: the command-line parser
        // (Windows) and the thread trampoline (both — they call
        // OS imports, so they must not be emitted on Linux, where
        // an Import fixup would fail to resolve). On macOS
        // `ferra_init_args` is a no-op: the LC_MAIN entry shim
        // already stored argc/argv (see docs/design/WINDOWS-MACOS.md §4.6).
        if self.is_windows() || self.is_macos() {
            self.emit_init_args();
            self.emit_thread_trampoline();
        }
    }

    /// `xchg %eax, <data symbol>(%rip)` — a locked atomic
    /// exchange against a `.rodata` quad (the `xchg` is
    /// implicitly locked when the operand is memory, so no
    /// separate `lock` prefix and no address register are
    /// needed — this is what the allocator lock uses, so its
    /// fast path is one instruction plus the `xchg`).
    fn xchg_rip(&mut self, symbol: &str) {
        self.b(0x87);
        self.b(modrm(0, 0, 5));
        self.fixup(Target::Data(symbol.to_string()));
    }

    /// FerOS only: `ferra_feros_syscall` — the translation
    /// trampoline every runtime `syscall()` site calls on this
    /// target (docs/design/FEROS-TARGET.md §3). Entry follows
    /// the Linux syscall convention the helpers set up: number
    /// in rax, args in rdi/rsi/rdx/r10/r8/r9. Exit: result in
    /// rax (negative errno on failure); every other register
    /// is preserved except rcx/r11, exactly like the Linux
    /// `syscall` instruction. The FerOS kernel itself
    /// preserves everything except rax across `int 0x80`, so
    /// the chunk/retry loops below keep their state in
    /// r12-r15 (saved on entry) and only reload rdi/rsi/rdx
    /// per attempt.
    fn emit_feros_syscall(&mut self) {
        self.sym("ferra_feros_syscall");
        for reg in [RBX, R12, R13, R14, R15, RDI, RSI, RDX, R8, R9, R10] {
            self.push_reg(reg);
        }
        self.rr(&[0x89], RDI, R12); // arg0
        self.rr(&[0x89], RSI, R13); // arg1
        self.rr(&[0x89], RDX, R14); // arg2
        self.rr(&[0x89], R10, R15); // arg3 (reused as loop state)
        // Dispatch on the Linux number in rax.
        let dispatch: &[(u32, &'static str)] = &[
            (0, "fsc_read"),
            (1, "fsc_write"),
            (2, "fsc_open"),
            (3, "fsc_close"),
            (9, "fsc_mmap"),
            (11, "fsc_zero"),  // munmap: leak until exit
            (13, "fsc_zero"),  // rt_sigaction: no signals
            (24, "fsc_yield"), // sched_yield
            (35, "fsc_nanosleep"),
            (39, "fsc_getpid"),
            (60, "fsc_exit"),
            (79, "fsc_getcwd"), // current_dir: always "/"
            (83, "fsc_mkdir"),
            (84, "fsc_unlink_path"), // rmdir -> SYS_UNLINK
            (90, "fsc_chmod"),
            (202, "fsc_futex"),
            (228, "fsc_clock"),
            (231, "fsc_exit"), // exit_group
            (262, "fsc_stat"), // newfstatat
            (263, "fsc_unlinkat"),
            (318, "fsc_getrandom"),
        ];
        for (nr, label) in dispatch {
            if *nr <= 127 {
                self.imm8_reg(7, RAX, *nr as u8); // cmp $nr, %rax
            } else {
                self.bytes(&[0x48, 0x3D]); // cmp $nr, %rax (imm32)
                self.u32(*nr);
            }
            self.jcc_local(CC_JE, label);
        }
        self.mov_imm32_reg(RAX, (-38i32) as u32); // -ENOSYS
        self.jmp_local("fsc_done");

        // Shared tail: restore the preserved registers, return
        // rax. Also the sleep-then-retry helper entry is
        // inlined at each site (rdi/rsi/rdx are reloaded from
        // r12-r14 after it, since it clobbers them).
        self.local("fsc_done");
        for reg in [R10, R9, R8, RDX, RSI, RDI, R15, R14, R13, R12, RBX] {
            self.pop_reg(reg);
        }
        self.ret();
        self.local("fsc_zero");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax
        self.jmp_local("fsc_done");
        self.local("fsc_getpid");
        self.mov_imm32_reg(RAX, 1);
        self.jmp_local("fsc_done");
        // getcwd(buf, size) -> "/" (Stage 3): FerOS has no
        // per-process cwd; relative paths resolve from the
        // root, so "/" is the honest answer. Returns buf,
        // like Linux. A buffer under 2 bytes is -ERANGE.
        self.local("fsc_getcwd");
        self.imm8_reg(7, R13, 2); // cmp $2, %r13 (size)
        self.jcc_local(CC_JB, "fsc_erange");
        self.bytes(&[0x41, 0xC6, 0x04, 0x24, 0x2F]); // movb $'/', (%r12)
        self.bytes(&[0x41, 0xC6, 0x44, 0x24, 0x01, 0x00]); // movb $0, 1(%r12)
        self.rr(&[0x89], R12, RAX); // return buf
        self.jmp_local("fsc_done");
        self.local("fsc_erange");
        self.mov_imm32_reg(RAX, (-34i32) as u32); // -ERANGE
        self.jmp_local("fsc_done");
        self.local("fsc_exit");
        self.rr(&[0x89], R12, RDI); // exit code
        self.bytes(&[0x31, 0xC0]); // SYS_EXIT = 0
        self.int80();
        self.bytes(&[0x0F, 0x0B]); // ud2 (unreachable)
        self.local("fsc_yield");
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi
        self.mov_imm32_reg(RAX, 4); // SYS_YIELD
        self.int80();
        self.bytes(&[0x31, 0xC0]);
        self.jmp_local("fsc_done");

        // Simple one-shot mappings with EAGAIN retry (the VFS
        // lock is try-locked in syscall context, so a busy
        // filesystem returns -11 and the caller must retry —
        // the same pattern the FerOS prelude uses).
        // close(fd) -> SYS_CLOSE 9.
        self.local("fsc_close");
        self.rr(&[0x89], R12, RDI);
        self.mov_imm32_reg(RAX, 9);
        self.int80();
        self.imm8_reg(7, RAX, (-11i8) as u8); // cmp $-11, %rax
        self.jcc_local(CC_JE, "fsc_close_retry");
        self.jmp_local("fsc_done");
        self.local("fsc_close_retry");
        self.feros_sleep10();
        self.jmp_local("fsc_close");
        // mkdir(path, mode) -> SYS_MKDIR 10 (mode dropped).
        self.local("fsc_mkdir");
        self.rr(&[0x89], R12, RDI);
        self.mov_imm32_reg(RAX, 10);
        self.int80();
        self.imm8_reg(7, RAX, (-11i8) as u8);
        self.jcc_local(CC_JE, "fsc_mkdir_retry");
        self.jmp_local("fsc_done");
        self.local("fsc_mkdir_retry");
        self.feros_sleep10();
        self.jmp_local("fsc_mkdir");
        // chmod(path, mode) -> SYS_CHMOD 24.
        self.local("fsc_chmod");
        self.rr(&[0x89], R12, RDI);
        self.rr(&[0x89], R13, RSI);
        self.mov_imm32_reg(RAX, 24);
        self.int80();
        self.imm8_reg(7, RAX, (-11i8) as u8);
        self.jcc_local(CC_JE, "fsc_chmod_retry");
        self.jmp_local("fsc_done");
        self.local("fsc_chmod_retry");
        self.feros_sleep10();
        self.jmp_local("fsc_chmod");
        // rmdir(path) -> SYS_UNLINK 26.
        self.local("fsc_unlink_path");
        self.rr(&[0x89], R12, RDI);
        self.mov_imm32_reg(RAX, 26);
        self.int80();
        self.imm8_reg(7, RAX, (-11i8) as u8);
        self.jcc_local(CC_JE, "fsc_unlink_retry");
        self.jmp_local("fsc_done");
        self.local("fsc_unlink_retry");
        self.feros_sleep10();
        self.jmp_local("fsc_unlink_path");
        // unlinkat(AT_FDCWD, path, flags) -> SYS_UNLINK 26.
        self.local("fsc_unlinkat");
        self.rr(&[0x89], R13, RDI); // path is arg1
        self.mov_imm32_reg(RAX, 26);
        self.int80();
        self.imm8_reg(7, RAX, (-11i8) as u8);
        self.jcc_local(CC_JE, "fsc_unlinkat_retry");
        self.jmp_local("fsc_done");
        self.local("fsc_unlinkat_retry");
        self.feros_sleep10();
        self.jmp_local("fsc_unlinkat");
        // open(path, flags, mode) -> SYS_OPEN 8. FerOS shares
        // the Linux values for the access mode and
        // O_CREAT/O_TRUNC/O_APPEND; mask everything else off.
        self.local("fsc_open");
        self.rr(&[0x89], R12, RDI);
        self.rr(&[0x89], R13, RSI);
        self.bytes(&[0x48, 0x81, 0xE6]); // and $0x643, %rsi
        self.u32(0x643);
        self.rr(&[0x89], R14, RDX);
        self.mov_imm32_reg(RAX, 8);
        self.int80();
        self.imm8_reg(7, RAX, (-11i8) as u8);
        self.jcc_local(CC_JE, "fsc_open_retry");
        self.jmp_local("fsc_done");
        self.local("fsc_open_retry");
        self.feros_sleep10();
        self.jmp_local("fsc_open");

        // read(fd, buf, len) -> SYS_READ 2, one chunk of at
        // most 64 KiB (the kernel's user-buffer cap); a short
        // read is valid Linux semantics and the helpers loop.
        // EAGAIN retries; a 0 on fd 0 is the non-blocking
        // console with no input yet, so retry after sleep to
        // give stdin Linux blocking semantics (fd >= 3 keeps
        // 0 = EOF).
        self.local("fsc_read");
        self.rr(&[0x85], R14, R14); // len == 0?
        self.jcc_local(CC_JE, "fsc_zero");
        self.rr(&[0x89], R12, RDI);
        self.rr(&[0x89], R13, RSI);
        self.rr(&[0x89], R14, RDX);
        self.mov_imm32_reg(RCX, 65536);
        self.rr(&[0x39], RCX, RDX); // cmp %rcx, %rdx
        self.jcc_local(CC_JBE, "fsc_read_go"); // len <= 64 KiB
        self.rr(&[0x89], RCX, RDX);
        self.local("fsc_read_go");
        self.mov_imm32_reg(RAX, 2);
        self.int80();
        self.imm8_reg(7, RAX, (-11i8) as u8);
        self.jcc_local(CC_JE, "fsc_read_retry");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JNE, "fsc_done");
        self.rr(&[0x85], R12, R12); // fd 0 and 0 bytes: wait
        self.jcc_local(CC_JE, "fsc_read_retry");
        self.jmp_local("fsc_done");
        self.local("fsc_read_retry");
        self.feros_sleep10();
        self.jmp_local("fsc_read");

        // write(fd, buf, len) -> SYS_WRITE 1, chunked to
        // 64 KiB with partial-write and EAGAIN retry; returns
        // the total written (or the first error).
        self.local("fsc_write");
        self.bytes(&[0x4D, 0x31, 0xFF]); // xor %r15, %r15 (total)
        self.local("fsc_write_loop");
        self.rr(&[0x85], R14, R14); // remaining == 0?
        self.jcc_local(CC_JE, "fsc_write_total");
        self.rr(&[0x89], R12, RDI);
        self.rr(&[0x89], R13, RSI);
        self.rr(&[0x89], R14, RDX);
        self.mov_imm32_reg(RCX, 65536);
        self.rr(&[0x39], RCX, RDX);
        self.jcc_local(CC_JBE, "fsc_write_go");
        self.rr(&[0x89], RCX, RDX);
        self.local("fsc_write_go");
        self.mov_imm32_reg(RAX, 1);
        self.int80();
        self.imm8_reg(7, RAX, (-11i8) as u8);
        self.jcc_local(CC_JE, "fsc_write_retry");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JLE, "fsc_write_err"); // error or 0
        self.rr(&[0x01], RAX, R15); // total += n
        self.rr(&[0x01], RAX, R13); // buf += n
        self.rr(&[0x29], RAX, R14); // remaining -= n
        self.jmp_local("fsc_write_loop");
        self.local("fsc_write_retry");
        self.feros_sleep10();
        self.jmp_local("fsc_write_loop");
        self.local("fsc_write_err");
        self.rr(&[0x85], R15, R15);
        self.jcc_local(CC_JE, "fsc_done"); // nothing written: rax
        self.local("fsc_write_total");
        self.rr(&[0x89], R15, RAX);
        self.jmp_local("fsc_done");

        // mmap(addr, len, ...) -> bump allocation from the
        // loader-mapped heap (anonymous mappings only; the
        // allocator never asks for anything else).
        self.local("fsc_mmap");
        self.rr(&[0x89], R13, RAX); // len
        self.bytes(&[0x48, 0x05]); // add $4095, %rax
        self.u32(4095);
        self.bytes(&[0x48, 0x25, 0x00, 0xF0, 0xFF, 0xFF]); // and $-4096
        self.load_rip(RCX, "ferra_feros_heap_cur");
        self.rr(&[0x89], RCX, R15); // old cur (return value)
        self.rr(&[0x89], RCX, RDX);
        self.rr(&[0x01], RAX, RDX); // new cur = cur + rounded len
        self.rr(&[0x39], RCX, RDX); // cmp %rcx, %rdx (overflow?)
        self.jcc_local(CC_JB, "fsc_enomem");
        self.load_rip(RCX, "ferra_feros_heap_end");
        self.rr(&[0x39], RCX, RDX); // cmp %rcx, %rdx
        self.jcc_local(CC_JA, "fsc_enomem"); // new cur > end
        self.store_rip(RDX, "ferra_feros_heap_cur");
        self.rr(&[0x89], R15, RAX);
        self.jmp_local("fsc_done");
        self.local("fsc_enomem");
        self.mov_imm32_reg(RAX, (-12i32) as u32); // -ENOMEM
        self.jmp_local("fsc_done");

        // nanosleep(timespec, rem) -> SYS_SLEEP 5 (ms).
        self.local("fsc_nanosleep");
        self.mem_base(&[0x8B], RAX, R12, 0); // tv_sec
        self.bytes(&[0x48, 0x69, 0xC0]); // imul $1000, %rax, %rax
        self.u32(1000);
        self.rr(&[0x89], RAX, R15);
        self.mem_base(&[0x8B], RAX, R12, 8); // tv_nsec
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.mov_imm32_reg(RCX, 1_000_000);
        self.reg_op(&[0xF7], 6, RCX); // div %rcx
        self.rr(&[0x01], RAX, R15); // ms = sec*1000 + nsec/1e6
        self.rr(&[0x89], R15, RDI);
        self.mov_imm32_reg(RAX, 5);
        self.int80();
        self.bytes(&[0x31, 0xC0]);
        self.jmp_local("fsc_done");

        // futex(uaddr, op, val, ...) -> yield semantics:
        // WAIT returns 0 at once when the word changed, else
        // yields once and returns 0 (spurious wakeup; callers
        // loop). WAKE is a no-op. Single-threaded Stage 1.
        self.local("fsc_futex");
        self.imm8_reg(7, R13, 1); // op == FUTEX_WAKE?
        self.jcc_local(CC_JE, "fsc_zero");
        self.rr(&[0x85], R13, R13); // op == FUTEX_WAIT?
        self.jcc_local(CC_JNE, "fsc_enosys");
        self.mem_base(&[0x8B], RAX, R12, 0); // *uaddr
        self.rr(&[0x39], R14, RAX); // cmp %r14, %rax
        self.jcc_local(CC_JNE, "fsc_zero"); // changed: return 0
        self.jmp_local("fsc_yield");
        self.local("fsc_enosys");
        self.mov_imm32_reg(RAX, (-38i32) as u32);
        self.jmp_local("fsc_done");

        // clock_gettime(clockid, timespec): realtime from
        // SYS_TIME 30 (epoch seconds, nsec 0), monotonic from
        // SYS_TICKS 21 (100 Hz).
        self.local("fsc_clock");
        self.rr(&[0x85], R12, R12); // CLOCK_REALTIME?
        self.jcc_local(CC_JNE, "fsc_clock_mono");
        self.mov_imm32_reg(RAX, 30);
        self.int80();
        self.mem_base(&[0x89], RAX, R13, 0); // tv_sec
        self.mem_base(&[0xC7], 0, R13, 8); // tv_nsec = 0
        self.u32(0);
        self.bytes(&[0x31, 0xC0]);
        self.jmp_local("fsc_done");
        self.local("fsc_clock_mono");
        self.mov_imm32_reg(RAX, 21);
        self.int80(); // rax = ticks
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.mov_imm32_reg(RCX, 100);
        self.reg_op(&[0xF7], 6, RCX); // div %rcx: sec, rem ticks
        self.mem_base(&[0x89], RAX, R13, 0); // tv_sec
        self.rr(&[0x89], RDX, RAX); // rem ticks
        self.bytes(&[0x48, 0x69, 0xC0]); // imul $10_000_000, %rax
        self.u32(10_000_000);
        self.mem_base(&[0x89], RAX, R13, 8); // tv_nsec
        self.bytes(&[0x31, 0xC0]);
        self.jmp_local("fsc_done");

        // newfstatat(AT_FDCWD, path, statbuf, flags) ->
        // SYS_STAT 34 into a stack scratch, then fill the two
        // Linux fields the runtime reads: st_mode at +24
        // (S_IFDIR/S_IFREG | permission bits) and st_size at
        // +48. The rest of the first 64 bytes is zeroed.
        self.local("fsc_stat");
        self.imm8_reg(5, RSP, 48); // sub $48, %rsp (scratch)
        self.rr(&[0x89], R13, RDI); // path
        self.rr(&[0x89], RSP, RSI); // scratch (40 bytes used)
        self.mov_imm32_reg(RAX, 34);
        self.int80();
        self.imm8_reg(7, RAX, (-11i8) as u8);
        self.jcc_local(CC_JE, "fsc_stat_retry");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JNE, "fsc_stat_out"); // error in rax
        // Zero statbuf[0..64).
        self.bytes(&[0x31, 0xC9]); // xor %ecx, %ecx
        self.local("fsc_stat_zero");
        self.bytes(&[0x49, 0xC7, 0x04, 0x0E]); // movq $0, (%r14,%rcx)
        self.u32(0);
        self.imm8_reg(0, RCX, 8); // add $8, %rcx
        self.imm8_reg(7, RCX, 64); // cmp $64, %rcx
        self.jcc_local(CC_JB, "fsc_stat_zero");
        // st_mode: type word at scratch+32 (2 = directory),
        // permission bits at scratch+16.
        self.bytes(&[0x48, 0x8B, 0x44, 0x24, 0x20]); // mov 32(%rsp), %rax
        self.imm8_reg(7, RAX, 2);
        self.jcc_local(CC_JE, "fsc_stat_dir");
        self.mov_imm32_reg(RAX, 0x8000); // S_IFREG
        self.jmp_local("fsc_stat_mode");
        self.local("fsc_stat_dir");
        self.mov_imm32_reg(RAX, 0x4000); // S_IFDIR
        self.local("fsc_stat_mode");
        self.bytes(&[0x48, 0x8B, 0x4C, 0x24, 0x10]); // mov 16(%rsp), %rcx
        self.bytes(&[0x48, 0x81, 0xE1]); // and $0o7777, %rcx
        self.u32(0o7777);
        self.rr(&[0x09], RCX, RAX); // or %rcx, %rax
        self.mem_base(&[0x89], RAX, R14, 24); // st_mode (u32 at +24)
        self.bytes(&[0x48, 0x8B, 0x44, 0x24, 0x18]); // mov 24(%rsp), %rax (size)
        self.mem_base(&[0x89], RAX, R14, 48); // st_size
        self.bytes(&[0x31, 0xC0]);
        self.local("fsc_stat_out");
        self.imm8_reg(0, RSP, 48); // add $48, %rsp
        self.jmp_local("fsc_done");
        self.local("fsc_stat_retry");
        self.imm8_reg(0, RSP, 48);
        self.feros_sleep10();
        self.jmp_local("fsc_stat");

        // getrandom(buf, len, flags) -> SYS_GETRANDOM 37,
        // chunked to the kernel's 1024-byte cap.
        self.local("fsc_getrandom");
        self.bytes(&[0x4D, 0x31, 0xFF]); // total = 0
        self.local("fsc_gr_loop");
        self.rr(&[0x85], R13, R13); // remaining == 0?
        self.jcc_local(CC_JE, "fsc_write_total");
        self.rr(&[0x89], R12, RDI);
        self.rr(&[0x89], R13, RSI);
        self.mov_imm32_reg(RCX, 1024);
        self.rr(&[0x39], RCX, RSI);
        self.jcc_local(CC_JBE, "fsc_gr_go");
        self.rr(&[0x89], RCX, RSI);
        self.local("fsc_gr_go");
        self.mov_imm32_reg(RAX, 37);
        self.int80();
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JLE, "fsc_write_err"); // shared tail
        self.rr(&[0x01], RAX, R15);
        self.rr(&[0x01], RAX, R12); // buf += n
        self.rr(&[0x29], RAX, R13); // remaining -= n
        self.jmp_local("fsc_gr_loop");
    }

    /// FerOS trampoline helper: `SYS_SLEEP` 10 ms (one tick),
    /// clobbering rdi/rax. Callers reload their args from
    /// r12-r14 afterwards.
    fn feros_sleep10(&mut self) {
        self.mov_imm32_reg(RDI, 10);
        self.mov_imm32_reg(RAX, 5); // SYS_SLEEP
        self.int80();
    }

    /// The allocator lock: one word (`ferra_alloc_lock`, 0 =
    /// free) guarding `ferra_alloc` / `ferra_free` — the arena
    /// bump pointer, the freelist, and the `mmap`/`munmap`
    /// paths — so two threads allocating at once cannot hand
    /// out overlapping blocks (docs/design/NET.md §7 Q16). States: 0 =
    /// free, 1 = locked, 2 = locked with a waiter.
    /// Linux: a 3-state futex lock — a locked `xchg` to claim,
    /// `FUTEX_WAIT` on state 2 when contended, `FUTEX_WAKE` on
    /// release when a waiter was seen. The `futex` syscall
    /// clobbers `%rcx`, so the wait loop re-loads the lock
    /// address after every wait. Windows: the word IS an
    /// SRWLOCK (8 bytes, zero-initialised — the same layout as
    /// the `Mutex` boxes), acquired/released with the Win32
    /// calls. macOS: a plain spinlock (`xchg` + `pause`) —
    /// the `pthread_mutex_t` used by `Mutex` needs a heap
    /// object and one-time init, which cannot run before the
    /// first allocation; hold times are a few instructions
    /// (one `mmap` at most), so spinning is acceptable there.
    /// Both sequences preserve `%rdi` (the caller's size /
    /// pointer); the release preserves `%rax` as well, so it
    /// can run on the return path of `ferra_alloc`. `spin` /
    /// `done` are this site's local labels — `alloc` and
    /// `free` each emit their own copy, so the labels must
    /// differ per site.
    fn emit_alloc_lock_acquire(&mut self, spin: &'static str, done: &'static str) {
        if self.is_windows() {
            self.lea_rip(RCX, "ferra_alloc_lock");
            self.win_prologue(0);
            self.win_call("AcquireSRWLockExclusive");
            return;
        }
        if self.is_macos() || self.is_feros() {
            // FerOS: same spinlock (single-threaded Stage 1, so
            // it is never contended; docs/design/FEROS-TARGET.md §3).
            self.local(spin);
            self.mov_imm32_reg(RAX, 1); // mov $1, %eax
            self.xchg_rip("ferra_alloc_lock"); // xchg %eax, lock
            self.rr(&[0x85], RAX, RAX); // test %rax, %rax
            self.jcc_local(CC_JE, done);
            self.bytes(&[0xF3, 0x90]); // pause
            self.jmp_local(spin);
            self.local(done);
            return;
        }
        // Claim: xchg 1, old value in %eax; 0 means we got it.
        self.mov_imm32_reg(RAX, 1); // mov $1, %eax
        self.xchg_rip("ferra_alloc_lock"); // xchg %eax, lock
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, done);
        self.local(spin);
        // Contended: mark "locked with waiter" (2) and wait
        // while the word stays 2. `%rdi` (the caller's size /
        // pointer) is saved across the wait. A wake that lands
        // before the wait is harmless: `FUTEX_WAIT` re-checks
        // the word first and returns at once when it is no
        // longer 2.
        self.mov_imm32_reg(RAX, 2); // mov $2, %eax
        self.xchg_rip("ferra_alloc_lock"); // xchg %eax, lock
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, done);
        self.push_reg(RDI); // save size/pointer
        self.lea_rip(RDI, "ferra_alloc_lock");
        self.mov_imm32_reg(RSI, 0); // FUTEX_WAIT
        self.mov_imm32_reg(RDX, 2); // expected value
        self.bytes(&[0x45, 0x31, 0xD2]); // xor %r10d, %r10d (no timeout)
        self.mov_imm32_reg(RAX, 202); // futex
        self.syscall();
        self.pop_reg(RDI);
        self.jmp_local(spin);
        self.local(done);
    }

    /// Release the allocator lock (see
    /// `emit_alloc_lock_acquire`). Preserves `%rax` (the
    /// return value) via push/pop; `%rdi` is dead on the
    /// release path. `done` is this site's local label.
    fn emit_alloc_lock_release(&mut self, done: &'static str) {
        if self.is_windows() {
            self.push_reg(RAX); // save return value
            self.lea_rip(RCX, "ferra_alloc_lock");
            self.win_prologue(0);
            self.win_call("ReleaseSRWLockExclusive");
            self.pop_reg(RAX);
            return;
        }
        if self.is_macos() || self.is_feros() {
            self.push_reg(RAX); // save return value
            self.bytes(&[0x31, 0xC0]); // xor %eax, %eax
            self.xchg_rip("ferra_alloc_lock"); // xchg %eax, lock
            self.pop_reg(RAX);
            return;
        }
        // Store 0; if the old value was 2, a waiter is
        // asleep (or about to sleep) — wake one.
        self.push_reg(RAX); // save return value
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax
        self.xchg_rip("ferra_alloc_lock"); // xchg %eax, lock
        self.imm8_reg(7, RAX, 2); // cmp $2, %rax
        self.jcc_local(CC_JNE, done);
        self.lea_rip(RDI, "ferra_alloc_lock");
        self.mov_imm32_reg(RSI, 1); // FUTEX_WAKE
        self.mov_imm32_reg(RDX, 1); // wake 1 waiter
        self.bytes(&[0x45, 0x31, 0xD2]); // xor %r10d, %r10d
        self.mov_imm32_reg(RAX, 202); // futex
        self.syscall();
        self.local(done);
        self.pop_reg(RAX);
    }

    // ---------- allocator v2 helpers (docs/design/ALLOC-V2.md) ----------

    /// `bt/bts/btr $imm8, %reg` (0F BA /ext ib): ext 4 = bt,
    /// 5 = bts, 6 = btr. Sets CF from the tested bit.
    fn bit_imm(&mut self, ext: u8, reg: u8, imm: u8) {
        self.b(rex(true, false, reg >= 8));
        self.bytes(&[0x0F, 0xBA]);
        self.b(modrm(3, ext, reg));
        self.b(imm);
    }

    /// `lea (%base,%index,scale), %dst` (scale 1 or 8).
    fn lea_index(&mut self, dst: u8, base: u8, index: u8, scale: u8) {
        let scale_bits = if scale == 8 { 3 } else { 0 };
        self.b(rex(true, dst >= 8, base >= 8) | if index >= 8 { 0x02 } else { 0 });
        self.b(0x8D);
        self.b(modrm(0, dst, 4));
        self.b((scale_bits << 6) | ((index & 7) << 3) | (base & 7));
    }

    /// `cmp $imm32, %reg` (81 /7 id).
    fn cmp_imm32_reg(&mut self, reg: u8, imm: u32) {
        self.b(rex(true, false, reg >= 8));
        self.b(0x81);
        self.b(modrm(3, 7, reg));
        self.u32(imm);
    }

    /// `incq/decq <data symbol>(%rip)` (FF /0, FF /1).
    fn mem_rip_incdec(&mut self, ext: u8, symbol: &str) {
        self.b(rex(true, false, false));
        self.b(0xFF);
        self.b(modrm(0, ext, 5));
        self.fixup(Target::Data(symbol.to_string()));
    }

    /// `add/sub %reg, <data symbol>(%rip)` (01 /r, 29 /r).
    fn alu_rip(&mut self, opcode: u8, reg: u8, symbol: &str) {
        self.b(rex(true, reg >= 8, false));
        self.b(opcode);
        self.b(modrm(0, reg, 5));
        self.fixup(Target::Data(symbol.to_string()));
    }

    /// Size class of a block total in `%rax` -> `%rcx`
    /// (docs/design/ALLOC-V2.md): exact classes `total / 8`
    /// up to 4096, then 4 subclasses per octave. Clobbers
    /// `%rax` and `%r10`. `p` is this site's label prefix.
    fn emit_alloc_class(&mut self, big: &'static str, done: &'static str) {
        self.cmp_imm32_reg(RAX, 4096);
        self.jcc_local(CC_JA, big);
        self.rr(&[0x89], RAX, RCX); // mov %rax, %rcx
        self.shift_imm8(5, RCX, 3); // shr $3, %rcx
        self.jmp_local(done);
        self.local(big);
        self.rr(&[0x0F, 0xBD], R10, RAX); // bsr %rax, %r10
        self.rr(&[0x89], R10, RCX); // mov %r10, %rcx
        self.imm8_reg(5, RCX, 2); // sub $2, %rcx
        self.shift_cl(5, RAX); // shr %cl, %rax
        self.imm8_reg(4, RAX, 3); // and $3, %rax
        self.mem_base(&[0x8D], RCX, R10, -12); // lea -12(%r10), %rcx
        self.shift_imm8(4, RCX, 2); // shl $2, %rcx
        self.rr(&[0x01], RAX, RCX); // add %rax, %rcx
        // add $513, %rcx
        self.bytes(&[0x48, 0x81, 0xC1]);
        self.u32(513);
        self.local(done);
    }

    /// Push a freed block onto its size-class free list:
    /// block base in `%r8`, unmarked total in `%rax`, header
    /// already marked by the caller. Clobbers rax/rcx/rdx/r10.
    fn emit_bucket_insert(&mut self, big: &'static str, done: &'static str) {
        self.emit_alloc_class(big, done);
        self.lea_rip(RDX, "ferra_buckets");
        self.lea_index(RDX, RDX, RCX, 8); // lea (%rdx,%rcx,8), %rdx
        self.mem_base(&[0x8B], RAX, RDX, 0); // mov (%rdx), %rax (old head)
        self.mem_base(&[0x89], RAX, R8, 8); // mov %rax, 8(%r8) (next)
        self.mem_base(&[0x89], R8, RDX, 0); // mov %r8, (%rdx) (head)
    }

    /// `mov (%base,%index,8), %reg` / `mov %reg, (%base,%index,8)`.
    fn mem_index(&mut self, opcode: u8, reg: u8, base: u8, index: u8) {
        self.b(rex(true, reg >= 8, base >= 8) | if index >= 8 { 0x02 } else { 0 });
        self.b(opcode);
        self.b(modrm(0, reg, 4));
        self.b((3 << 6) | ((index & 7) << 3) | (base & 7));
    }

    /// Quarantine ring enqueue + eviction
    /// (docs/design/ALLOC-V2.md): block base in `%rsi`,
    /// unmarked total in `%rax`. Marks the header (payload
    /// untouched — use-after-drop reads still observe it),
    /// evicts oldest blocks to the free lists while over the
    /// count/byte caps, then enqueues. The 2 MiB ring is
    /// lazily mmap'd on hosted targets and BSS-resident on
    /// freestanding. Clobbers rax/rcx/rdx/rsi/r8/r10 (and
    /// preserves rbx/r12/r13). Falls through when done.
    /// Label params: have_ring, enqueue, evcheck, evict,
    /// evdone, qdone, clsbig, clsdone.
    #[allow(clippy::too_many_arguments)]
    fn emit_quarantine(
        &mut self,
        have_ring: &'static str,
        enqueue: &'static str,
        evcheck: &'static str,
        evict: &'static str,
        evdone: &'static str,
        qdone: &'static str,
        clsbig: &'static str,
        clsdone: &'static str,
        byte_cap: u32,
    ) {
        self.rr(&[0x89], RAX, RCX); // mov %rax, %rcx
        self.bit_imm(5, RCX, 63); // bts $63, %rcx (free-mark)
        self.mem_base(&[0x89], RCX, RSI, 0); // mov %rcx, (%rsi)
        if !self.is_freestanding() {
            self.load_rip(RCX, "ferra_q_ring");
            self.rr(&[0x85], RCX, RCX);
            self.jcc_local(CC_JNE, have_ring);
            self.push_reg(RBX);
            self.push_reg(R12);
            self.push_reg(R13);
            self.rr(&[0x89], RSI, RBX); // save base
            self.rr(&[0x89], RAX, R12); // save total
            if self.is_windows() {
                self.bytes(&[0x31, 0xC9]); // xor %ecx, %ecx
                self.mov_imm32_reg(RDX, 2097152);
                self.mov_imm32_reg(R8, 0x3000);
                self.mov_imm32_reg(R9, 4);
                self.win_prologue(0);
                self.win_call("VirtualAlloc");
                self.rr(&[0x85], RAX, RAX);
                self.jcc_code(CC_JE, "ferra_panic_oom");
            } else if self.is_macos() {
                self.bytes(&[0x31, 0xFF]);
                self.mov_imm32_reg(RSI, 2097152);
                self.mov_imm32_reg(RDX, 3);
                self.mov_imm32_reg(RCX, 0x1002);
                self.mov_imm32_reg(R8, 0xFFFF_FFFF);
                self.bytes(&[0x45, 0x31, 0xC9]);
                self.mac_call("mmap");
                self.imm8_reg(7, RAX, 0xFF);
                self.jcc_code(CC_JE, "ferra_panic_oom");
            } else {
                self.mov_imm32_reg(RSI, 2097152);
                self.bytes(&[0x31, 0xFF]);
                self.bytes(&[0xB8, 0x09, 0x00, 0x00, 0x00]);
                self.bytes(&[0xBA, 0x03, 0x00, 0x00, 0x00]);
                self.bytes(&[0x41, 0xBA, 0x22, 0x00, 0x00, 0x00]);
                self.bytes(&[0x49, 0xC7, 0xC0, 0xFF, 0xFF, 0xFF, 0xFF]);
                self.bytes(&[0x45, 0x31, 0xC9]);
                self.syscall();
                self.rr(&[0x85], RAX, RAX);
                self.jcc_code(CC_JS, "ferra_panic_oom");
            }
            self.store_rip(RAX, "ferra_q_ring");
            self.rr(&[0x89], RBX, RSI); // restore base
            self.rr(&[0x89], R12, RAX); // restore total
            self.pop_reg(R13);
            self.pop_reg(R12);
            self.pop_reg(RBX);
            self.local(have_ring);
        }
        self.local(evcheck);
        self.load_rip(RCX, "ferra_q_count");
        self.cmp_imm32_reg(RCX, 262144);
        self.jcc_local(CC_JAE, evict);
        self.load_rip(RCX, "ferra_q_bytes");
        self.rr(&[0x01], RAX, RCX); // add %rax, %rcx (bytes + total)
        self.cmp_imm32_reg(RCX, byte_cap);
        self.jcc_local(CC_JBE, enqueue);
        self.load_rip(RCX, "ferra_q_count");
        self.rr(&[0x85], RCX, RCX);
        self.jcc_local(CC_JE, enqueue);
        self.local(evict);
        self.push_reg(RSI); // save new block base
        self.push_reg(RAX); // save new total
        self.load_rip(RDX, "ferra_q_ring");
        self.load_rip(RCX, "ferra_q_head");
        self.mem_index(0x8B, RSI, RDX, RCX); // mov (%rdx,%rcx,8), %rsi (evicted)
        self.reg_op(&[0xFF], 0, RCX); // inc %rcx
        self.cmp_imm32_reg(RCX, 262144);
        self.jcc_local(CC_JB, evdone);
        self.mov_imm32_reg(RCX, 0);
        self.local(evdone);
        self.store_rip(RCX, "ferra_q_head");
        self.mem_rip_incdec(1, "ferra_q_count"); // decq
        self.mem_base(&[0x8B], RAX, RSI, 0); // evicted total (marked)
        self.bit_imm(6, RAX, 63);
        self.alu_rip(0x29, RAX, "ferra_q_bytes"); // sub %rax, q_bytes
        self.rr(&[0x89], RSI, R8); // block for insert
        self.emit_bucket_insert(clsbig, clsdone);
        self.pop_reg(RAX);
        self.pop_reg(RSI);
        self.jmp_local(evcheck);
        self.local(enqueue);
        self.load_rip(RDX, "ferra_q_ring");
        self.load_rip(RCX, "ferra_q_tail");
        self.mem_index(0x89, RSI, RDX, RCX); // mov %rsi, (%rdx,%rcx,8)
        self.reg_op(&[0xFF], 0, RCX); // inc %rcx
        self.cmp_imm32_reg(RCX, 262144);
        self.jcc_local(CC_JB, qdone);
        self.mov_imm32_reg(RCX, 0);
        self.local(qdone);
        self.store_rip(RCX, "ferra_q_tail");
        self.mem_rip_incdec(0, "ferra_q_count"); // incq
        self.alu_rip(0x01, RAX, "ferra_q_bytes"); // add %rax, q_bytes
    }

    /// `ferra_alloc(size in %rdi) -> %rax`: allocator v2
    /// (docs/design/ALLOC-V2.md). Small blocks (total <= 4096)
    /// come from exact size-class free lists or a 256 KiB bump
    /// chunk; larger requests take a page-rounded mmap region.
    /// Header (block total, bit 63 = freed mark) at `[ptr-8]`.
    /// Never returns null. Thread-safe under the allocator
    /// lock. Mirrors `runtime_alloc` in `codegen_runtime.fer`.
    fn emit_alloc(&mut self) {
        self.sym("ferra_alloc");
        self.emit_alloc_lock_acquire("al_spin", "al_done");
        self.push_reg(RBX);
        self.push_reg(R12);
        self.push_reg(R13);
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax
        self.imm8_reg(0, RAX, 15); // add $15, %rax
        self.imm8_reg(4, RAX, 0xF8); // and $-8, %rax (total)
        self.imm8_reg(7, RAX, 16); // cmp $16, %rax
        self.jcc_local(CC_JAE, "al_sz");
        self.mov_imm32_reg(RAX, 16);
        self.local("al_sz");
        self.rr(&[0x89], RAX, RBX); // mov %rax, %rbx (total needed)
        self.cmp_imm32_reg(RAX, 4096);
        self.jcc_local(CC_JA, "alloc_mmap");
        self.emit_alloc_class("al_clsbig", "al_clsdone");
        self.rr(&[0x89], RCX, R12); // mov %rcx, %r12 (class)
        self.local("al_class");
        self.cmp_imm32_reg(R12, 513);
        self.jcc_local(CC_JAE, "al_bump");
        self.lea_rip(RDX, "ferra_buckets");
        self.lea_index(RDX, RDX, R12, 8); // &bucket head
        self.mem_base(&[0x8B], RSI, RDX, 0); // mov (%rdx), %rsi (node)
        self.mov_imm32_reg(R9, 64); // scan cap per class
        self.local("al_scan");
        self.rr(&[0x85], RSI, RSI);
        self.jcc_local(CC_JE, "al_next");
        self.mem_base(&[0x8B], RAX, RSI, 0); // mov (%rsi), %rax
        self.bit_imm(6, RAX, 63); // btr $63, %rax
        self.rr(&[0x39], RBX, RAX); // cmp %rbx, %rax
        self.jcc_local(CC_JAE, "al_found");
        self.reg_op(&[0xFF], 1, R9); // dec %r9
        self.jcc_local(CC_JE, "al_next");
        self.mem_base(&[0x8D], RDX, RSI, 8); // lea 8(%rsi), %rdx (prev link)
        self.mem_base(&[0x8B], RSI, RDX, 0); // mov (%rdx), %rsi
        self.jmp_local("al_scan");
        self.local("al_next");
        self.reg_op(&[0xFF], 0, R12); // inc %r12
        self.jmp_local("al_class");
        self.local("al_found");
        self.mem_base(&[0x8B], RCX, RSI, 8); // mov 8(%rsi), %rcx (next)
        self.mem_base(&[0x89], RCX, RDX, 0); // mov %rcx, (%rdx) (unlink)
        self.mem_base(&[0x8B], RAX, RSI, 0);
        self.bit_imm(6, RAX, 63);
        self.rr(&[0x89], RAX, R13); // mov %rax, %r13
        self.rr(&[0x29], RBX, R13); // sub %rbx, %r13 (remainder)
        self.imm8_reg(7, R13, 32); // cmp $32, %r13
        self.jcc_local(CC_JB, "al_whole");
        self.mem_base(&[0x89], RBX, RSI, 0); // mov %rbx, (%rsi) (header)
        self.lea_index(RDI, RSI, RBX, 1); // lea (%rsi,%rbx), %rdi (remainder)
        self.rr(&[0x89], R13, RAX); // mov %r13, %rax
        self.rr(&[0x89], RAX, RCX);
        self.bit_imm(5, RCX, 63);
        self.mem_base(&[0x89], RCX, RDI, 0); // marked remainder header
        self.rr(&[0x89], RDI, R8); // block for insert
        self.emit_bucket_insert("al_sclsbig", "al_sclsdone");
        self.mem_base(&[0x8D], RAX, RSI, 8); // lea 8(%rsi), %rax
        self.jmp_local("al_ret");
        self.local("al_whole");
        self.rr(&[0x89], R13, RAX);
        self.rr(&[0x01], RBX, RAX); // add %rbx, %rax (original total)
        self.mem_base(&[0x89], RAX, RSI, 0);
        self.mem_base(&[0x8D], RAX, RSI, 8);
        self.jmp_local("al_ret");
        self.local("al_bump");
        self.load_rip(RCX, "ferra_arena_cur");
        self.rr(&[0x89], RCX, RSI); // mov %rcx, %rsi (block base)
        self.rr(&[0x01], RBX, RCX); // add %rbx, %rcx (new cur)
        self.load_rip(R8, "ferra_arena_end");
        self.rr(&[0x39], R8, RCX); // cmp %r8, %rcx
        self.jcc_local(CC_JA, "arena_refill");
        self.mem_base(&[0x89], RBX, RSI, 0);
        self.store_rip(RCX, "ferra_arena_cur");
        self.mem_base(&[0x8D], RAX, RSI, 8);
        self.jmp_local("al_ret");
        // Refill: recycle the chunk tail (>= 32 bytes) onto its
        // free list, then map a fresh 256 KiB chunk.
        self.local("arena_refill");
        self.load_rip(RSI, "ferra_arena_cur");
        self.rr(&[0x85], RSI, RSI);
        self.jcc_local(CC_JE, "arena_map");
        self.load_rip(RAX, "ferra_arena_end");
        self.rr(&[0x29], RSI, RAX); // sub %rsi, %rax (tail size)
        self.imm8_reg(7, RAX, 32);
        self.jcc_local(CC_JB, "arena_map");
        self.rr(&[0x89], RAX, RCX);
        self.bit_imm(5, RCX, 63);
        self.mem_base(&[0x89], RCX, RSI, 0); // marked tail header
        self.rr(&[0x89], RSI, R8);
        self.emit_bucket_insert("al_tclsbig", "al_tclsdone");
        self.local("arena_map");
        if self.is_windows() {
            self.bytes(&[0x31, 0xC9]); // xor %ecx, %ecx (lpAddress = NULL)
            self.mov_imm32_reg(RDX, 262144); // dwSize
            self.mov_imm32_reg(R8, 0x3000); // MEM_COMMIT|MEM_RESERVE
            self.mov_imm32_reg(R9, 4); // PAGE_READWRITE
            self.win_prologue(0);
            self.win_call("VirtualAlloc");
            self.rr(&[0x85], RAX, RAX);
            self.jcc_code(CC_JE, "ferra_panic_oom");
        } else if self.is_macos() {
            self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (addr = NULL)
            self.mov_imm32_reg(RSI, 262144); // length
            self.mov_imm32_reg(RDX, 3); // PROT_READ|PROT_WRITE
            self.mov_imm32_reg(RCX, 0x1002); // MAP_PRIVATE|MAP_ANON
            self.mov_imm32_reg(R8, 0xFFFF_FFFF); // fd = -1
            self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d (offset = 0)
            self.mac_call("mmap");
            self.imm8_reg(7, RAX, 0xFF); // cmp $-1, %rax
            self.jcc_code(CC_JE, "ferra_panic_oom"); // MAP_FAILED
        } else {
            self.mov_imm32_reg(RSI, 262144); // length
            self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (addr = 0)
            self.bytes(&[0xB8, 0x09, 0x00, 0x00, 0x00]); // mov $9, %eax (mmap)
            self.bytes(&[0xBA, 0x03, 0x00, 0x00, 0x00]); // mov $3, %edx
            self.bytes(&[0x41, 0xBA, 0x22, 0x00, 0x00, 0x00]); // mov $0x22, %r10d
            self.bytes(&[0x49, 0xC7, 0xC0, 0xFF, 0xFF, 0xFF, 0xFF]); // mov $-1, %r8
            self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d
            self.syscall();
            self.rr(&[0x85], RAX, RAX);
            self.jcc_code(CC_JS, "ferra_panic_oom");
        }
        self.store_rip(RAX, "ferra_arena_cur");
        self.mem_base(&[0x8D], RCX, RAX, 262144); // lea 262144(%rax), %rcx
        self.store_rip(RCX, "ferra_arena_end");
        self.jmp_local("al_bump");
        // Large: page-rounded mmap region, header = mapped size.
        self.local("alloc_mmap");
        self.rr(&[0x89], RBX, RAX); // mov %rbx, %rax (total)
        self.bytes(&[0x48, 0x05, 0xFF, 0x0F, 0x00, 0x00]); // add $4095, %rax
        self.bytes(&[0x48, 0x25, 0x00, 0xF0, 0xFF, 0xFF]); // and $-4096, %rax
        self.rr(&[0x89], RAX, R13); // mov %rax, %r13 (mapped size)
        if self.is_windows() {
            self.rr(&[0x89], RAX, RDX); // mov %rax, %rdx (dwSize)
            self.bytes(&[0x31, 0xC9]); // xor %ecx, %ecx
            self.mov_imm32_reg(R8, 0x3000);
            self.mov_imm32_reg(R9, 4);
            self.win_prologue(0);
            self.win_call("VirtualAlloc");
            self.rr(&[0x85], RAX, RAX);
            self.jcc_code(CC_JE, "ferra_panic_oom");
        } else if self.is_macos() {
            self.rr(&[0x89], RAX, RSI); // length
            self.bytes(&[0x31, 0xFF]);
            self.mov_imm32_reg(RDX, 3);
            self.mov_imm32_reg(RCX, 0x1002);
            self.mov_imm32_reg(R8, 0xFFFF_FFFF);
            self.bytes(&[0x45, 0x31, 0xC9]);
            self.mac_call("mmap");
            self.imm8_reg(7, RAX, 0xFF);
            self.jcc_code(CC_JE, "ferra_panic_oom");
        } else {
            self.rr(&[0x89], RAX, RSI); // length
            self.bytes(&[0x31, 0xFF]);
            self.bytes(&[0xB8, 0x09, 0x00, 0x00, 0x00]);
            self.bytes(&[0xBA, 0x03, 0x00, 0x00, 0x00]);
            self.bytes(&[0x41, 0xBA, 0x22, 0x00, 0x00, 0x00]);
            self.bytes(&[0x49, 0xC7, 0xC0, 0xFF, 0xFF, 0xFF, 0xFF]);
            self.bytes(&[0x45, 0x31, 0xC9]);
            self.syscall();
            self.rr(&[0x85], RAX, RAX);
            self.jcc_code(CC_JS, "ferra_panic_oom");
        }
        self.mem_base(&[0x89], R13, RAX, 0); // mov %r13, (%rax) (mapped size)
        self.imm8_reg(0, RAX, 8); // add $8, %rax
        self.local("al_ret");
        self.pop_reg(R13);
        self.pop_reg(R12);
        self.pop_reg(RBX);
        self.emit_alloc_lock_release("al_rel_done");
        self.ret();
    }

    /// `ferra_free(ptr in %rdi)`: allocator v2. Null, bogus
    /// (< 16) and double frees are no-ops. Small blocks enter
    /// the quarantine FIFO; large regions are munmapped.
    /// Runs under the allocator lock. Mirrors `runtime_free`
    /// in `codegen_runtime.fer`.
    fn emit_free(&mut self) {
        self.sym("ferra_free");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JE, "free_null");
        self.mem_base(&[0x8B], RAX, RDI, -8); // mov -8(%rdi), %rax (total)
        self.bit_imm(4, RAX, 63); // bt $63, %rax (freed mark)
        self.jcc_local(CC_JB, "free_null"); // CF set: double free
        self.imm8_reg(7, RAX, 16); // cmp $16, %rax
        self.jcc_local(CC_JB, "free_null");
        self.emit_alloc_lock_acquire("fl_spin", "fl_done");
        self.mem_base(&[0x8D], RSI, RDI, -8); // lea -8(%rdi), %rsi (base)
        self.mem_base(&[0x8B], RAX, RSI, 0); // mov (%rsi), %rax (total)
        self.bit_imm(4, RAX, 63);
        self.jcc_local(CC_JB, "free_unlock"); // double free
        self.cmp_imm32_reg(RAX, 4096);
        self.jcc_local(CC_JA, "free_munmap");
        let byte_cap = if self.is_feros() { 8388608 } else { 25165824 };
        self.emit_quarantine(
            "f_qempty", "f_qtail", "f_evcheck", "f_evict", "f_evtail",
            "f_qdone", "f_clsbig", "f_clsdone", byte_cap,
        );
        self.jmp_local("free_unlock");
        self.local("free_munmap");
        if self.is_windows() {
            self.mem_base(&[0x8D], RCX, RDI, -8); // lea -8(%rdi), %rcx (base)
            self.bytes(&[0x31, 0xD2]); // xor %edx, %edx (dwSize = 0)
            self.mov_imm32_reg(R8, 0x8000); // MEM_RELEASE
            self.win_prologue(0);
            self.win_call("VirtualFree");
        } else if self.is_macos() {
            self.mem_base(&[0x8B], RSI, RDI, -8); // size
            self.mem_base(&[0x8D], RDI, RDI, -8); // base
            self.push_reg(RAX); // align for call
            self.mac_call("munmap");
            self.pop_reg(RAX);
        } else {
            self.mem_base(&[0x8B], RSI, RDI, -8); // size
            self.mem_base(&[0x8D], RDI, RDI, -8); // base
            self.bytes(&[0xB8, 0x0B, 0x00, 0x00, 0x00]); // mov $11, %eax (munmap)
            self.syscall();
        }
        self.local("free_unlock");
        self.emit_alloc_lock_release("fl_rel_done");
        self.ret();
        self.local("free_null");
        self.ret();
    }

    /// `ferra_realloc(ptr in %rdi, size in %rsi) -> %rax`:
    /// in place when the new size fits the old block, else
    /// allocate-copy-free. Null behaves like `ferra_alloc`.
    fn emit_realloc(&mut self) {
        self.sym("ferra_realloc");
        self.rr(&[0x85], RDI, RDI);
        self.jcc_local(CC_JNE, "re_grow");
        self.rr(&[0x89], RSI, RDI); // mov %rsi, %rdi
        self.jmp_code("ferra_alloc"); // tail call
        self.local("re_grow");
        self.mem_base(&[0x8B], RCX, RDI, -8); // old total
        self.bit_imm(6, RCX, 63); // btr $63, %rcx
        self.imm8_reg(5, RCX, 8); // sub $8, %rcx (old usable)
        self.rr(&[0x39], RSI, RCX); // cmp %rsi, %rcx
        self.jcc_local(CC_JB, "re_alloc"); // old usable < new size
        self.rr(&[0x89], RDI, RAX); // fits: keep block in place
        self.ret();
        self.local("re_alloc");
        self.push_reg(RDI); // save old ptr
        self.push_reg(RSI); // save new size
        self.rr(&[0x89], RSI, RDI);
        self.call_sym("ferra_alloc");
        self.rr(&[0x89], RAX, R8); // mov %rax, %r8 (new ptr)
        self.pop_reg(RSI); // new size
        self.pop_reg(R9); // old ptr
        self.mem_base(&[0x8B], RCX, R9, -8); // old total
        self.bit_imm(6, RCX, 63);
        self.imm8_reg(5, RCX, 8); // old usable
        self.rr(&[0x39], RSI, RCX); // cmp %rsi, %rcx
        self.jcc_local(CC_JBE, "re_copy");
        self.rr(&[0x89], RSI, RCX); // copy new size
        self.local("re_copy");
        self.rr(&[0x89], R9, RSI); // src
        self.rr(&[0x89], R8, RDI); // dst
        self.bytes(&[0xF3, 0xA4]); // rep movsb
        self.rr(&[0x89], R9, RDI);
        self.push_reg(R8); // save new ptr (free clobbers r8)
        self.call_sym("ferra_free");
        self.pop_reg(RAX);
        self.ret();
    }

    /// `ferra_write_fd(fd in %rdi, buf in %rsi, len in %rdx)`:
    /// write `len` bytes to fd 1 (stdout) or 2 (stderr). The return
    /// value is ignored (fire-and-forget, like `println!`).
    /// Linux: the `write` syscall. Windows: `GetStdHandle` +
    /// `WriteFile` (fd 1 -> STD_OUTPUT_HANDLE, fd 2 ->
    /// STD_ERROR_HANDLE); a scratch dword on the stack receives
    /// the byte count. Used by the three `ferra_write_*` helpers,
    /// `emit_panic`, and the inline `PrintLit` / `PrintNewline`.
    fn emit_write_fd(&mut self) {
        self.sym("ferra_write_fd");
        if self.is_windows() {
            // Save buf/len across the GetStdHandle call (a Win64
            // call clobbers the caller-saved registers).
            self.push_reg(RSI); // buf
            self.push_reg(RDX); // len
            // nStdHandle = -10 - fd: fd 1 -> -11, fd 2 -> -12.
            self.mov_imm32_reg(RAX, 0xFFFF_FFF6); // mov $-10, %rax
            self.rr(&[0x2B], RAX, RDI); // sub %rdi, %rax
            self.rr(&[0x89], RAX, RCX); // mov %rax, %rcx
            self.win_prologue(0);
            self.win_call("GetStdHandle"); // rax = handle
            self.rr(&[0x89], RAX, RCX); // mov %rax, %rcx (hFile)
            self.pop_reg(R8); // len
            self.pop_reg(RDX); // buf
            self.win_prologue(1); // 1 stack arg: lpOverlapped
            // `lpNumberOfBytesWritten` points at the guard slot
            // [rsp+40]; lpOverlapped (NULL) goes at [rsp+32].
            self.bytes(&[0x4C, 0x8D, 0x4C, 0x24, 0x28]); // lea 40(%rsp), %r9
            self.mov_imm32_rsp(32, 0); // lpOverlapped = NULL
            self.win_call("WriteFile");
            self.ret();
        } else if self.is_macos() {
            // macOS: `_write(fd, buf, len)` — the System V args
            // are already in place (rdi=fd, rsi=buf, rdx=len);
            // only the stack needs aligning (rsp%16==8 at entry).
            self.push_reg(RAX);
            self.mac_call("write");
            self.pop_reg(RAX);
            self.ret();
        } else {
            self.mov_imm32_reg(RAX, 1); // write
            self.syscall();
            self.ret();
        }
    }

    /// v4.11 Windows only: `ferra_win_fd_handle(fd in %rdi) ->
    /// %rax (HANDLE)`. The `std::io` fd model on Windows: fds
    /// 0/1/2 are the standard handles (`GetStdHandle(-10-fd)`,
    /// as in `ferra_write_fd`); any other fd value IS a Win32
    /// HANDLE truncated to 32 bits (`ferra_io_open` returns
    /// one; HANDLEs are significant only in their low 32 bits
    /// and kernel handles are multiples of 4, so they never
    /// collide with 0/1/2). The fd arrives sign-extended from
    /// `i32`; the low 32 bits are zero-extended back. A bogus
    /// fd yields a bogus handle and the caller's
    /// `ReadFile`/`WriteFile`/`CloseHandle` fails, which is
    /// exactly the `Err` the fd APIs promise.
    fn emit_win_fd_handle(&mut self) {
        self.sym("ferra_win_fd_handle");
        self.imm8_reg(7, RDI, 2); // cmp $2, %rdi
        self.jcc_local(CC_JA, "wfdl_handle"); // unsigned > 2
        self.mov_imm32_reg(RAX, 0xFFFF_FFF6); // mov $-10, %rax
        self.rr(&[0x2B], RAX, RDI); // sub %rdi, %rax (-10-fd)
        self.rr(&[0x89], RAX, RCX); // mov %rax, %rcx
        self.win_prologue(0);
        self.win_call("GetStdHandle"); // rax = handle
        self.ret();
        self.local("wfdl_handle");
        self.bytes(&[0x89, 0xF8]); // mov %edi, %eax (zero-extend)
        self.ret();
    }

    /// v4.11 Windows only: `ferra_win_read(handle in %rdi, buf
    /// in %rsi, len in %rdx) -> %rax`: one `ReadFile`, returning
    /// the byte count (0 at EOF) or -1 on failure — the Linux
    /// `read` contract the `std::io` helpers are written
    /// against. EOF needs translation: a synchronous file read
    /// at EOF succeeds with 0 bytes, but a pipe whose write end
    /// closed (stdin redirected from a pipe) FAILS with
    /// ERROR_BROKEN_PIPE (109), and some devices fail with
    /// ERROR_HANDLE_EOF (38); both are EOF here, not errors,
    /// or `read_all` / `read_line` could never see the end of
    /// piped stdin. Frame: -8 byte count (a DWORD).
    fn emit_win_read(&mut self) {
        self.sym("ferra_win_read");
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 32); // sub $32, %rsp
        self.rr(&[0x89], RDX, R8); // mov %rdx, %r8 (nNumberOfBytesToRead)
        self.rr(&[0x89], RSI, RDX); // mov %rsi, %rdx (lpBuffer)
        self.rr(&[0x89], RDI, RCX); // mov %rdi, %rcx (hFile)
        self.mem_rbp(&[0x8D], R9, -8); // lea -8(%rbp), %r9 (&count)
        self.win_prologue(1); // 1 stack arg: lpOverlapped
        self.mov_imm32_rsp(32, 0); // lpOverlapped = NULL
        self.win_call("ReadFile");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (BOOL)
        self.jcc_local(CC_JNE, "wrd_ok");
        self.win_prologue(0);
        self.win_call("GetLastError"); // eax = error code
        self.bytes(&[0x3D]); // cmp $109, %eax (ERROR_BROKEN_PIPE)
        self.u32(109);
        self.jcc_local(CC_JE, "wrd_eof");
        self.bytes(&[0x3D]); // cmp $38, %eax (ERROR_HANDLE_EOF)
        self.u32(38);
        self.jcc_local(CC_JE, "wrd_eof");
        self.mov_imm32_reg(RAX, 0xFFFF_FFFF); // mov $-1, %rax
        self.b(0xC9); // leave
        self.ret();
        self.local("wrd_eof");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (0 bytes: EOF)
        self.b(0xC9); // leave
        self.ret();
        self.local("wrd_ok");
        self.mem_rbp(&[0x8B], RAX, -8); // bytes read (a DWORD)
        self.zext_eax();
        self.b(0xC9); // leave
        self.ret();
    }

    /// `ferra_exit(code in %rdi)`: end the whole process with the
    /// given exit code. Never returns. Linux: `exit_group`
    /// (ends all threads, like `main` returning). Windows:
    /// `ExitProcess` (same policy). The `ud2` guards a
    /// fall-through if the OS call ever did return (it cannot).
    fn emit_exit(&mut self) {
        self.sym("ferra_exit");
        if self.is_windows() {
            self.rr(&[0x89], RDI, RCX); // mov %rdi, %rcx (uExitCode)
            self.win_prologue(0);
            self.win_call("ExitProcess");
        } else if self.is_macos() {
            // macOS: `_exit(code)` — rdi already holds the code;
            // `push %rax` aligns the stack (rsp%16==8 at entry).
            // Never returns, so there is no pop.
            self.push_reg(RAX);
            self.mac_call("exit");
        } else {
            self.mov_imm32_reg(RAX, 231); // exit_group
            self.syscall();
        }
        self.bytes(&[0x0F, 0x0B]); // ud2 (unreachable)
    }

    /// `ferra_futex_wait(box in %rdi, offset in %rsi, expected
    /// in %rdx)`: block while the word at `box + offset` still
    /// equals `expected`. Linux: `futex` FUTEX_WAIT (returns
    /// EAGAIN at once when the value already changed). Windows:
    /// `SleepConditionVariableSRW` on the CONDITION_VARIABLE at
    /// `box + offset`, with the box's SRWLOCK (offset 0) — the
    /// `expected` value is ignored (the caller loops and
    /// re-checks under the lock, so a spurious return is safe).
    /// `WaitOnAddress` was the first Windows choice, but Wine
    /// 9.0 does not implement it (nor `WakeByAddress*`), while
    /// condition variables work on real Windows and under Wine.
    /// macOS: `_pthread_cond_wait` on the `pthread_cond_t` whose
    /// pointer is at `box + offset`, with the `pthread_mutex_t`
    /// whose pointer is at `box + 0` — the lock is held on entry
    /// (the channel waits call this with the box lock held);
    /// `pthread_cond_wait` releases it atomically and
    /// re-acquires it on wake. `expected` is ignored, as on
    /// Windows. The return value is ignored.
    fn emit_futex_wait(&mut self) {
        self.sym("ferra_futex_wait");
        if self.is_windows() {
            // SleepConditionVariableSRW(ConditionVariable in rcx,
            // SRWLock in rdx, dwMilliseconds in r8, Flags in r9).
            // The CV is at box + offset; the lock is the box
            // itself (offset 0). The sleep atomically releases
            // the lock and re-acquires it on wake.
            self.lea_base_index(RCX, RDI, RSI); // cond = box + off
            self.rr(&[0x89], RDI, RDX); // mov %rdi, %rdx (lock = box)
            self.mov_imm32_reg(R8, 0xFFFF_FFFF); // dwMilliseconds = INFINITE
            self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d (Flags = 0)
            self.win_prologue(0);
            self.win_call("SleepConditionVariableSRW");
            self.ret();
        } else if self.is_macos() {
            self.rr(&[0x89], RDI, RCX); // mov %rdi, %rcx (box)
            self.lea_base_index(RDI, RCX, RSI); // cond = box + off
            self.mem_base(&[0x8B], RSI, RCX, 0); // mutex ptr = (%rcx)
            self.push_reg(RAX); // align: rsp%16==8 at entry
            self.mac_call("pthread_cond_wait");
            self.pop_reg(RAX);
            self.ret();
        } else {
            self.lea_base_index(RDI, RDI, RSI); // uaddr = box + off
            self.mov_imm32_reg(RAX, 202); // futex
            self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (FUTEX_WAIT = 0)
            // %rdx already holds the expected value.
            self.bytes(&[0x45, 0x31, 0xD2]); // xor %r10d, %r10d (timeout = NULL)
            self.syscall();
            self.ret();
        }
    }

    /// `ferra_futex_wake(box in %rdi, offset in %rsi, count in
    /// %rdx)`: wake `count` waiters on the word at `box +
    /// offset`. Linux: `futex` FUTEX_WAKE. Windows:
    /// `WakeConditionVariable` when count == 1,
    /// `WakeAllConditionVariable` otherwise (the only other value
    /// used is INT_MAX, on receiver drop — see docs/design/V1.3.md §5.2).
    /// macOS: `_pthread_cond_signal` when count == 1,
    /// `_pthread_cond_broadcast` otherwise.
    fn emit_futex_wake(&mut self) {
        self.sym("ferra_futex_wake");
        if self.is_windows() {
            self.lea_base_index(RCX, RDI, RSI); // cond = box + off
            self.rr(&[0x85], RDX, RDX); // test %rdx, %rdx
            self.jcc_local(CC_JE, "fw_done"); // count 0: nothing (defensive)
            self.mov_imm32_reg(RAX, 1);
            self.rr(&[0x39], RAX, RDX); // cmp %rax, %rdx
            self.jcc_local(CC_JE, "fw_one");
            self.win_prologue(0);
            self.win_call("WakeAllConditionVariable");
            self.ret();
            self.local("fw_one");
            self.win_prologue(0);
            self.win_call("WakeConditionVariable");
            self.ret();
            self.local("fw_done");
            self.ret();
        } else if self.is_macos() {
            self.lea_base_index(RDI, RDI, RSI); // cond = box + off
            self.rr(&[0x85], RDX, RDX); // test %rdx, %rdx
            self.jcc_local(CC_JE, "fw_done"); // count 0: nothing (defensive)
            self.mov_imm32_reg(RAX, 1);
            self.rr(&[0x39], RAX, RDX); // cmp %rax, %rdx
            self.jcc_local(CC_JE, "fw_one");
            // rsp%16==8 at entry, so `push %rax` aligns the call.
            self.push_reg(RAX);
            self.mac_call("pthread_cond_broadcast");
            self.pop_reg(RAX);
            self.ret();
            self.local("fw_one");
            self.push_reg(RAX);
            self.mac_call("pthread_cond_signal");
            self.pop_reg(RAX);
            self.ret();
            self.local("fw_done");
            self.ret();
        } else {
            self.lea_base_index(RDI, RDI, RSI); // uaddr = box + off
            self.mov_imm32_reg(RAX, 202); // futex
            self.mov_imm32_reg(RSI, 1); // FUTEX_WAKE
            // %rdx already holds the count.
            self.bytes(&[0x45, 0x31, 0xD2]); // xor %r10d, %r10d
            self.syscall();
            self.ret();
        }
    }

    /// Windows only: `ferra_init_args()`: build argc/argv for
    /// `std::env::args()` from the Windows command line.
    /// `GetCommandLineW` + `CommandLineToArgvW` parse per MSVC
    /// rules (quotes, backslashes); each argument is converted
    /// UTF-16 -> UTF-8 with `WideCharToMultiByte(CP_UTF8)` into a
    /// fresh `ferra_alloc` buffer (a NUL-terminated C string, as
    /// `ferra_args` expects), and the argv pointer array is one
    /// more `ferra_alloc`. The `CommandLineToArgvW` array is freed
    /// with `LocalFree`. Frame slots (from %rbp): -8 argc, -16
    /// argvW, -24 argv, -32 i, -40 argW, -48 buf, -56 size.
    /// Allocation failure panics OOM (see docs/design/WINDOWS-MACOS.md §9 Q6).
    ///
    /// macOS: a no-op — the LC_MAIN entry shim (`ferra_macos_entry`)
    /// already stored argc (rdi) and argv (rsi) into `ferra_argc` /
    /// `ferra_argv` (see docs/design/WINDOWS-MACOS.md §4.6), so there is
    /// nothing to build.
    fn emit_init_args(&mut self) {
        self.sym("ferra_init_args");
        if self.is_macos() {
            self.ret();
            return;
        }
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 64); // sub $64, %rsp
        self.win_prologue(0);
        self.win_call("GetCommandLineW"); // rax = cmdline (LPWSTR)
        self.rr(&[0x89], RAX, RCX); // mov %rax, %rcx
        self.mem_rbp(&[0x8D], RDX, -8); // lea -8(%rbp), %rdx (&argc)
        self.win_prologue(0);
        self.win_call("CommandLineToArgvW"); // rax = argvW (LPWSTR*)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -16); // argvW
        // argv array: ferra_alloc((argc + 1) * 8).
        self.mem_rbp(&[0x8B], RAX, -8); // argc
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (argc + 1)
        self.shift_imm8(4, RAX, 3); // shl $3 (bytes)
        self.rr(&[0x89], RAX, RDI);
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -24); // argv
        self.mem_rbp(&[0xC7], 0, -32);
        self.u32(0); // movq $0, -32(%rbp) (i = 0)
        self.local("ia_loop");
        self.mem_rbp(&[0x8B], RAX, -32); // i
        self.mem_rbp(&[0x3B], RAX, -8); // cmp -8(%rbp), %rax (argc)
        self.jcc_local(CC_JAE, "ia_done"); // i >= argc: done
        // argW = argvW[i].
        self.mem_rbp(&[0x8B], RAX, -16); // argvW
        self.mem_rbp(&[0x8B], RCX, -32); // i
        self.shift_imm8(4, RCX, 3); // i * 8
        self.rr(&[0x01], RCX, RAX); // argvW + i*8
        self.mem_base(&[0x8B], RAX, RAX, 0); // mov (%rax), %rax (argW)
        self.mem_rbp(&[0x89], RAX, -40); // argW
        // size = WideCharToMultiByte(CP_UTF8, 0, argW, -1, NULL, 0,
        // NULL, NULL) — the size query (includes the NUL).
        self.mov_imm32_reg(RCX, 65001); // CP_UTF8
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx (dwFlags = 0)
        self.rr(&[0x89], RAX, R8); // mov %rax, %r8 (argW)
        self.mov_imm32_reg(R9, 0xFFFF_FFFF); // cchWideChar = -1
        self.win_prologue(4); // 4 stack args
        self.mov_imm32_rsp(32, 0); // lpMultiByteStr = NULL
        self.mov_imm32_rsp(40, 0); // cbMultiByte = 0
        self.mov_imm32_rsp(48, 0); // lpDefaultChar = NULL
        self.mov_imm32_rsp(56, 0); // lpUsedDefaultChar = NULL
        self.win_call("WideCharToMultiByte"); // rax = size incl. NUL
        self.mem_rbp(&[0x89], RAX, -56); // size
        // buf = ferra_alloc(size).
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -48); // buf
        // WideCharToMultiByte(CP_UTF8, 0, argW, -1, buf, size, NULL, NULL).
        // NOTE: buf and size are loaded into %r10/%r12 BEFORE
        // `win_prologue`: the prologue re-points %rbp, so a
        // frame-relative load after it would read the wrong slot
        // (this was the empty-args bug: garbage buf=0/size=-1
        // reached the API, it failed, and every arg came out "").
        self.mem_rbp(&[0x8B], R10, -48); // buf
        self.mem_rbp(&[0x8B], R12, -56); // size
        self.mov_imm32_reg(RCX, 65001); // CP_UTF8
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx (dwFlags = 0)
        self.mem_rbp(&[0x8B], R8, -40); // argW
        self.mov_imm32_reg(R9, 0xFFFF_FFFF); // cchWideChar = -1
        self.win_prologue(4);
        self.mov_reg_rsp(R10, 32); // lpMultiByteStr = buf
        self.mov_reg_rsp(R12, 40); // cbMultiByte = size
        self.mov_imm32_rsp(48, 0); // lpDefaultChar = NULL
        self.mov_imm32_rsp(56, 0); // lpUsedDefaultChar = NULL
        self.win_call("WideCharToMultiByte");
        // argv[i] = buf.
        self.mem_rbp(&[0x8B], RAX, -24); // argv
        self.mem_rbp(&[0x8B], RCX, -32); // i
        self.shift_imm8(4, RCX, 3); // i * 8
        self.rr(&[0x01], RCX, RAX); // argv + i*8
        self.mem_rbp(&[0x8B], RDX, -48); // buf
        self.mem_base(&[0x89], RDX, RAX, 0); // mov %rdx, (%rax)
        // i++.
        self.mem_rbp(&[0x8B], RAX, -32);
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_rbp(&[0x89], RAX, -32);
        self.jmp_local("ia_loop");
        self.local("ia_done");
        // argv[argc] = NULL (defensive: `ferra_args` uses argc,
        // but a NULL terminator is the C convention).
        self.mem_rbp(&[0x8B], RAX, -24); // argv
        self.mem_rbp(&[0x8B], RCX, -8); // argc
        self.shift_imm8(4, RCX, 3); // argc * 8
        self.rr(&[0x01], RCX, RAX); // argv + argc*8
        self.mem_base(&[0xC7], 0, RAX, 0); // movq $0, (%rax)
        self.u32(0);
        // Store argc/argv for `ferra_args`.
        self.mem_rbp(&[0x8B], RAX, -8); // argc
        self.store_rip(RAX, "ferra_argc");
        self.mem_rbp(&[0x8B], RAX, -24); // argv
        self.store_rip(RAX, "ferra_argv");
        // LocalFree(argvW).
        self.mem_rbp(&[0x8B], RCX, -16); // argvW
        self.win_prologue(0);
        self.win_call("LocalFree");
        self.b(0xC9); // leave
        self.ret();
    }

    /// Windows only: `ferra_thread_trampoline(param in %rcx)` —
    /// the Win64 entry point for a Ferra thread (see
    /// `emit_thread_spawn`). The param block is `[fn_ptr][arg]
    /// [handle]`. Frees the block, calls the Ferra function with
    /// the argument in `%rdi` (System V), stores the return value,
    /// sets `done = 1`, and exits the thread. Never returns. No
    /// futex wake: the joiner waits on the thread handle, not on
    /// `done` (see `emit_thread_join`).
    ///
    /// macOS: the same shape, System V — the param block arrives
    /// in `%rdi` (not `%rcx`), and the thread exits with
    /// `_pthread_exit(result)`: `pthread_join`'s return value IS
    /// the result, which is how the joiner gets it (the `done`
    /// flag is still set first, so a joiner that polls it sees a
    /// consistent result — see docs/design/WINDOWS-MACOS.md §4.5.2).
    fn emit_thread_trampoline(&mut self) {
        self.sym("ferra_thread_trampoline");
        if self.is_macos() {
            // The thread starts with an aligned stack, but round
            // down anyway: this entry point never returns, so
            // nothing needs the original rsp.
            self.bytes(&[0x48, 0x83, 0xE4, 0xF0]); // and $-16, %rsp
            self.push_reg(RBX);
            self.push_reg(R12);
            self.push_reg(R13);
            self.push_reg(R14);
            self.rr(&[0x89], RDI, RBX); // mov %rdi, %rbx (param block)
            self.mem_base(&[0x8B], R12, RBX, 0); // fn_ptr
            self.mem_base(&[0x8B], R13, RBX, 8); // arg
            self.mem_base(&[0x8B], R14, RBX, 16); // handle
            self.rr(&[0x89], RBX, RDI); // mov %rbx, %rdi
            self.call_sym("ferra_free"); // free param block
            self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (arg)
            self.bytes(&[0x49, 0xFF, 0xD4]); // call *%r12
            self.mem_base(&[0x89], RAX, R14, 16); // mov %rax, 16(%r14) (result)
            self.mem_base(&[0xC7], 0, R14, 0); // movq $1, (%r14) (done = 1)
            self.u32(1);
            self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (result)
            self.mac_call("pthread_exit"); // never returns
            return;
        }
        // The thread starts with an aligned stack, but round down
        // anyway: this entry point never returns, so nothing needs
        // the original rsp.
        self.bytes(&[0x48, 0x83, 0xE4, 0xF0]); // and $-16, %rsp
        self.push_reg(RBX);
        self.push_reg(R12);
        self.push_reg(R13);
        self.push_reg(R14);
        self.rr(&[0x89], RCX, RBX); // mov %rcx, %rbx (param block)
        self.mem_base(&[0x8B], R12, RBX, 0); // fn_ptr
        self.mem_base(&[0x8B], R13, RBX, 8); // arg
        self.mem_base(&[0x8B], R14, RBX, 16); // handle
        self.rr(&[0x89], RBX, RDI); // mov %rbx, %rdi
        self.call_sym("ferra_free"); // free param block
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (arg)
        self.bytes(&[0x49, 0xFF, 0xD4]); // call *%r12
        self.mem_base(&[0x89], RAX, R14, 16); // mov %rax, 16(%r14) (result)
        self.mem_base(&[0xC7], 0, R14, 0); // movq $1, (%r14) (done = 1)
        self.u32(1);
        self.bytes(&[0x31, 0xC9]); // xor %ecx, %ecx (ExitThread code 0)
        self.win_prologue(0);
        self.win_call("ExitThread");
    }

    /// v1.2: `ferra_mutex_new(value in %rdi) -> %rax`: allocate a
    /// mutex box `[lock:8][value:8][poisoned:8]` (lock word 0 = free;
    /// v3.2: the poisoned word at offset 16, see
    /// docs/design/V3.2.md §5.2/§7.3) and store the value. Clobbers rax, rcx, rdx, rsi, rdi, r8, r9, r10, r11
    /// (via `ferra_alloc`); preserves rbx.
    /// macOS: the lock word holds a POINTER to a heap-allocated,
    /// initialised `pthread_mutex_t` (see docs/design/WINDOWS-MACOS.md
    /// §4.5.3) — an 8-byte word cannot hold the 64-byte object,
    /// so a second 128-byte arena block holds it.
    fn emit_mutex_new(&mut self) {
        self.sym("ferra_mutex_new");
        self.push_reg(RBX); // save value
        self.rr(&[0x89], RDI, RBX); // mov %rdi, %rbx
        self.mov_imm32_reg(RDI, 24);
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        if self.is_macos() {
            // Allocate the pthread_mutex_t (128 bytes), initialise
            // it with default attributes, and store its pointer in
            // the lock word. Four pushes keep rsp%16==0 for the
            // calls below (entry rsp%16==8, one push so far).
            self.push_reg(RAX); // save box
            self.push_reg(RBX); // save value
            self.push_reg(R12);
            self.push_reg(R13);
            self.mov_imm32_reg(RDI, 128);
            self.call_sym("ferra_alloc");
            self.rr(&[0x85], RAX, RAX);
            self.jcc_code(CC_JE, "ferra_panic_oom");
            self.rr(&[0x89], RAX, R12); // mutex ptr
            self.rr(&[0x89], R12, RDI); // _pthread_mutex_init(mutex, NULL)
            self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (attr = NULL)
            self.mac_call("pthread_mutex_init");
            self.rr(&[0x85], RAX, RAX);
            self.jcc_code(CC_JNE, "ferra_panic_oom"); // non-zero = failure
            self.rr(&[0x89], R12, R8); // move the ptr out before restoring
            self.pop_reg(R13);
            self.pop_reg(R12);
            self.pop_reg(RBX); // value
            self.pop_reg(RAX); // box
            self.mem_base(&[0x89], R8, RAX, 0); // mov %r8, (%rax) (lock = mutex)
            self.mem_base(&[0x89], RBX, RAX, 8); // mov %rbx, 8(%rax) (value)
            self.mem_base(&[0xC7], 0, RAX, 16); // movq $0, 16(%rax) (poisoned)
            self.u32(0);
            self.pop_reg(RBX);
            self.ret();
            return;
        }
        self.mem_base(&[0xC7], 0, RAX, 0); // movq $0, (%rax) (lock)
        self.u32(0);
        self.mem_base(&[0x89], RBX, RAX, 8); // mov %rbx, 8(%rax) (value)
        self.mem_base(&[0xC7], 0, RAX, 16); // movq $0, 16(%rax) (poisoned)
        self.u32(0);
        self.pop_reg(RBX);
        self.ret();
    }

    /// v1.2: `ferra_mutex_lock(box in %rdi)`: acquire the lock
    /// word at offset 0 and return the box in %rax (the guard IS
    /// the box pointer, so the caller reads the protected value
    /// at offset 8). Linux (v3.2, docs/design/V3.2.md §5.3): a
    /// 3-state futex lock — 0 = free, 1 = locked, 2 = locked with
    /// a waiter — the same discipline as the allocator lock
    /// (`emit_alloc_lock_acquire`): a contended acquirer marks
    /// state 2 and `FUTEX_WAIT`s instead of spinning, so a thread
    /// blocked on a contended mutex consumes ~0 CPU. Windows:
    /// `AcquireSRWLockExclusive` — the lock word IS an SRWLOCK
    /// (8 bytes, zero-initialised, same layout as the spinlock
    /// word), so a contended mutex blocks in the OS instead of
    /// spinning; the channel boxes share this lock because
    /// `SleepConditionVariableSRW` needs an SRWLOCK. Preserves
    /// %rdi (Win64 callee-saved).
    fn emit_mutex_lock(&mut self) {
        self.sym("ferra_mutex_lock");
        if self.is_windows() {
            self.rr(&[0x89], RDI, RCX); // mov %rdi, %rcx (SRWLock = box)
            self.win_prologue(0);
            self.win_call("AcquireSRWLockExclusive");
            self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax (return the box)
            self.ret();
            return;
        }
        if self.is_macos() {
            // The lock word holds a POINTER to the pthread_mutex_t
            // (see `emit_mutex_new`). `push %rdi` saves the box
            // AND aligns the stack (rsp%16==8 at entry).
            self.push_reg(RDI);
            self.mem_base(&[0x8B], RDI, RDI, 0); // mov (%rdi), %rdi (mutex ptr)
            self.mac_call("pthread_mutex_lock");
            self.pop_reg(RDI); // restore the box
            self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax (return the box)
            self.ret();
            return;
        }
        // Claim: xchg 1, old value in %eax; 0 means we got it.
        self.mov_imm32_reg(RAX, 1); // mov $1, %eax
        self.bytes(&[0x87, 0x07]); // xchg %eax, (%rdi) (implicitly locked)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "ml_done");
        self.local("ml_spin");
        // Contended: mark "locked with waiter" (2) and wait while
        // the word stays 2. A wake that lands before the wait is
        // harmless: `ferra_futex_wait` re-checks the word first and
        // returns EAGAIN at once when it is no longer 2.
        self.mov_imm32_reg(RAX, 2); // mov $2, %eax
        self.bytes(&[0x87, 0x07]); // xchg %eax, (%rdi)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "ml_done");
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (offset 0: lock word)
        self.mov_imm32_reg(RDX, 2); // expected value
        self.call_sym("ferra_futex_wait");
        self.jmp_local("ml_spin");
        self.local("ml_done");
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax (return the box:
        // the guard IS the box pointer, so the caller reads the
        // protected value at offset 8)
        self.ret();
    }

    /// v1.2: `ferra_mutex_unlock(box in %rdi)`: release the lock.
    /// Linux (v3.2): a locked exchange of 0 (a full barrier, so the
    /// holder's writes to the protected value are visible to the
    /// next holder); if the old value was 2, a waiter is asleep
    /// (or about to sleep) — `FUTEX_WAKE` one. Windows:
    /// `ReleaseSRWLockExclusive`. A null pointer is a no-op (a
    /// moved-from guard slot is zeroed by its `Drop`, so a
    /// repeated drop is harmless). Preserves %rdi.
    fn emit_mutex_unlock(&mut self) {
        self.sym("ferra_mutex_unlock");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JE, "mu_done");
        if self.is_windows() {
            self.rr(&[0x89], RDI, RCX); // mov %rdi, %rcx (SRWLock = box)
            self.win_prologue(0);
            self.win_call("ReleaseSRWLockExclusive");
        } else if self.is_macos() {
            // The lock word holds a POINTER to the pthread_mutex_t.
            // `push %rdi` saves the box AND aligns the stack.
            self.push_reg(RDI);
            self.mem_base(&[0x8B], RDI, RDI, 0); // mov (%rdi), %rdi (mutex ptr)
            self.mac_call("pthread_mutex_unlock");
            self.pop_reg(RDI);
        } else {
            self.bytes(&[0x31, 0xC0]); // xor %eax, %eax
            self.bytes(&[0x87, 0x07]); // xchg %eax, (%rdi) (old value in %eax)
            self.imm8_reg(7, RAX, 2); // cmp $2, %rax
            self.jcc_local(CC_JNE, "mu_done");
            // A waiter was seen: FUTEX_WAKE one on the lock word.
            // The syscall clobbers only %rcx/%r11, so %rdi (the
            // box) survives; %rsi/%rdx/%r10/%rax are set up here.
            self.mov_imm32_reg(RSI, 1); // FUTEX_WAKE
            self.mov_imm32_reg(RDX, 1); // wake 1 waiter
            self.bytes(&[0x45, 0x31, 0xD2]); // xor %r10d, %r10d
            self.mov_imm32_reg(RAX, 202); // futex
            self.syscall();
        }
        self.local("mu_done");
        self.ret();
    }

    /// v3.2: `ferra_mutex_try_lock(box in %rdi) -> %rax`: try to
    /// acquire the lock word once, returning the box on success
    /// and 0 on failure. Linux: a single `lock cmpxchg` — a plain
    /// `xchg` would clobber a 2 (locked-with-waiter) into a 1 and
    /// lose the waiter. Windows: `TryAcquireSRWLockExclusive`
    /// (added to `WIN_IMPORTS`); macOS: `pthread_mutex_trylock`.
    /// A null box returns 0. Does NOT check the poisoned word —
    /// the IR lowering checks `ferra_mutex_is_poisoned` first
    /// (docs/design/V3.2.md §7.3).
    fn emit_mutex_try_lock(&mut self) {
        self.sym("ferra_mutex_try_lock");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JE, "mtl_fail");
        if self.is_windows() {
            self.rr(&[0x89], RDI, RCX); // mov %rdi, %rcx (SRWLock = box)
            self.win_prologue(0);
            self.win_call("TryAcquireSRWLockExclusive");
            self.rr(&[0x85], RAX, RAX); // test %rax, %rax (BOOL)
            self.jcc_local(CC_JE, "mtl_fail");
            self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax (return the box)
            self.ret();
            self.local("mtl_fail");
            self.bytes(&[0x31, 0xC0]); // xor %eax, %eax
            self.ret();
            return;
        }
        if self.is_macos() {
            // `push %rdi` saves the box AND aligns the stack.
            self.push_reg(RDI);
            self.mem_base(&[0x8B], RDI, RDI, 0); // mov (%rdi), %rdi (mutex ptr)
            self.mac_call("pthread_mutex_trylock");
            self.rr(&[0x85], RAX, RAX); // test %rax, %rax (0 = acquired)
            self.pop_reg(RDI); // restore the box
            self.jcc_local(CC_JNE, "mtl_fail");
            self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax (return the box)
            self.ret();
            self.local("mtl_fail");
            self.bytes(&[0x31, 0xC0]); // xor %eax, %eax
            self.ret();
            return;
        }
        self.mov_imm32_reg(RCX, 1); // mov $1, %ecx (new value)
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (expected value 0)
        self.bytes(&[0xF0, 0x0F, 0xB1, 0x0F]); // lock cmpxchg %ecx, (%rdi)
        self.jcc_local(CC_JNE, "mtl_fail"); // ZF=0: word was not 0
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax (return the box)
        self.ret();
        self.local("mtl_fail");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax
        self.ret();
    }

    /// v3.2: `ferra_mutex_lock_poisoned(box in %rdi) -> %rax`:
    /// the `Mutex::lock` entry point (channels keep calling
    /// `ferra_mutex_lock` directly — a channel box's offset 16 is
    /// its `head` index, not a poisoned word). Panics
    /// (`ferra_panic_mutex_poisoned`, exit 101) when the poisoned
    /// word at offset 16 is non-zero, else tail-calls
    /// `ferra_mutex_lock`.
    fn emit_mutex_lock_poisoned(&mut self) {
        self.sym("ferra_mutex_lock_poisoned");
        self.mem_base(&[0x8B], RAX, RDI, 16); // mov 16(%rdi), %rax (poisoned)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JNE, "ferra_panic_mutex_poisoned");
        self.call_sym("ferra_mutex_lock");
        self.ret();
    }

    /// v3.2: `ferra_mutex_is_poisoned(box in %rdi) -> %rax (0/1)`:
    /// the poisoned word at offset 16. Null-safe (a moved-from
    /// handle reads as 0).
    fn emit_mutex_is_poisoned(&mut self) {
        self.sym("ferra_mutex_is_poisoned");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JE, "mip_zero");
        self.mem_base(&[0x8B], RAX, RDI, 16); // mov 16(%rdi), %rax
        self.ret();
        self.local("mip_zero");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax
        self.ret();
    }

    /// v1.2: `ferra_thread_spawn(fn_ptr in %rdi, arg in %rsi) ->
    /// %rax`: clone a thread in the same thread group (see the
    /// flags below) with a fresh 8 MiB stack, returning a handle
    /// box `[done:8][stack_ptr:8][result:8]`. The child runs the
    /// trampoline below: it calls the thread function with the
    /// argument, stores the return value in the handle box, sets
    /// the `done` flag, futex-wakes any joiner, and exits just
    /// that thread. The parent gets the handle.
    /// Clobbers rax, rcx, rdx, rsi, rdi, r8, r9, r10, r11 (via
    /// `ferra_alloc` and the `clone` syscall); preserves rbx/r12–r14
    /// for the caller — and the child reads the function, argument
    /// and handle out of r12/r13/r14, which the `clone` syscall
    /// preserves (it clobbers only rax, rcx and r11).
    ///
    /// NOTE: the handle's `done` flag is written by the CHILD, not
    /// by the kernel — the kernel writes the CLONE_CHILD_SETTID
    /// word asynchronously (observed: still 0 right after `clone`
    /// returns, only set ~300 ms later while the child is alive),
    /// so a joiner that trusts it would free the child's stack
    /// while the child is still running. The `done` flag plus a
    /// `FUTEX_WAKE` from the child is the reliable signal.
    fn emit_thread_spawn(&mut self) {
        self.sym("ferra_thread_spawn");
        self.push_reg(RBX);
        self.push_reg(R12);
        self.push_reg(R13);
        self.push_reg(R14);
        self.rr(&[0x89], RDI, R12); // mov %rdi, %r12 (fn_ptr)
        self.rr(&[0x89], RSI, R13); // mov %rsi, %r13 (arg)
        self.mov_imm32_reg(RDI, 24);
        self.call_sym("ferra_alloc"); // handle box
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.rr(&[0x89], RAX, R14); // mov %rax, %r14 (handle)
        self.mem_base(&[0xC7], 0, RAX, 0); // movq $0, (%rax) (done = 0)
        self.u32(0);
        self.mem_base(&[0xC7], 0, RAX, 16); // movq $0, 16(%rax) (result = 0)
        self.u32(0);
        if self.is_windows() {
            // Windows: the thread's stack is managed by the OS
            // (default 1 MiB, grows on demand — see
            // docs/design/WINDOWS-MACOS.md §4.3.4), so offset 8 of the handle
            // box holds the thread HANDLE instead of a stack
            // pointer. The trampoline needs (fn_ptr, arg, handle):
            // pass them in one `ferra_alloc` param block, which
            // the trampoline frees.
            self.mov_imm32_reg(RDI, 24);
            self.call_sym("ferra_alloc"); // param block
            self.rr(&[0x85], RAX, RAX); // test %rax, %rax
            self.jcc_code(CC_JE, "ferra_panic_oom");
            self.rr(&[0x89], RAX, RBX); // mov %rax, %rbx (param block)
            self.mem_base(&[0x89], R12, RBX, 0); // fn_ptr
            self.mem_base(&[0x89], R13, RBX, 8); // arg
            self.mem_base(&[0x89], R14, RBX, 16); // handle
            // CreateThread(NULL, 0, trampoline, param, 0, NULL).
            self.bytes(&[0x31, 0xC9]); // xor %ecx, %ecx (lpThreadAttributes = NULL)
            self.bytes(&[0x31, 0xD2]); // xor %edx, %edx (dwStackSize = 0: default)
            self.lea_code_rip(R8, "ferra_thread_trampoline"); // lpStartAddress
            self.rr(&[0x89], RBX, R9); // mov %rbx, %r9 (lpParameter)
            self.win_prologue(2); // 2 stack args: dwCreationFlags, lpThreadId
            self.mov_imm32_rsp(32, 0); // dwCreationFlags = 0
            self.mov_imm32_rsp(40, 0); // lpThreadId = NULL
            self.win_call("CreateThread"); // rax = thread HANDLE
            self.rr(&[0x85], RAX, RAX); // test %rax, %rax
            self.jcc_code(CC_JE, "ferra_panic_oom"); // NULL on failure
            self.mem_base(&[0x89], RAX, R14, 8); // mov %rax, 8(%r14) (handle)
            self.rr(&[0x89], R14, RAX); // mov %r14, %rax (return the handle)
            self.pop_reg(R14);
            self.pop_reg(R13);
            self.pop_reg(R12);
            self.pop_reg(RBX);
            self.ret();
            return;
        }
        if self.is_macos() {
            // macOS: `_pthread_create` with an explicit 8 MiB
            // stack (see docs/design/WINDOWS-MACOS.md §4.5.2). The handle
            // box's offset 8 holds the `pthread_t` (the thread
            // ID), written by `_pthread_create` through
            // `&handle@8`; offset 16 is the result, written by
            // the trampoline. The param block `[fn][arg][handle]`
            // is freed by the trampoline. `pthread_attr_t` lives
            // on the stack: `sub $80` keeps rsp%16==0 (entry
            // rsp%16==8, four pushes above) — the attr object
            // itself is 64 bytes, the extra 16 are slack.
            self.mov_imm32_reg(RDI, 24);
            self.call_sym("ferra_alloc"); // param block
            self.rr(&[0x85], RAX, RAX); // test %rax, %rax
            self.jcc_code(CC_JE, "ferra_panic_oom");
            self.rr(&[0x89], RAX, RBX); // mov %rax, %rbx (param block)
            self.mem_base(&[0x89], R12, RBX, 0); // fn_ptr
            self.mem_base(&[0x89], R13, RBX, 8); // arg
            self.mem_base(&[0x89], R14, RBX, 16); // handle
            self.imm8_reg(5, RSP, 80); // sub $80, %rsp (attr space)
            self.rr(&[0x89], RSP, RDI); // _pthread_attr_init(attr)
            self.mac_call("pthread_attr_init");
            self.rr(&[0x85], RAX, RAX);
            self.jcc_local(CC_JNE, "ts_mac_fail_noattr");
            self.rr(&[0x89], RSP, RDI); // _pthread_attr_setstacksize(attr, 8 MiB)
            self.mov_imm32_reg(RSI, 8 * 1024 * 1024);
            self.mac_call("pthread_attr_setstacksize");
            self.rr(&[0x85], RAX, RAX);
            // A setstacksize failure panics OOM — there is no
            // silent fallback to the default stack (a later stack
            // overflow would look like a Ferra bug; see §4.8.4).
            self.jcc_local(CC_JNE, "ts_mac_fail");
            self.mem_base(&[0x8D], RDI, R14, 8); // lea 8(%r14), %rdi (&pthread_t)
            self.rr(&[0x89], RSP, RSI); // attr
            self.lea_code_rip(RDX, "ferra_thread_trampoline");
            self.rr(&[0x89], RBX, RCX); // param block
            self.mac_call("pthread_create");
            self.rr(&[0x85], RAX, RAX);
            self.jcc_local(CC_JNE, "ts_mac_fail");
            self.rr(&[0x89], RSP, RDI); // _pthread_attr_destroy(attr)
            self.mac_call("pthread_attr_destroy");
            self.imm8_reg(0, RSP, 80); // add $80, %rsp
            self.rr(&[0x89], R14, RAX); // mov %r14, %rax (return the handle)
            self.pop_reg(R14);
            self.pop_reg(R13);
            self.pop_reg(R12);
            self.pop_reg(RBX);
            self.ret();
            // Failure path (attr initialised, stack still
            // subtracted): destroy the attr, free the param block
            // and the handle box, restore the stack, panic OOM.
            self.local("ts_mac_fail");
            self.rr(&[0x89], RSP, RDI); // attr
            self.mac_call("pthread_attr_destroy");
            // Failure path when `_pthread_attr_init` itself
            // failed: the attr was never initialised, so there
            // is nothing to destroy — just free and panic.
            self.local("ts_mac_fail_noattr");
            self.rr(&[0x89], RBX, RDI);
            self.call_sym("ferra_free"); // param block
            self.rr(&[0x89], R14, RDI);
            self.call_sym("ferra_free"); // handle box
            self.imm8_reg(0, RSP, 80); // add $80, %rsp
            self.jmp_code("ferra_panic_oom");
            return;
        }
        self.mov_imm32_reg(RDI, 8 * 1024 * 1024); // 8 MiB stack
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.rr(&[0x89], RAX, RBX); // mov %rax, %rbx (stack ptr)
        self.mem_base(&[0x8B], RCX, RAX, -8); // mov -8(%rax), %rcx (mapped size)
        self.mem_base(&[0x8D], RAX, RAX, -8); // lea -8(%rax), %rax (base)
        self.rr(&[0x01], RCX, RAX); // add %rcx, %rax (stack top)
        self.mem_base(&[0x89], RBX, R14, 8); // mov %rbx, 8(%r14) (stack ptr)
        // clone(flags, stack, parent_tid, tls, child_tid).
        // Flags: CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND
        // | CLONE_THREAD | CLONE_SYSVSEM = 0x00050F00. No
        // CLONE_CHILD_SETTID/CLEARTID: the tid word is written
        // asynchronously (see NOTE above), so join waits on the
        // handle's own `done` flag instead.
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (stack top)
        self.mov_imm32_reg(RDI, 0x0005_0F00);
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx (parent_tid = NULL)
        self.bytes(&[0x45, 0x31, 0xD2]); // xor %r10d, %r10d (tls = NULL)
        self.bytes(&[0x45, 0x31, 0xC0]); // xor %r8d, %r8d (child_tid = NULL)
        self.mov_imm32_reg(RAX, 56); // mov $56, %rax (clone)
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JS, "ferra_panic_oom"); // clone failed
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "ts_child");
        // Parent: return the handle.
        self.rr(&[0x89], R14, RAX); // mov %r14, %rax
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(R12);
        self.pop_reg(RBX);
        self.ret();
        // Child: call the thread function, store its return value,
        // set `done`, wake any joiner, and exit just this thread
        // (`exit`, 60, terminates only the calling thread of a
        // CLONE_THREAD group). The result store precedes the
        // `done` store (x86 stores are not reordered), and the
        // futex syscalls on both sides are full barriers, so the
        // joiner sees the result once it sees `done`.
        self.local("ts_child");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (arg)
        self.bytes(&[0x49, 0xFF, 0xD4]); // call *%r12
        self.mem_base(&[0x89], RAX, R14, 16); // mov %rax, 16(%r14) (result)
        self.mem_base(&[0xC7], 0, R14, 0); // movq $1, (%r14) (done = 1)
        self.u32(1);
        self.rr(&[0x89], R14, RDI); // mov %r14, %rdi (uaddr = handle)
        // NOTE: this wake is intentionally an INLINE futex syscall,
        // not a `call ferra_futex_wake`: the child must not touch
        // its stack after setting `done = 1`, because the joiner
        // may free the 8 MiB stack at any moment after that — a
        // `call` would push a return address onto the freed stack
        // and segfault (observed: SIGSEGV at stack_top - 8 under
        // parallel load). The inline sequence touches no stack.
        self.mov_imm32_reg(RAX, 202); // mov $202, %rax (futex)
        self.mov_imm32_reg(RSI, 1); // mov $1, %rsi (FUTEX_WAKE)
        self.mov_imm32_reg(RDX, 1); // mov $1, %rdx (wake 1 waiter)
        self.bytes(&[0x45, 0x31, 0xD2]); // xor %r10d, %r10d (timeout = NULL)
        self.syscall();
        self.mov_imm32_reg(RAX, 60); // mov $60, %rax (exit)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (code 0)
        self.syscall();
    }

    /// v1.2: `ferra_thread_join(handle in %rdi) -> %rax`: block
    /// until the thread sets the handle's `done` flag — `FUTEX_WAIT`
    /// on that word with expected value 0, re-checking after every
    /// wakeup (spurious wakeups and the lost-wakeup race are handled
    /// by the re-check: if `done` became 1 between the load and
    /// the syscall, `FUTEX_WAIT` returns EAGAIN at once) — then
    /// read the result, unmap the thread stack, free the handle
    /// box, and return the value.
    fn emit_thread_join(&mut self) {
        self.sym("ferra_thread_join");
        if self.is_windows() {
            // Windows: `WaitForSingleObject` on the thread HANDLE
            // at offset 8 (no futex wait — the handle itself is
            // the signal). The thread has exited when the wait
            // returns, so the result store is visible (the wait
            // is a full barrier). Then close the handle and free
            // the box.
            self.push_reg(RBX);
            self.push_reg(R13);
            self.rr(&[0x89], RDI, R13); // mov %rdi, %r13 (handle box)
            self.mem_base(&[0x8B], RCX, R13, 8); // mov 8(%r13), %rcx (thread HANDLE)
            self.mov_imm32_reg(RDX, 0xFFFF_FFFF); // dwMilliseconds = INFINITE (-1)
            self.win_prologue(0);
            self.win_call("WaitForSingleObject");
            self.mem_base(&[0x8B], RAX, R13, 16); // mov 16(%r13), %rax (result)
            self.push_reg(RAX); // save result
            self.mem_base(&[0x8B], RCX, R13, 8); // mov 8(%r13), %rcx (HANDLE)
            self.win_prologue(0);
            self.win_call("CloseHandle");
            self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (handle box)
            self.call_sym("ferra_free");
            self.pop_reg(RAX); // result
            self.pop_reg(R13);
            self.pop_reg(RBX);
            self.ret();
            return;
        }
        if self.is_macos() {
            // macOS: `_pthread_join(thread, &retval)` — the
            // thread ID is at handle+8, the result comes back in
            // the retval slot on the stack (the trampoline exits
            // with `_pthread_exit(result)`, so the join's retval
            // IS the result; handle+16 holds the same value —
            // see docs/design/WINDOWS-MACOS.md §4.5.2). The join's own return
            // value is ignored: a non-zero return would mean the
            // handle was already joined, a Ferra bug, not a
            // runtime error the program can survive. `sub $8`
            // aligns the stack for the call (entry rsp%16==8,
            // two pushes above).
            self.push_reg(RBX);
            self.push_reg(R13);
            self.rr(&[0x89], RDI, R13); // mov %rdi, %r13 (handle box)
            self.imm8_reg(5, RSP, 8); // sub $8, %rsp (retval slot)
            self.mem_base(&[0x8B], RDI, R13, 8); // mov 8(%r13), %rdi (pthread_t)
            self.rr(&[0x89], RSP, RSI); // mov %rsp, %rsi (&retval)
            self.mac_call("pthread_join");
            self.pop_reg(RAX); // result
            self.push_reg(RAX); // save result (aligns for the call)
            self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (handle box)
            self.call_sym("ferra_free");
            self.pop_reg(RAX); // result
            self.pop_reg(R13);
            self.pop_reg(RBX);
            self.ret();
            return;
        }
        self.push_reg(RBX);
        // The handle lives in r13, not r12: `mem_base` cannot use
        // r12 as a base register (its low bits are 100, which needs
        // a SIB byte the helper does not emit).
        self.push_reg(R13);
        self.rr(&[0x89], RDI, R13); // mov %rdi, %r13 (handle)
        self.local("tj_loop");
        self.mem_base(&[0x8B], RAX, R13, 0); // mov (%r13), %rax (done)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "tj_done");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (box)
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (offset 0: done)
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx (expected val = 0)
        self.call_sym("ferra_futex_wait");
        self.jmp_local("tj_loop");
        self.local("tj_done");
        self.mem_base(&[0x8B], RAX, R13, 16); // mov 16(%r13), %rax (result)
        self.push_reg(RAX); // save result
        self.mem_base(&[0x8B], RDI, R13, 8); // mov 8(%r13), %rdi (stack ptr)
        self.call_sym("ferra_free");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (handle)
        self.call_sym("ferra_free");
        self.pop_reg(RAX); // result
        self.pop_reg(R13);
        self.pop_reg(RBX);
        self.ret();
    }

    /// v3.2: `ferra_thread_sleep(ms in %rdi) -> ()`: sleep at
    /// least `ms` milliseconds (docs/design/V3.2.md §2). `ms <= 0`
    /// returns at once. Linux: `nanosleep` (syscall 35) with a
    /// `timespec` on the stack, EINTR-retried with the remaining
    /// time. Windows: `Sleep(ms)` (a negative `ms` would be a huge
    /// DWORD, so the `ms <= 0` guard runs first). macOS:
    /// `nanosleep` via libSystem (EINTR there is a -1 return with
    /// errno 4, not a -4 return). Frame layout (all paths share
    /// it on Linux/macOS): `[saved rbp][rbx][40 bytes]` with the
    /// request `timespec` at -48(%rbp) (sec) / -40(%rbp) (nsec)
    /// and the remaining `timespec` at -32(%rbp) / -24(%rbp).
    /// Preserves rbx; clobbers rax, rcx, rdx, rsi, rdi, r10, r11.
    fn emit_thread_sleep(&mut self) {
        self.sym("ferra_thread_sleep");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi (ms)
        self.jcc_local(CC_JLE, "ts_early");
        if self.is_windows() {
            self.rr(&[0x89], RDI, RCX); // mov %rdi, %rcx (dwMilliseconds)
            self.win_prologue(0);
            self.win_call("Sleep");
            self.ret();
            self.local("ts_early");
            self.ret();
            return;
        }
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.push_reg(RBX); // save ms (at -8(%rbp))
        self.imm8_reg(5, RSP, 40); // sub $40, %rsp
        self.rr(&[0x89], RDI, RBX); // mov %rdi, %rbx (ms)
        // sec = ms / 1000, rem_ms = ms % 1000.
        self.rr(&[0x89], RBX, RAX); // mov %rbx, %rax
        self.mov_imm32_reg(RCX, 1000);
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.reg_op(&[0xF7], 6, RCX); // div %rcx (rax = sec, rdx = rem)
        self.mem_rbp(&[0x89], RAX, -48); // mov %rax, -48(%rbp) (tv_sec)
        // nsec = rem_ms * 1_000_000.
        self.rr(&[0x89], RDX, RAX); // mov %rdx, %rax
        self.bytes(&[0x69, 0xC0]); // imul $1000000, %eax
        self.u32(1_000_000);
        self.mem_rbp(&[0x89], RAX, -40); // mov %rax, -40(%rbp) (tv_nsec)
        // Zero the remaining timespec (filled by nanosleep on EINTR).
        self.mem_rbp(&[0xC7], 0, -32); // movq $0, -32(%rbp)
        self.u32(0);
        self.mem_rbp(&[0xC7], 0, -24); // movq $0, -24(%rbp)
        self.u32(0);
        self.local("ts_loop");
        self.bytes(&[0x48, 0x8D, 0x7D, 0xD0]); // lea -48(%rbp), %rdi (req)
        self.bytes(&[0x48, 0x8D, 0x75, 0xE0]); // lea -32(%rbp), %rsi (rem)
        if self.is_macos() {
            self.mac_call("nanosleep");
            self.rr(&[0x85], RAX, RAX); // test %rax, %rax (0 = done)
            self.jcc_local(CC_JE, "ts_done");
            self.mov_imm32_reg(RCX, 4); // EINTR
            self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax
            self.jcc_local(CC_JNE, "ts_done");
        } else {
            self.mov_imm32_reg(RAX, 35); // nanosleep
            self.syscall();
            self.rr(&[0x85], RAX, RAX); // test %rax, %rax (0 = done)
            self.jcc_local(CC_JE, "ts_done");
            self.mov_imm32_reg(RCX, 0xFFFF_FFFC); // -4 (EINTR)
            self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax
            self.jcc_local(CC_JNE, "ts_done");
        }
        // EINTR: copy the remaining timespec over the request and retry.
        self.mem_rbp(&[0x8B], RAX, -32); // mov -32(%rbp), %rax
        self.mem_rbp(&[0x89], RAX, -48); // mov %rax, -48(%rbp)
        self.mem_rbp(&[0x8B], RAX, -24); // mov -24(%rbp), %rax
        self.mem_rbp(&[0x89], RAX, -40); // mov %rax, -40(%rbp)
        self.jmp_local("ts_loop");
        self.local("ts_done");
        self.mem_rbp(&[0x8B], RBX, -8); // mov -8(%rbp), %rbx (restore)
        self.b(0xC9); // leave
        self.ret();
        self.local("ts_early");
        self.ret();
    }

    /// v3.2: `ferra_thread_yield() -> ()`: give up the rest of
    /// this thread's timeslice (docs/design/V3.2.md §2). Linux:
    /// `sched_yield` (syscall 24). Windows: `Sleep(0)`. macOS:
    /// `sched_yield` via libSystem (`push %rax` aligns the stack
    /// for the stub call).
    fn emit_thread_yield(&mut self) {
        self.sym("ferra_thread_yield");
        if self.is_windows() {
            self.bytes(&[0x31, 0xC9]); // xor %ecx, %ecx (Sleep(0))
            self.win_prologue(0);
            self.win_call("Sleep");
            self.ret();
            return;
        }
        if self.is_macos() {
            self.push_reg(RAX); // align: rsp%16==8 at entry
            self.mac_call("sched_yield");
            self.pop_reg(RAX);
            self.ret();
            return;
        }
        self.mov_imm32_reg(RAX, 24); // sched_yield
        self.syscall();
        self.ret();
    }

    /// v3.2: `ferra_atomic_new(value in %rdi) -> %rax`: allocate
    /// an atomic box `[value:8]` (docs/design/V3.2.md §7.1) and
    /// store the value. Plain x86 instructions — the same code on
    /// every x86-64 target. The box is never freed (the `Mutex`
    /// precedent). Clobbers rax, rcx, rdx, rsi, rdi, r8, r9, r10,
    /// r11 (via `ferra_alloc`); preserves rbx.
    fn emit_atomic_new(&mut self) {
        self.sym("ferra_atomic_new");
        self.push_reg(RBX); // save value
        self.rr(&[0x89], RDI, RBX); // mov %rdi, %rbx
        self.mov_imm32_reg(RDI, 8);
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0x89], RBX, RAX, 0); // mov %rbx, (%rax) (value)
        self.pop_reg(RBX);
        self.ret();
    }

    /// v3.2: `ferra_atomic_load(box in %rdi) -> %rax`: a plain
    /// `mov` — on x86 (TSO) a load is not reordered with other
    /// loads, so it already has acquire semantics
    /// (docs/design/V3.2.md §1.3).
    fn emit_atomic_load(&mut self) {
        self.sym("ferra_atomic_load");
        self.mem_base(&[0x8B], RAX, RDI, 0); // mov (%rdi), %rax
        self.ret();
    }

    /// v3.2: `ferra_atomic_store(box in %rdi, value in %rsi)`:
    /// a locked `xchg` — a full barrier, so a `store` is never
    /// reordered past a later load (the store-load reordering
    /// TSO otherwise permits). `F0 48 87 37` is
    /// `lock xchg %rsi, (%rdi)`.
    fn emit_atomic_store(&mut self) {
        self.sym("ferra_atomic_store");
        self.bytes(&[0xF0, 0x48, 0x87, 0x37]); // lock xchg %rsi, (%rdi)
        self.ret();
    }

    /// v3.2: `ferra_atomic_compare_exchange(box in %rdi, expected
    /// in %rsi, desired in %rdx) -> %rax (0/1)`: a single `lock
    /// cmpxchg` (atomic, and a full barrier). `F0 48 0F B1 0F` is
    /// `lock cmpxchg %rcx, (%rdi)` with the expected value in
    /// `%rax` and the desired value moved to `%rcx`.
    fn emit_atomic_compare_exchange(&mut self) {
        self.sym("ferra_atomic_compare_exchange");
        self.rr(&[0x89], RSI, RAX); // mov %rsi, %rax (expected)
        self.rr(&[0x89], RDX, RCX); // mov %rdx, %rcx (desired)
        self.bytes(&[0xF0, 0x48, 0x0F, 0xB1, 0x0F]); // lock cmpxchg %rcx, (%rdi)
        self.bytes(&[0x0F, 0x94, 0xC0]); // sete %al
        self.bytes(&[0x0F, 0xB6, 0xC0]); // movzbq %al, %rax
        self.ret();
    }

    /// v1.3: `ferra_channel_new(cap in %rdi) -> %rax`: allocate
    /// one channel box (see docs/design/V1.3.md §5.1) — `[lock:8][cap:8]
    /// [head:8][tail:8][len:8][senders:8][closed:8]
    /// [empty_seq:8][full_seq:8][ring: 8*cap]` — and initialise
    /// every word explicitly (`senders = 1`, everything else 0,
    /// ring slots 0). On Windows the words at offsets 56/64 are
    /// CONDITION_VARIABLEs (`empty_cond`/`full_cond`, zero is the
    /// initialised state) and offset 0 is an SRWLOCK — same
    /// layout, same zeroing, different meaning (see
    /// docs/design/WINDOWS-MACOS.md §4.2). `cap <= 0` panics
    /// (`ferra_panic_chan_cap`).
    /// The size `72 + 8 * cap` is computed in 64 bits, so a huge
    /// cap fails in `ferra_alloc` (OOM panic) rather than
    /// overflowing (docs/design/V1.3.md §9 Q6). Clobbers rax, rcx, rdx, rsi,
    /// rdi, r8, r9, r10, r11 (via `ferra_alloc`); preserves rbx.
    fn emit_channel_new(&mut self) {
        self.sym("ferra_channel_new");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi (cap)
        self.jcc_code(CC_JLE, "ferra_panic_chan_cap");
        self.push_reg(RBX);
        self.rr(&[0x89], RDI, RBX); // mov %rdi, %rbx (cap)
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax
        self.shift_imm8(4, RAX, 3); // shl $3, %rax (8 * cap)
        self.imm8_reg(0, RAX, 72); // add $72, %rax (header)
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (size)
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0xC7], 0, RAX, 0); // movq $0, (%rax) (lock)
        self.u32(0);
        self.mem_base(&[0x89], RBX, RAX, 8); // mov %rbx, 8(%rax) (cap)
        self.mem_base(&[0xC7], 0, RAX, 16); // movq $0, 16(%rax) (head)
        self.u32(0);
        self.mem_base(&[0xC7], 0, RAX, 24); // movq $0, 24(%rax) (tail)
        self.u32(0);
        self.mem_base(&[0xC7], 0, RAX, 32); // movq $0, 32(%rax) (len)
        self.u32(0);
        self.mem_base(&[0xC7], 0, RAX, 40); // movq $1, 40(%rax) (senders)
        self.u32(1);
        self.mem_base(&[0xC7], 0, RAX, 48); // movq $0, 48(%rax) (closed)
        self.u32(0);
        self.mem_base(&[0xC7], 0, RAX, 56); // movq $0, 56(%rax) (empty_seq)
        self.u32(0);
        self.mem_base(&[0xC7], 0, RAX, 64); // movq $0, 64(%rax) (full_seq)
        self.u32(0);
        if self.is_macos() {
            // macOS: the words at offsets 56/64 hold POINTERS
            // to heap-allocated, initialised `pthread_cond_t`
            // objects (see docs/design/WINDOWS-MACOS.md §4.5.3) — a
            // `pthread_cond_t` is 48 bytes, far too big for the
            // 8-byte word. Allocate two 128-byte arena blocks,
            // initialise both with default attributes, and store
            // the pointers. Four pushes keep rsp%16==0 for the
            // calls (entry rsp%16==8, one push so far).
            self.push_reg(RAX); // save box
            self.push_reg(RBX); // save cap
            self.push_reg(R12);
            self.push_reg(R13);
            self.mov_imm32_reg(RDI, 128);
            self.call_sym("ferra_alloc"); // empty cond
            self.rr(&[0x85], RAX, RAX);
            self.jcc_code(CC_JE, "ferra_panic_oom");
            self.rr(&[0x89], RAX, R12); // empty cond ptr
            self.mov_imm32_reg(RDI, 128);
            self.call_sym("ferra_alloc"); // full cond
            self.rr(&[0x85], RAX, RAX);
            self.jcc_code(CC_JE, "ferra_panic_oom");
            self.rr(&[0x89], RAX, R13); // full cond ptr
            self.rr(&[0x89], R12, RDI); // _pthread_cond_init(empty, NULL)
            self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (attr = NULL)
            self.mac_call("pthread_cond_init");
            self.rr(&[0x85], RAX, RAX);
            self.jcc_code(CC_JNE, "ferra_panic_oom"); // non-zero = failure
            self.rr(&[0x89], R13, RDI); // _pthread_cond_init(full, NULL)
            self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (attr = NULL)
            self.mac_call("pthread_cond_init");
            self.rr(&[0x85], RAX, RAX);
            self.jcc_code(CC_JNE, "ferra_panic_oom");
            self.rr(&[0x89], R12, R8); // move the ptrs out before restoring
            self.rr(&[0x89], R13, R9);
            self.pop_reg(R13);
            self.pop_reg(R12);
            self.pop_reg(RBX); // cap
            self.pop_reg(RAX); // box
            self.mem_base(&[0x89], R8, RAX, 56); // mov %r8, 56(%rax) (empty_cond)
            self.mem_base(&[0x89], R9, RAX, 64); // mov %r9, 64(%rax) (full_cond)
        }
        // Zero the ring slots explicitly (the asm path's `malloc`
        // memory is not zeroed — see docs/design/V1.3.md §5.1).
        self.mem_base(&[0x8D], R8, RAX, 72); // lea 72(%rax), %r8
        self.rr(&[0x89], RBX, RCX); // mov %rbx, %rcx (cap)
        self.local("cn_zero");
        self.mem_base(&[0xC7], 0, R8, 0); // movq $0, (%r8)
        self.u32(0);
        self.imm8_reg(0, R8, 8); // add $8, %r8
        self.reg_op(&[0xFF], 1, RCX); // dec %rcx
        self.jcc_local(CC_JNE, "cn_zero");
        self.pop_reg(RBX);
        self.ret();
    }

    /// v1.3: `ferra_channel_send(box in %rdi, value in %rsi)`:
    /// enqueue `value` (blocking while the queue is full) — see
    /// docs/design/V1.3.md §5.2. Check order is load-bearing: `closed == 1`
    /// panics first (even when the queue has space), then `len <
    /// cap` enqueues. The box lock is `ferra_mutex_lock` /
    /// `ferra_mutex_unlock` (the lock word is at offset 0, like a
    /// mutex box); the lock is never held across the futex wait.
    /// Preserves rbx/r13/r14 for the caller.
    fn emit_channel_send(&mut self) {
        self.sym("ferra_channel_send");
        self.push_reg(RBX);
        self.push_reg(R13);
        self.push_reg(R14);
        self.push_reg(R15);
        self.rr(&[0x89], RDI, R13); // mov %rdi, %r13 (box)
        self.rr(&[0x89], RSI, R14); // mov %rsi, %r14 (value)
        // v3.2: an unbounded channel has cap == -1 (see
        // `emit_channel_new_unbounded`); its queue is a linked
        // list, not a ring — `cap` is immutable after creation,
        // so reading it here without the lock is safe.
        self.mem_base(&[0x8B], RAX, R13, 8); // mov 8(%r13), %rax (cap)
        self.imm8_reg(7, RAX, 0xFF); // cmp $-1, %rax
        self.jcc_local(CC_JE, "cs_unbounded");
        self.local("cs_loop");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_lock");
        self.local("cs_check"); // re-check point after the wait:
        // on Windows the wait re-acquires the lock, so the loop
        // resumes here (not at `cs_loop`, which would re-lock).
        self.mem_base(&[0x8B], RAX, R13, 48); // mov 48(%r13), %rax (closed)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "cs_closed");
        self.mem_base(&[0x8B], RAX, R13, 32); // mov 32(%r13), %rax (len)
        self.mem_base(&[0x8B], RCX, R13, 8); // mov 8(%r13), %rcx (cap)
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (len vs cap)
        self.jcc_local(CC_JAE, "cs_full");
        // ring[tail % cap] = value (tail, cap >= 0, so the
        // remainder is exact).
        self.mem_base(&[0x8B], RAX, R13, 24); // mov 24(%r13), %rax (tail)
        self.mem_base(&[0x8B], RCX, R13, 8); // mov 8(%r13), %rcx (cap)
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.reg_op(&[0xF7], 6, RCX); // div %rcx (rdx = tail % cap)
        self.shift_imm8(4, RDX, 3); // shl $3, %rdx
        self.rr(&[0x01], R13, RDX); // add %r13, %rdx
        self.imm8_reg(0, RDX, 72); // add $72, %rdx (slot addr)
        self.mem_base(&[0x89], R14, RDX, 0); // mov %r14, (%rdx)
        self.mem_base(&[0x8B], RAX, R13, 24); // mov 24(%r13), %rax (tail)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_base(&[0x89], RAX, R13, 24); // mov %rax, 24(%r13)
        self.mem_base(&[0x8B], RAX, R13, 32); // mov 32(%r13), %rax (len)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_base(&[0x89], RAX, R13, 32); // mov %rax, 32(%r13)
        // Bump `empty_seq` — Linux only: on Windows/macOS offset 56 is
        // a CONDITION_VARIABLE, and writing a counter into it
        // would corrupt it (the CV wait needs no sequence).
        if !self.uses_cond_wait() {
            self.mem_base(&[0x8B], RAX, R13, 56); // mov 56(%r13), %rax (empty_seq)
            self.reg_op(&[0xFF], 0, RAX); // inc %rax
            self.mem_base(&[0x89], RAX, R13, 56); // mov %rax, 56(%r13)
        }
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (box)
        self.mov_imm32_reg(RSI, 56); // offset of empty_seq / empty_cond
        self.mov_imm32_reg(RDX, 1); // wake 1 receiver
        self.call_sym("ferra_futex_wake");
        self.pop_reg(R15);
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(RBX);
        self.ret();
        // v3.2: unbounded send — allocate the node BEFORE taking
        // the lock (allocating under the lock would stall every
        // other channel user on an `mmap`). The node is
        // `[next:8][value:8]`; it is linked at the tail under the
        // lock. `head` (offset 16) / `tail` (offset 24) are node
        // pointers in the unbounded case.
        self.local("cs_unbounded");
        self.mov_imm32_reg(RDI, 16); // node size
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.rr(&[0x89], RAX, R15); // mov %rax, %r15 (node)
        self.mem_base(&[0xC7], 0, R15, 0); // movq $0, (%r15) (next = 0)
        self.u32(0);
        self.mem_base(&[0x89], R14, R15, 8); // mov %r14, 8(%r15) (value)
        self.local("csu_loop");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_lock");
        self.mem_base(&[0x8B], RAX, R13, 48); // mov 48(%r13), %rax (closed)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "cs_closed"); // unlock + panic (node leaks; the process exits)
        self.mem_base(&[0x8B], RAX, R13, 24); // mov 24(%r13), %rax (tail)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "csu_empty");
        self.mem_base(&[0x89], R15, RAX, 0); // mov %r15, (%rax) (tail->next = node)
        self.jmp_local("csu_link");
        self.local("csu_empty");
        self.mem_base(&[0x89], R15, R13, 16); // mov %r15, 16(%r13) (head = node)
        self.local("csu_link");
        self.mem_base(&[0x89], R15, R13, 24); // mov %r15, 24(%r13) (tail = node)
        self.mem_base(&[0x8B], RAX, R13, 32); // mov 32(%r13), %rax (len)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_base(&[0x89], RAX, R13, 32); // mov %rax, 32(%r13)
        // Bump `empty_seq` — Linux only (see the bounded note).
        if !self.uses_cond_wait() {
            self.mem_base(&[0x8B], RAX, R13, 56); // mov 56(%r13), %rax (empty_seq)
            self.reg_op(&[0xFF], 0, RAX); // inc %rax
            self.mem_base(&[0x89], RAX, R13, 56); // mov %rax, 56(%r13)
        }
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (box)
        self.mov_imm32_reg(RSI, 56); // offset of empty_seq / empty_cond
        self.mov_imm32_reg(RDX, 1); // wake 1 receiver
        self.call_sym("ferra_futex_wake");
        self.pop_reg(R15);
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(RBX);
        self.ret();
        // Queue full: record `full_seq` under the lock, unlock,
        // and futex-wait while it is unchanged; the loop re-checks.
        // Windows/macOS: the lock is HELD across the wait —
        // SleepConditionVariableSRW / pthread_cond_wait releases it atomically and
        // re-acquires it on wake (calling it unlocked loses the
        // wakeup and hangs), so the wait resumes at `cs_check`.
        self.local("cs_full");
        self.mem_base(&[0x8B], RAX, R13, 64); // mov 64(%r13), %rax (full_seq)
        self.rr(&[0x89], RAX, RBX); // mov %rax, %rbx (seq)
        if self.uses_cond_wait() {
            self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (box)
            self.mov_imm32_reg(RSI, 64); // offset of full_cond
            self.rr(&[0x89], RBX, RDX); // mov %rbx, %rdx (expected seq, ignored)
            self.call_sym("ferra_futex_wait");
            self.jmp_local("cs_check");
        } else {
            self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
            self.call_sym("ferra_mutex_unlock");
            self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (box)
            self.mov_imm32_reg(RSI, 64); // offset of full_seq
            self.rr(&[0x89], RBX, RDX); // mov %rbx, %rdx (expected seq)
            self.call_sym("ferra_futex_wait");
            self.jmp_local("cs_loop");
        }
        // Closed: unlock, then panic (the panic exits the whole
        // process, so the saved registers need no restoring).
        self.local("cs_closed");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.jmp_code("ferra_panic_chan_closed");
    }

    /// v1.3: `ferra_channel_recv(box in %rdi) -> %rax`: dequeue
    /// a value (blocking while the queue is empty) and return the
    /// `Option<T>` box itself (`[tag:8][payload:8]`, tag 1 =
    /// `Some`, tag 0 = `None`), built by `ferra_enum_new` — see
    /// docs/design/V1.3.md §5.2/§5.3. Check order is load-bearing: `len > 0`
    /// drains BEFORE the `senders == 0` close check, so values
    /// sent before close are not lost. Preserves rbx/r13/r14.
    fn emit_channel_recv(&mut self) {
        self.sym("ferra_channel_recv");
        self.push_reg(RBX);
        self.push_reg(R13);
        self.push_reg(R14);
        self.push_reg(R15);
        self.rr(&[0x89], RDI, R13); // mov %rdi, %r13 (box)
        // v3.2: an unbounded channel has cap == -1; `head` /
        // `tail` are node pointers (see `emit_channel_send`).
        self.mem_base(&[0x8B], RAX, R13, 8); // mov 8(%r13), %rax (cap)
        self.imm8_reg(7, RAX, 0xFF); // cmp $-1, %rax
        self.jcc_local(CC_JE, "cr_unbounded");
        self.local("cr_loop");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_lock");
        self.local("cr_check"); // re-check point after the wait
        // (see `cs_check` — on Windows the wait re-acquires).
        self.mem_base(&[0x8B], RAX, R13, 32); // mov 32(%r13), %rax (len)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "cr_dequeue");
        self.mem_base(&[0x8B], RAX, R13, 40); // mov 40(%r13), %rax (senders)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "cr_none");
        // Queue empty and senders live: record `empty_seq` under
        // the lock, unlock, and futex-wait while it is unchanged.
        // Windows/macOS: the lock is HELD across the wait (see
        // `cs_full`), so the wait resumes at `cr_check`.
        self.mem_base(&[0x8B], RAX, R13, 56); // mov 56(%r13), %rax (empty_seq)
        self.rr(&[0x89], RAX, RBX); // mov %rax, %rbx (seq)
        if self.uses_cond_wait() {
            self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (box)
            self.mov_imm32_reg(RSI, 56); // offset of empty_cond
            self.rr(&[0x89], RBX, RDX); // mov %rbx, %rdx (expected seq, ignored)
            self.call_sym("ferra_futex_wait");
            self.jmp_local("cr_check");
        } else {
            self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
            self.call_sym("ferra_mutex_unlock");
            self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (box)
            self.mov_imm32_reg(RSI, 56); // offset of empty_seq
            self.rr(&[0x89], RBX, RDX); // mov %rbx, %rdx (expected seq)
            self.call_sym("ferra_futex_wait");
            self.jmp_local("cr_loop");
        }
        // Dequeue: v = ring[head % cap], zero the slot, advance
        // head/len, bump `full_seq`, unlock, wake one sender,
        // and return `Some(v)`.
        self.local("cr_dequeue");
        self.mem_base(&[0x8B], RAX, R13, 16); // mov 16(%r13), %rax (head)
        self.mem_base(&[0x8B], RCX, R13, 8); // mov 8(%r13), %rcx (cap)
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.reg_op(&[0xF7], 6, RCX); // div %rcx (rdx = head % cap)
        self.shift_imm8(4, RDX, 3); // shl $3, %rdx
        self.rr(&[0x01], R13, RDX); // add %r13, %rdx
        self.imm8_reg(0, RDX, 72); // add $72, %rdx (slot addr)
        self.mem_base(&[0x8B], R14, RDX, 0); // mov (%rdx), %r14 (v)
        self.mem_base(&[0xC7], 0, RDX, 0); // movq $0, (%rdx) (zero slot)
        self.u32(0);
        self.mem_base(&[0x8B], RAX, R13, 16); // mov 16(%r13), %rax (head)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_base(&[0x89], RAX, R13, 16); // mov %rax, 16(%r13)
        self.mem_base(&[0x8B], RAX, R13, 32); // mov 32(%r13), %rax (len)
        self.reg_op(&[0xFF], 1, RAX); // dec %rax
        self.mem_base(&[0x89], RAX, R13, 32); // mov %rax, 32(%r13)
        // Bump `full_seq` — Linux only (on Windows/macOS offset 64 is
        // a CONDITION_VARIABLE; see the send-side note).
        if !self.uses_cond_wait() {
            self.mem_base(&[0x8B], RAX, R13, 64); // mov 64(%r13), %rax (full_seq)
            self.reg_op(&[0xFF], 0, RAX); // inc %rax
            self.mem_base(&[0x89], RAX, R13, 64); // mov %rax, 64(%r13)
        }
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (box)
        self.mov_imm32_reg(RSI, 64); // offset of full_seq / full_cond
        self.mov_imm32_reg(RDX, 1); // wake 1 sender
        self.call_sym("ferra_futex_wake");
        self.rr(&[0x89], R14, RSI); // mov %r14, %rsi (payload = v)
        self.mov_imm32_reg(RDI, 1); // mov $1, %rdi (tag = Some)
        self.call_sym("ferra_enum_new");
        self.pop_reg(R15);
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(RBX);
        self.ret();
        // Closed and drained: return `None`.
        self.local("cr_none");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (payload = 0)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag = None)
        self.call_sym("ferra_enum_new");
        self.pop_reg(R15);
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(RBX);
        self.ret();
        // v3.2: unbounded recv — pop the head node under the
        // lock. `r15` holds the node, `r14` the value. The node
        // is freed after the unlock (a `ferra_free` of an arena
        // block is a no-op; a mapped block is unmapped — either
        // way the value slot is already copied out).
        self.local("cr_unbounded");
        self.local("cru_loop");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_lock");
        self.local("cru_check"); // re-check point after the wait
        self.mem_base(&[0x8B], RAX, R13, 32); // mov 32(%r13), %rax (len)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "cru_dequeue");
        self.mem_base(&[0x8B], RAX, R13, 40); // mov 40(%r13), %rax (senders)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "cru_none");
        self.mem_base(&[0x8B], RAX, R13, 56); // mov 56(%r13), %rax (empty_seq)
        self.rr(&[0x89], RAX, RBX); // mov %rax, %rbx (seq)
        if self.uses_cond_wait() {
            self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (box)
            self.mov_imm32_reg(RSI, 56); // offset of empty_cond
            self.rr(&[0x89], RBX, RDX); // mov %rbx, %rdx (expected seq, ignored)
            self.call_sym("ferra_futex_wait");
            self.jmp_local("cru_check");
        } else {
            self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
            self.call_sym("ferra_mutex_unlock");
            self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (box)
            self.mov_imm32_reg(RSI, 56); // offset of empty_seq
            self.rr(&[0x89], RBX, RDX); // mov %rbx, %rdx (expected seq)
            self.call_sym("ferra_futex_wait");
            self.jmp_local("cru_loop");
        }
        self.local("cru_dequeue");
        self.mem_base(&[0x8B], R15, R13, 16); // mov 16(%r13), %r15 (head node)
        self.mem_base(&[0x8B], R14, R15, 8); // mov 8(%r15), %r14 (v)
        self.mem_base(&[0x8B], RAX, R15, 0); // mov (%r15), %rax (next)
        self.mem_base(&[0x89], RAX, R13, 16); // mov %rax, 16(%r13) (head = next)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "cru_len");
        self.mem_base(&[0xC7], 0, R13, 24); // movq $0, 24(%r13) (tail = 0)
        self.u32(0);
        self.local("cru_len");
        self.mem_base(&[0x8B], RAX, R13, 32); // mov 32(%r13), %rax (len)
        self.reg_op(&[0xFF], 1, RAX); // dec %rax
        self.mem_base(&[0x89], RAX, R13, 32); // mov %rax, 32(%r13)
        if !self.uses_cond_wait() {
            self.mem_base(&[0x8B], RAX, R13, 64); // mov 64(%r13), %rax (full_seq)
            self.reg_op(&[0xFF], 0, RAX); // inc %rax
            self.mem_base(&[0x89], RAX, R13, 64); // mov %rax, 64(%r13)
        }
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (box)
        self.mov_imm32_reg(RSI, 64); // offset of full_seq / full_cond
        self.mov_imm32_reg(RDX, 1); // wake 1 sender
        self.call_sym("ferra_futex_wake");
        self.rr(&[0x89], R15, RDI); // mov %r15, %rdi (node)
        self.call_sym("ferra_free");
        self.rr(&[0x89], R14, RSI); // mov %r14, %rsi (payload = v)
        self.mov_imm32_reg(RDI, 1); // mov $1, %rdi (tag = Some)
        self.call_sym("ferra_enum_new");
        self.pop_reg(R15);
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(RBX);
        self.ret();
        self.local("cru_none");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (payload = 0)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag = None)
        self.call_sym("ferra_enum_new");
        self.pop_reg(R15);
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(RBX);
        self.ret();
    }

    /// v1.3: `ferra_channel_clone_sender(box in %rdi) -> %rax`:
    /// increment the sender count under the box lock and return
    /// the same box. No closed check: cloning after the receiver
    /// dropped is harmless — the later send panics as usual.
    /// The box stays in `%rdi` throughout (`ferra_mutex_lock` /
    /// `ferra_mutex_unlock` preserve it).
    fn emit_channel_clone_sender(&mut self) {
        self.sym("ferra_channel_clone_sender");
        self.call_sym("ferra_mutex_lock");
        self.mem_base(&[0x8B], RAX, RDI, 40); // mov 40(%rdi), %rax (senders)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_base(&[0x89], RAX, RDI, 40); // mov %rax, 40(%rdi)
        self.call_sym("ferra_mutex_unlock");
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax (return the box)
        self.ret();
    }

    /// v1.3: `ferra_channel_sender_drop(box in %rdi)`: decrement
    /// the sender count under the box lock; when the last sender
    /// drops, bump `empty_seq` and wake a blocked receiver; free
    /// the box when it also observes `senders == 0 && closed ==
    /// 1` (see docs/design/V1.3.md §5.2 for why the free is safe — a thread
    /// can only be inside the box while holding a live handle).
    /// A null pointer is a no-op (a moved-from sender slot is
    /// zeroed by its `Drop`).
    fn emit_channel_sender_drop(&mut self) {
        self.sym("ferra_channel_sender_drop");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JE, "csd_done");
        self.push_reg(RBX);
        self.rr(&[0x89], RDI, RBX); // mov %rdi, %rbx (box)
        self.rr(&[0x89], RBX, RDI); // mov %rbx, %rdi
        self.call_sym("ferra_mutex_lock");
        self.mem_base(&[0x8B], RAX, RBX, 40); // mov 40(%rbx), %rax (senders)
        self.reg_op(&[0xFF], 1, RAX); // dec %rax
        self.mem_base(&[0x89], RAX, RBX, 40); // mov %rax, 40(%rbx)
        // `dec` set the flags; the store above does not clobber
        // them, so `jne` still tests the decremented count.
        self.jcc_local(CC_JNE, "csd_unlock");
        // Last sender: bump `empty_seq` (a receiver may be
        // blocked in `recv`) — Linux only (on Windows/macOS offset 56
        // is a CONDITION_VARIABLE; see the send-side note).
        if !self.uses_cond_wait() {
            self.mem_base(&[0x8B], RAX, RBX, 56); // mov 56(%rbx), %rax (empty_seq)
            self.reg_op(&[0xFF], 0, RAX); // inc %rax
            self.mem_base(&[0x89], RAX, RBX, 56); // mov %rax, 56(%rbx)
        }
        self.mem_base(&[0x8B], RAX, RBX, 48); // mov 48(%rbx), %rax (closed)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "csd_free");
        // Closed == 0: unlock, wake the receiver, return.
        self.rr(&[0x89], RBX, RDI); // mov %rbx, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.rr(&[0x89], RBX, RDI); // mov %rbx, %rdi (box)
        self.mov_imm32_reg(RSI, 56); // offset of empty_seq / empty_cond
        self.mov_imm32_reg(RDX, 1); // wake 1 receiver
        self.call_sym("ferra_futex_wake");
        self.pop_reg(RBX);
        self.ret();
        // Closed == 1: unlock, wake, then free the box (no live
        // handle can still use it — see the doc comment above).
        self.local("csd_free");
        self.rr(&[0x89], RBX, RDI); // mov %rbx, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.rr(&[0x89], RBX, RDI); // mov %rbx, %rdi (box)
        self.mov_imm32_reg(RSI, 56); // offset of empty_seq / empty_cond
        self.mov_imm32_reg(RDX, 1); // wake 1 receiver
        self.call_sym("ferra_futex_wake");
        self.rr(&[0x89], RBX, RDI); // mov %rbx, %rdi
        self.call_sym("ferra_free");
        self.pop_reg(RBX);
        self.ret();
        // Not the last sender: just unlock.
        self.local("csd_unlock");
        self.rr(&[0x89], RBX, RDI); // mov %rbx, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.pop_reg(RBX);
        self.ret();
        self.local("csd_done");
        self.ret();
    }

    /// v1.3: `ferra_channel_receiver_drop(box in %rdi)`: set the
    /// box's `closed` flag, bump `full_seq`, wake ALL blocked
    /// senders (no further `recv` will ever happen, so waking one
    /// would hang the rest), and free the box when it also
    /// observes `senders == 0`. A null pointer is a no-op.
    fn emit_channel_receiver_drop(&mut self) {
        self.sym("ferra_channel_receiver_drop");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JE, "crd_done");
        self.push_reg(RBX);
        self.rr(&[0x89], RDI, RBX); // mov %rdi, %rbx (box)
        self.rr(&[0x89], RBX, RDI); // mov %rbx, %rdi
        self.call_sym("ferra_mutex_lock");
        self.mem_base(&[0xC7], 0, RBX, 48); // movq $1, 48(%rbx) (closed)
        self.u32(1);
        // Bump `full_seq` — Linux only (on Windows/macOS offset 64 is
        // a CONDITION_VARIABLE; see the send-side note).
        if !self.uses_cond_wait() {
            self.mem_base(&[0x8B], RAX, RBX, 64); // mov 64(%rbx), %rax (full_seq)
            self.reg_op(&[0xFF], 0, RAX); // inc %rax
            self.mem_base(&[0x89], RAX, RBX, 64); // mov %rax, 64(%rbx)
        }
        self.mem_base(&[0x8B], RAX, RBX, 40); // mov 40(%rbx), %rax (senders)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "crd_wake");
        // No senders left: unlock, wake all, then free the box.
        self.rr(&[0x89], RBX, RDI); // mov %rbx, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.rr(&[0x89], RBX, RDI); // mov %rbx, %rdi (box)
        self.mov_imm32_reg(RSI, 64); // offset of full_seq / full_cond
        self.mov_imm32_reg(RDX, 0x7fff_ffff); // wake all senders
        self.call_sym("ferra_futex_wake");
        self.rr(&[0x89], RBX, RDI); // mov %rbx, %rdi
        self.call_sym("ferra_free");
        self.pop_reg(RBX);
        self.ret();
        // Senders still live: unlock, wake all, return.
        self.local("crd_wake");
        self.rr(&[0x89], RBX, RDI); // mov %rbx, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.rr(&[0x89], RBX, RDI); // mov %rbx, %rdi (box)
        self.mov_imm32_reg(RSI, 64); // offset of full_seq / full_cond
        self.mov_imm32_reg(RDX, 0x7fff_ffff); // wake all senders
        self.call_sym("ferra_futex_wake");
        self.pop_reg(RBX);
        self.ret();
        self.local("crd_done");
        self.ret();
    }

    /// v3.2: `ferra_channel_try_send(box in %rdi, value in %rsi)
    /// -> %rax (0/1)`: enqueue `value` if the queue is not full,
    /// returning 1; return 0 at once (without consuming the value)
    /// when the queue is full. The enqueue path is the
    /// `ferra_channel_send` path, minus the wait; the closed
    /// check is the same (panic on a closed channel — the Q7
    /// rule, docs/design/V3.2.md §9). Unbounded boxes always have
    /// room (the node is allocated before the lock). Preserves
    /// rbx/r13/r14/r15 for the caller.
    fn emit_channel_try_send(&mut self) {
        self.sym("ferra_channel_try_send");
        self.push_reg(RBX);
        self.push_reg(R13);
        self.push_reg(R14);
        self.push_reg(R15);
        self.rr(&[0x89], RDI, R13); // mov %rdi, %r13 (box)
        self.rr(&[0x89], RSI, R14); // mov %rsi, %r14 (value)
        self.mem_base(&[0x8B], RAX, R13, 8); // mov 8(%r13), %rax (cap)
        self.imm8_reg(7, RAX, 0xFF); // cmp $-1, %rax
        self.jcc_local(CC_JE, "cts_unbounded");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_lock");
        self.mem_base(&[0x8B], RAX, R13, 48); // mov 48(%r13), %rax (closed)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "cts_closed");
        self.mem_base(&[0x8B], RAX, R13, 32); // mov 32(%r13), %rax (len)
        self.mem_base(&[0x8B], RCX, R13, 8); // mov 8(%r13), %rcx (cap)
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (len vs cap)
        self.jcc_local(CC_JAE, "cts_full");
        self.mem_base(&[0x8B], RAX, R13, 24); // mov 24(%r13), %rax (tail)
        self.mem_base(&[0x8B], RCX, R13, 8); // mov 8(%r13), %rcx (cap)
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.reg_op(&[0xF7], 6, RCX); // div %rcx (rdx = tail % cap)
        self.shift_imm8(4, RDX, 3); // shl $3, %rdx
        self.rr(&[0x01], R13, RDX); // add %r13, %rdx
        self.imm8_reg(0, RDX, 72); // add $72, %rdx (slot addr)
        self.mem_base(&[0x89], R14, RDX, 0); // mov %r14, (%rdx)
        self.mem_base(&[0x8B], RAX, R13, 24); // mov 24(%r13), %rax (tail)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_base(&[0x89], RAX, R13, 24); // mov %rax, 24(%r13)
        self.mem_base(&[0x8B], RAX, R13, 32); // mov 32(%r13), %rax (len)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_base(&[0x89], RAX, R13, 32); // mov %rax, 32(%r13)
        if !self.uses_cond_wait() {
            self.mem_base(&[0x8B], RAX, R13, 56); // mov 56(%r13), %rax (empty_seq)
            self.reg_op(&[0xFF], 0, RAX); // inc %rax
            self.mem_base(&[0x89], RAX, R13, 56); // mov %rax, 56(%r13)
        }
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (box)
        self.mov_imm32_reg(RSI, 56); // offset of empty_seq / empty_cond
        self.mov_imm32_reg(RDX, 1); // wake 1 receiver
        self.call_sym("ferra_futex_wake");
        self.mov_imm32_reg(RAX, 1); // return 1 (enqueued)
        self.pop_reg(R15);
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(RBX);
        self.ret();
        // Queue full: unlock and return 0 (the value is not consumed).
        self.local("cts_full");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (return 0)
        self.pop_reg(R15);
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(RBX);
        self.ret();
        // Closed: unlock, then panic (the panic exits the whole
        // process, so the saved registers need no restoring).
        self.local("cts_closed");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.jmp_code("ferra_panic_chan_closed");
        // Unbounded: allocate the node before the lock (see
        // `cs_unbounded`), then link it at the tail.
        self.local("cts_unbounded");
        self.mov_imm32_reg(RDI, 16); // node size
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.rr(&[0x89], RAX, R15); // mov %rax, %r15 (node)
        self.mem_base(&[0xC7], 0, R15, 0); // movq $0, (%r15) (next = 0)
        self.u32(0);
        self.mem_base(&[0x89], R14, R15, 8); // mov %r14, 8(%r15) (value)
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_lock");
        self.mem_base(&[0x8B], RAX, R13, 48); // mov 48(%r13), %rax (closed)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "cts_closed");
        self.mem_base(&[0x8B], RAX, R13, 24); // mov 24(%r13), %rax (tail)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "ctsu_empty");
        self.mem_base(&[0x89], R15, RAX, 0); // mov %r15, (%rax) (tail->next = node)
        self.jmp_local("ctsu_link");
        self.local("ctsu_empty");
        self.mem_base(&[0x89], R15, R13, 16); // mov %r15, 16(%r13) (head = node)
        self.local("ctsu_link");
        self.mem_base(&[0x89], R15, R13, 24); // mov %r15, 24(%r13) (tail = node)
        self.mem_base(&[0x8B], RAX, R13, 32); // mov 32(%r13), %rax (len)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_base(&[0x89], RAX, R13, 32); // mov %rax, 32(%r13)
        if !self.uses_cond_wait() {
            self.mem_base(&[0x8B], RAX, R13, 56); // mov 56(%r13), %rax (empty_seq)
            self.reg_op(&[0xFF], 0, RAX); // inc %rax
            self.mem_base(&[0x89], RAX, R13, 56); // mov %rax, 56(%r13)
        }
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (box)
        self.mov_imm32_reg(RSI, 56); // offset of empty_seq / empty_cond
        self.mov_imm32_reg(RDX, 1); // wake 1 receiver
        self.call_sym("ferra_futex_wake");
        self.mov_imm32_reg(RAX, 1); // return 1 (enqueued)
        self.pop_reg(R15);
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(RBX);
        self.ret();
    }

    /// v3.2: `ferra_channel_try_recv(box in %rdi) -> %rax`:
    /// dequeue a value at once (`Some(v)`) or return `None` when
    /// the queue is empty — no wait, and no close distinction
    /// (docs/design/V3.2.md §4.1). The dequeue paths are the
    /// `ferra_channel_recv` paths, minus the wait. Preserves
    /// rbx/r13/r14/r15 for the caller.
    fn emit_channel_try_recv(&mut self) {
        self.sym("ferra_channel_try_recv");
        self.push_reg(RBX);
        self.push_reg(R13);
        self.push_reg(R14);
        self.push_reg(R15);
        self.rr(&[0x89], RDI, R13); // mov %rdi, %r13 (box)
        self.mem_base(&[0x8B], RAX, R13, 8); // mov 8(%r13), %rax (cap)
        self.imm8_reg(7, RAX, 0xFF); // cmp $-1, %rax
        self.jcc_local(CC_JE, "ctr_unbounded");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_lock");
        self.mem_base(&[0x8B], RAX, R13, 32); // mov 32(%r13), %rax (len)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "ctr_dequeue");
        // Empty: unlock and return `None`.
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (payload = 0)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag = None)
        self.call_sym("ferra_enum_new");
        self.pop_reg(R15);
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(RBX);
        self.ret();
        self.local("ctr_dequeue");
        self.mem_base(&[0x8B], RAX, R13, 16); // mov 16(%r13), %rax (head)
        self.mem_base(&[0x8B], RCX, R13, 8); // mov 8(%r13), %rcx (cap)
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.reg_op(&[0xF7], 6, RCX); // div %rcx (rdx = head % cap)
        self.shift_imm8(4, RDX, 3); // shl $3, %rdx
        self.rr(&[0x01], R13, RDX); // add %r13, %rdx
        self.imm8_reg(0, RDX, 72); // add $72, %rdx (slot addr)
        self.mem_base(&[0x8B], R14, RDX, 0); // mov (%rdx), %r14 (v)
        self.mem_base(&[0xC7], 0, RDX, 0); // movq $0, (%rdx) (zero slot)
        self.u32(0);
        self.mem_base(&[0x8B], RAX, R13, 16); // mov 16(%r13), %rax (head)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_base(&[0x89], RAX, R13, 16); // mov %rax, 16(%r13)
        self.mem_base(&[0x8B], RAX, R13, 32); // mov 32(%r13), %rax (len)
        self.reg_op(&[0xFF], 1, RAX); // dec %rax
        self.mem_base(&[0x89], RAX, R13, 32); // mov %rax, 32(%r13)
        if !self.uses_cond_wait() {
            self.mem_base(&[0x8B], RAX, R13, 64); // mov 64(%r13), %rax (full_seq)
            self.reg_op(&[0xFF], 0, RAX); // inc %rax
            self.mem_base(&[0x89], RAX, R13, 64); // mov %rax, 64(%r13)
        }
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (box)
        self.mov_imm32_reg(RSI, 64); // offset of full_seq / full_cond
        self.mov_imm32_reg(RDX, 1); // wake 1 sender
        self.call_sym("ferra_futex_wake");
        self.rr(&[0x89], R14, RSI); // mov %r14, %rsi (payload = v)
        self.mov_imm32_reg(RDI, 1); // mov $1, %rdi (tag = Some)
        self.call_sym("ferra_enum_new");
        self.pop_reg(R15);
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(RBX);
        self.ret();
        // Unbounded dequeue: pop the head node (see `cru_dequeue`).
        self.local("ctr_unbounded");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_lock");
        self.mem_base(&[0x8B], RAX, R13, 32); // mov 32(%r13), %rax (len)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "ctru_dequeue");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (payload = 0)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag = None)
        self.call_sym("ferra_enum_new");
        self.pop_reg(R15);
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(RBX);
        self.ret();
        self.local("ctru_dequeue");
        self.mem_base(&[0x8B], R15, R13, 16); // mov 16(%r13), %r15 (head node)
        self.mem_base(&[0x8B], R14, R15, 8); // mov 8(%r15), %r14 (v)
        self.mem_base(&[0x8B], RAX, R15, 0); // mov (%r15), %rax (next)
        self.mem_base(&[0x89], RAX, R13, 16); // mov %rax, 16(%r13) (head = next)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "ctru_len");
        self.mem_base(&[0xC7], 0, R13, 24); // movq $0, 24(%r13) (tail = 0)
        self.u32(0);
        self.local("ctru_len");
        self.mem_base(&[0x8B], RAX, R13, 32); // mov 32(%r13), %rax (len)
        self.reg_op(&[0xFF], 1, RAX); // dec %rax
        self.mem_base(&[0x89], RAX, R13, 32); // mov %rax, 32(%r13)
        if !self.uses_cond_wait() {
            self.mem_base(&[0x8B], RAX, R13, 64); // mov 64(%r13), %rax (full_seq)
            self.reg_op(&[0xFF], 0, RAX); // inc %rax
            self.mem_base(&[0x89], RAX, R13, 64); // mov %rax, 64(%r13)
        }
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi (box)
        self.mov_imm32_reg(RSI, 64); // offset of full_seq / full_cond
        self.mov_imm32_reg(RDX, 1); // wake 1 sender
        self.call_sym("ferra_futex_wake");
        self.rr(&[0x89], R15, RDI); // mov %r15, %rdi (node)
        self.call_sym("ferra_free");
        self.rr(&[0x89], R14, RSI); // mov %r14, %rsi (payload = v)
        self.mov_imm32_reg(RDI, 1); // mov $1, %rdi (tag = Some)
        self.call_sym("ferra_enum_new");
        self.pop_reg(R15);
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(RBX);
        self.ret();
    }

    /// v3.2: `ferra_channel_new_unbounded() -> %rax`: allocate
    /// the 72-byte header only (no ring) with `cap = -1` as the
    /// unbounded marker (docs/design/V3.2.md §7.4). `head` /
    /// `tail` (offsets 16/24) are node pointers, initially 0.
    /// On macOS the words at offsets 56/64 hold POINTERS to
    /// heap-allocated `pthread_cond_t` objects, initialised here
    /// exactly as in `emit_channel_new`.
    fn emit_channel_new_unbounded(&mut self) {
        self.sym("ferra_channel_new_unbounded");
        self.push_reg(RBX);
        self.mov_imm32_reg(RDI, 72);
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0xC7], 0, RAX, 0); // movq $0, (%rax) (lock)
        self.u32(0);
        self.mov_imm64_reg(RCX, u64::MAX); // -1 (cap: unbounded)
        self.mem_base(&[0x89], RCX, RAX, 8); // mov %rcx, 8(%rax) (cap)
        self.mem_base(&[0xC7], 0, RAX, 16); // movq $0, 16(%rax) (head)
        self.u32(0);
        self.mem_base(&[0xC7], 0, RAX, 24); // movq $0, 24(%rax) (tail)
        self.u32(0);
        self.mem_base(&[0xC7], 0, RAX, 32); // movq $0, 32(%rax) (len)
        self.u32(0);
        self.mem_base(&[0xC7], 0, RAX, 40); // movq $1, 40(%rax) (senders)
        self.u32(1);
        self.mem_base(&[0xC7], 0, RAX, 48); // movq $0, 48(%rax) (closed)
        self.u32(0);
        self.mem_base(&[0xC7], 0, RAX, 56); // movq $0, 56(%rax) (empty_seq)
        self.u32(0);
        self.mem_base(&[0xC7], 0, RAX, 64); // movq $0, 64(%rax) (full_seq)
        self.u32(0);
        if self.is_macos() {
            self.push_reg(RAX); // save box
            self.push_reg(R12);
            self.push_reg(R13);
            self.mov_imm32_reg(RDI, 128);
            self.call_sym("ferra_alloc"); // empty cond
            self.rr(&[0x85], RAX, RAX);
            self.jcc_code(CC_JE, "ferra_panic_oom");
            self.rr(&[0x89], RAX, R12); // empty cond ptr
            self.mov_imm32_reg(RDI, 128);
            self.call_sym("ferra_alloc"); // full cond
            self.rr(&[0x85], RAX, RAX);
            self.jcc_code(CC_JE, "ferra_panic_oom");
            self.rr(&[0x89], RAX, R13); // full cond ptr
            self.rr(&[0x89], R12, RDI); // _pthread_cond_init(empty, NULL)
            self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (attr = NULL)
            self.mac_call("pthread_cond_init");
            self.rr(&[0x85], RAX, RAX);
            self.jcc_code(CC_JNE, "ferra_panic_oom"); // non-zero = failure
            self.rr(&[0x89], R13, RDI); // _pthread_cond_init(full, NULL)
            self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (attr = NULL)
            self.mac_call("pthread_cond_init");
            self.rr(&[0x85], RAX, RAX);
            self.jcc_code(CC_JNE, "ferra_panic_oom"); // non-zero = failure
            self.rr(&[0x89], R12, R8); // move the ptrs out before restoring
            self.rr(&[0x89], R13, R9);
            self.pop_reg(R13);
            self.pop_reg(R12);
            self.pop_reg(RAX); // box
            self.mem_base(&[0x89], R8, RAX, 56); // mov %r8, 56(%rax) (empty_cond)
            self.mem_base(&[0x89], R9, RAX, 64); // mov %r9, 64(%rax) (full_cond)
        }
        self.pop_reg(RBX);
        self.ret();
    }

    /// v3.2: `ferra_channel_select2(box1 in %rdi, box2 in %rsi)
    /// -> %rax (0/1)`: the ready receiver's index
    /// (docs/design/V3.2.md §4.2). Polls both boxes' `len` /
    /// `senders` under their locks and sleeps 1 ms between
    /// polls — a deliberate simplification, not a wait-set. A box
    /// is ready when `len > 0` (drain first) or `senders == 0`
    /// (closed and drained); box1 wins when both are ready.
    /// The helper never dequeues — the IR's `try_recv` on the
    /// chosen receiver does that. Preserves rbx/r13/r14.
    fn emit_channel_select2(&mut self) {
        self.sym("ferra_channel_select2");
        self.push_reg(RBX);
        self.push_reg(R13);
        self.push_reg(R14);
        self.rr(&[0x89], RDI, R13); // mov %rdi, %r13 (box1)
        self.rr(&[0x89], RSI, R14); // mov %rsi, %r14 (box2)
        self.local("cs2_loop");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_lock");
        self.mem_base(&[0x8B], RAX, R13, 32); // mov 32(%r13), %rax (len)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "cs2_ready1");
        self.mem_base(&[0x8B], RAX, R13, 40); // mov 40(%r13), %rax (senders)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "cs2_ready1");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.rr(&[0x89], R14, RDI); // mov %r14, %rdi
        self.call_sym("ferra_mutex_lock");
        self.mem_base(&[0x8B], RAX, R14, 32); // mov 32(%r14), %rax (len)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "cs2_ready2");
        self.mem_base(&[0x8B], RAX, R14, 40); // mov 40(%r14), %rax (senders)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "cs2_ready2");
        self.rr(&[0x89], R14, RDI); // mov %r14, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.mov_imm32_reg(RDI, 1); // sleep 1 ms between polls
        self.call_sym("ferra_thread_sleep");
        self.jmp_local("cs2_loop");
        self.local("cs2_ready1");
        self.rr(&[0x89], R13, RDI); // mov %r13, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (return 0)
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(RBX);
        self.ret();
        self.local("cs2_ready2");
        self.rr(&[0x89], R14, RDI); // mov %r14, %rdi
        self.call_sym("ferra_mutex_unlock");
        self.mov_imm32_reg(RAX, 1); // return 1
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(RBX);
        self.ret();
    }

    // ---------- `std::net` runtime (docs/design/NET.md §1) ----------
    //
    // Linux raw syscalls only (socket 41, connect 42, accept 43,
    // sendto 44, recvfrom 45, bind 49, listen 50, read 0, write 1,
    // close 3). Every helper returns a `Result` box (Ok tag 0,
    // Err tag 1) except `ferra_net_parse_addr`,
    // `ferra_net_sockaddr`, `ferra_net_put_u32` and
    // `ferra_utf8_validate`, which are plain leaf helpers, and
    // `ferra_net_close`, which is the `DropKind::NetSocket`
    // finaliser. `ferra_alloc` panics on OOM, so none of these
    // check for a null allocation.

    /// `std::net`: `push %rbp; mov %rsp, %rbp; sub $frame, %rsp`
    /// — the frame prologue of the socket helpers.
    fn emit_net_frame(&mut self, frame: u32) {
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.b(0x48);
        self.b(0x81);
        self.b(0xEC); // sub $frame, %rsp
        self.u32(frame);
    }

    /// `std::net`: build an `Err` `Result` box from the rodata
    /// string `label` and return from the current frame-based
    /// helper (`leave; ret`). The caller must have done any
    /// cleanup (close/free) first.
    fn emit_net_err(&mut self, label: &str) {
        self.lea_rip(RDI, label);
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (Err payload)
        self.mov_imm32_reg(RDI, 1); // mov $1, %rdi (tag 1 = Err)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
    }

    /// `std::net`: build an `Ok` `Result` box from the payload in
    /// `%rsi` and return from the current frame-based helper.
    fn emit_net_ok_ret(&mut self) {
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
    }

    /// `std::net`: build an `Ok(())` box (payload 0) and return
    /// from the current frame-based helper.
    fn emit_net_ok_unit_ret(&mut self) {
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (unit payload)
        self.emit_net_ok_ret();
    }

    /// v4.2: inline EAGAIN classification at a syscall error
    /// site. `%rax` = the negative syscall result; the socket
    /// box lives in the frame slot `box_slot`. If the result is
    /// not -11 (EAGAIN), execution falls through to the `done`
    /// label (the generic error path, which the caller writes
    /// next). On EAGAIN, the box's flags word (box+8) decides:
    /// bit 0 (nonblocking) jumps to `would_block`, bit
    /// `timeout_bit` (2 = read timeout, 4 = write timeout)
    /// jumps to `timed_out`; otherwise it falls through to the
    /// generic path. Clobbers `%rcx`, `%rdx`.
    fn emit_net_eagain(
        &mut self,
        box_slot: i32,
        timeout_bit: u32,
        done: &'static str,
        would_block: &'static str,
        timed_out: &'static str,
    ) {
        self.mov_imm32_reg(RCX, 0xFFFF_FFF5); // -11 (EAGAIN)
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax
        self.jcc_local(CC_JNE, done);
        self.mem_rbp(&[0x8B], RCX, box_slot); // mov box_slot(%rbp), %rcx (box)
        self.mem_base(&[0x8B], RDX, RCX, 8); // mov 8(%rcx), %rdx (flags)
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x85], RCX, RDX); // test $1, %rdx (nonblocking?)
        self.jcc_local(CC_JNE, would_block);
        self.mov_imm32_reg(RCX, timeout_bit);
        self.rr(&[0x85], RCX, RDX); // test $bit, %rdx (timeout set?)
        self.jcc_local(CC_JNE, timed_out);
        self.local(done);
    }

    /// `std::net`: `ferra_net_parse_addr(str in %rdi, out in
    /// %rsi) -> %rax` = address family (0 = failure, 1 = IPv4,
    /// 2 = IPv6). `out` is a 24-byte caller buffer: bytes
    /// [0..16] hold the address (IPv4: 4 bytes in memory order
    /// — o1 | o2<<8 | o3<<16 | o4<<24, so a plain u32 store
    /// yields network-order bytes — the rest zero; IPv6: 16
    /// bytes network order) and bytes [16..24] hold the port
    /// (host order). Accepts `"a.b.c.d:port"`,
    /// `"localhost:port"` (by string comparison, = 127.0.0.1)
    /// and `"[ipv6]:port"` (the bracketed form dispatches to
    /// `ferra_net_parse_addr6`); no DNS. Pure register code
    /// except the v6 call: no stack use, caller-saved registers
    /// only (`%r11` holds `out` across the v4 path). On failure
    /// `out` is garbage — callers must check `%rax` first.
    fn emit_net_parse_addr(&mut self) {
        self.sym("ferra_net_parse_addr");
        // %rdi = str, %rsi = out. A '[' first byte means IPv6.
        self.mem_base(&[0x8B], R10, RDI, -8); // mov -8(%rdi), %r10 (len)
        self.rr(&[0x85], R10, R10); // test %r10, %r10
        self.jcc_local(CC_JE, "pa_fail");
        self.mem_base(&[0x0F, 0xB6], RCX, RDI, 0); // movzbq (%rdi), %rcx
        self.mov_imm32_reg(RDX, 0x5B); // '['
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JE, "pa_v6");
        self.rr(&[0x89], RSI, R11); // mov %rsi, %r11 (out)
        self.rr(&[0x89], RDI, RSI); // mov %rdi, %rsi (str)
        // %rsi = string pointer, %r10 = length, %rax = index,
        // %rdi = ip accumulator, %r8 = current value, %r9 =
        // digit count, %rdx = octet index (then port).
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (i = 0)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (ip = 0)
        // "localhost" fast path: len >= 10, first 8 bytes
        // "localho", byte 8 == 't', byte 9 == ':'.
        self.mov_imm32_reg(RCX, 10);
        self.rr(&[0x39], RCX, R10); // cmp %rcx, %r10 (len vs 10)
        self.jcc_local(CC_JB, "pa_ipv4");
        self.mem_base(&[0x8B], R8, RSI, 0); // mov (%rsi), %r8
        self.mov_imm64_reg(RCX, 0x736F_686C_6163_6F6C); // "localho"
        self.rr(&[0x39], RCX, R8); // cmp %rcx, %r8
        self.jcc_local(CC_JNE, "pa_ipv4");
        self.mem_base(&[0x0F, 0xB6], RCX, RSI, 8); // movzbq 8(%rsi), %rcx
        self.mov_imm32_reg(RDX, 0x74); // 't'
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JNE, "pa_ipv4");
        self.mem_base(&[0x0F, 0xB6], RCX, RSI, 9); // movzbq 9(%rsi), %rcx
        self.mov_imm32_reg(RDX, 0x3A); // ':'
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JNE, "pa_ipv4");
        // Matched: ip = 127.0.0.1 (memory order), i = 10.
        self.mov_imm32_reg(RDI, 0x0100_007F);
        self.mov_imm32_reg(RAX, 10); // mov $10, %rax (i)
        self.jmp_local("pa_port");
        // IPv4: four dot-separated octets, then ':'.
        self.local("pa_ipv4");
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx (octet index = 0)
        self.local("pa_octet");
        self.mov_imm32_reg(R8, 0); // val = 0
        self.mov_imm32_reg(R9, 0); // digits = 0
        self.local("pa_digit");
        self.rr(&[0x39], R10, RAX); // cmp %r10, %rax (i vs len)
        self.jcc_local(CC_JAE, "pa_octet_end");
        self.bytes(&[0x48, 0x0F, 0xB6, 0x0C, 0x06]); // movzbq (%rsi,%rax), %rcx
        // Immediate compares: the constants fit in a sign-extended
        // imm8, and %rdx (the octet index) must survive the loop.
        self.imm8_reg(7, RCX, 0x30); // cmp $'0', %rcx
        self.jcc_local(CC_JB, "pa_octet_end");
        self.imm8_reg(7, RCX, 0x39); // cmp $'9', %rcx
        self.jcc_local(CC_JA, "pa_octet_end");
        // val = val * 10 + (c - '0'). No scratch register is
        // free here (%rdx is the octet index), so `lea` does
        // the multiply: val * 5, then double, then add the digit.
        self.imm8_reg(5, RCX, 0x30); // sub $'0', %rcx
        self.bytes(&[0x4F, 0x8D, 0x04, 0x80]); // lea (%r8,%r8,4), %r8 (val * 5)
        self.rr(&[0x01], R8, R8); // add %r8, %r8 (val * 10)
        self.rr(&[0x01], RCX, R8); // add %rcx, %r8 (+ digit)
        self.reg_op(&[0xFF], 0, R9); // inc %r9 (digits)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (i)
        self.mov_imm32_reg(RCX, 3);
        self.rr(&[0x39], RCX, R9); // cmp %rcx, %r9 (digits vs 3)
        self.jcc_local(CC_JA, "pa_fail");
        self.jmp_local("pa_digit");
        self.local("pa_octet_end");
        // Empty octet, or an octet over 255: fail.
        self.rr(&[0x85], R9, R9); // test %r9, %r9 (digits)
        self.jcc_local(CC_JE, "pa_fail");
        self.mov_imm32_reg(RCX, 255);
        self.rr(&[0x39], RCX, R8); // cmp %rcx, %r8 (val vs 255)
        self.jcc_local(CC_JA, "pa_fail");
        // ip |= val << (8 * octet_index).
        self.rr(&[0x89], RDX, RCX); // mov %rdx, %rcx (octet index)
        self.shift_imm8(4, RCX, 3); // shl $3, %rcx (bits)
        self.shift_cl(4, R8); // shl %cl, %r8
        self.rr(&[0x09], R8, RDI); // or %r8, %rdi (ip)
        // Last octet? Then expect ':'; otherwise expect '.'.
        self.mov_imm32_reg(RCX, 3);
        self.rr(&[0x39], RCX, RDX); // cmp %rcx, %rdx (index vs 3)
        self.jcc_local(CC_JE, "pa_colon");
        self.rr(&[0x39], R10, RAX); // cmp %r10, %rax (i vs len)
        self.jcc_local(CC_JAE, "pa_fail");
        self.bytes(&[0x48, 0x0F, 0xB6, 0x0C, 0x06]); // movzbq (%rsi,%rax), %rcx
        self.mov_imm32_reg(R8, 0x2E); // '.'
        self.rr(&[0x39], R8, RCX); // cmp %r8, %rcx
        self.jcc_local(CC_JNE, "pa_fail");
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (skip '.')
        self.reg_op(&[0xFF], 0, RDX); // inc %rdx (octet index)
        self.jmp_local("pa_octet");
        self.local("pa_colon");
        self.rr(&[0x39], R10, RAX); // cmp %r10, %rax (i vs len)
        self.jcc_local(CC_JAE, "pa_fail");
        self.bytes(&[0x48, 0x0F, 0xB6, 0x0C, 0x06]); // movzbq (%rsi,%rax), %rcx
        self.mov_imm32_reg(R8, 0x3A); // ':'
        self.rr(&[0x39], R8, RCX); // cmp %r8, %rcx
        self.jcc_local(CC_JNE, "pa_fail");
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (skip ':')
        // Port: 1-5 digits, must reach the end, <= 65535.
        self.local("pa_port");
        self.mov_imm32_reg(R8, 0); // port value = 0
        self.mov_imm32_reg(R9, 0); // digits = 0
        self.local("pa_pdigit");
        self.rr(&[0x39], R10, RAX); // cmp %r10, %rax (i vs len)
        self.jcc_local(CC_JAE, "pa_port_end");
        self.bytes(&[0x48, 0x0F, 0xB6, 0x0C, 0x06]); // movzbq (%rsi,%rax), %rcx
        self.mov_imm32_reg(RDX, 0x30); // '0'
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JB, "pa_fail");
        self.mov_imm32_reg(RDX, 0x39); // '9'
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JA, "pa_fail");
        self.imm8_reg(5, RCX, 0x30); // sub $'0', %rcx
        self.rr(&[0x89], R8, RDX); // mov %r8, %rdx (val)
        self.shift_imm8(4, RDX, 3); // shl $3, %rdx (val * 8)
        self.shift_imm8(4, R8, 1); // shl $1, %r8 (val * 2)
        self.rr(&[0x01], RDX, R8); // add %rdx, %r8 (val * 10)
        self.rr(&[0x01], RCX, R8); // add %rcx, %r8 (+ digit)
        self.reg_op(&[0xFF], 0, R9); // inc %r9 (digits)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (i)
        self.mov_imm32_reg(RCX, 5);
        self.rr(&[0x39], RCX, R9); // cmp %rcx, %r9 (digits vs 5)
        self.jcc_local(CC_JA, "pa_fail");
        self.jmp_local("pa_pdigit");
        self.local("pa_port_end");
        self.rr(&[0x85], R9, R9); // test %r9, %r9 (digits)
        self.jcc_local(CC_JE, "pa_fail");
        self.rr(&[0x39], R10, RAX); // cmp %r10, %rax (i vs len)
        self.jcc_local(CC_JNE, "pa_fail"); // trailing garbage
        self.mov_imm32_reg(RCX, 65535);
        self.rr(&[0x39], RCX, R8); // cmp %rcx, %r8 (port vs 65535)
        self.jcc_local(CC_JA, "pa_fail");
        // Success: store ip + port into out, return family 1.
        self.bytes(&[0x41, 0x89, 0x3B]); // mov %edi, (%r11) (ip)
        self.mem_base(&[0x89], R8, R11, 16); // mov %r8, 16(%r11) (port)
        self.mov_imm32_reg(RAX, 1); // family = 1 (IPv4)
        self.ret();
        self.local("pa_v6");
        self.call_sym("ferra_net_parse_addr6");
        self.ret();
        self.local("pa_fail");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (family = 0)
        self.ret();
    }

    /// v4.2: `ferra_net_parse_addr6(str in %rdi, out in %rsi)
    /// -> %rax` (0 = failure, 2 = IPv6). Parses
    /// `"[ipv6]:port"`: up to 8 hex groups (1-4 digits each),
    /// one `::` compression, an embedded IPv4 tail, then `]`
    /// and a decimal port (1-5 digits, <= 65535, end of string).
    /// Writes the 16 address bytes (network order) to
    /// `out[0..16]` and the port to `out[16..24]`. Leaf, no
    /// calls; `%rbx` (digit count / saved index) is the one
    /// callee-saved register used (pushed at entry). Registers:
    /// `%r10` = len, `%rax` = index, `%r8` = groups stored,
    /// `%r9` = compression position (-1 = none), `%r11` = last
    /// group value, `%rcx`/`%rdx` = scratch.
    fn emit_net_parse_addr6(&mut self) {
        self.sym("ferra_net_parse_addr6");
        // Zero the address bytes first (the `::` gap stays zero).
        self.mem_base(&[0xC7], 0, RSI, 0); // movq $0, (%rsi)
        self.u32(0);
        self.mem_base(&[0xC7], 0, RSI, 8); // movq $0, 8(%rsi)
        self.u32(0);
        self.push_reg(RBX);
        self.mem_base(&[0x8B], R10, RDI, -8); // mov -8(%rdi), %r10 (len)
        self.mov_imm32_reg(RAX, 1); // i = 1 (past '[')
        self.mov_imm32_reg(R8, 0); // groups = 0
        self.mov_imm32_reg(R9, 0xFFFF_FFFF); // compress = -1
        // A leading "::" (compress at 0, i = 3).
        self.mov_imm32_reg(RCX, 2);
        self.rr(&[0x39], RCX, R10); // cmp %rcx, %r10 (len vs 2)
        self.jcc_local(CC_JBE, "p6_loop");
        self.mem_base(&[0x0F, 0xB6], RCX, RDI, 1); // movzbq 1(%rdi), %rcx
        self.mov_imm32_reg(RDX, 0x3A); // ':'
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JNE, "p6_loop");
        self.mem_base(&[0x0F, 0xB6], RCX, RDI, 2); // movzbq 2(%rdi), %rcx
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx (':')
        self.jcc_local(CC_JNE, "p6_loop");
        self.mov_imm32_reg(R9, 0); // compress = 0
        self.mov_imm32_reg(RAX, 3); // i = 3
        self.local("p6_loop");
        self.rr(&[0x39], R10, RAX); // cmp %r10, %rax (i vs len)
        self.jcc_local(CC_JAE, "p6_fail");
        self.bytes(&[0x48, 0x0F, 0xB6, 0x0C, 0x07]); // movzbq (%rdi,%rax), %rcx
        self.mov_imm32_reg(RDX, 0x5D); // ']'
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JE, "p6_bracket");
        // Parse one hex group: value in %r11, digits in %rbx.
        self.mov_imm32_reg(R11, 0); // value = 0
        self.mov_imm32_reg(RBX, 0); // digits = 0
        self.local("p6_hex");
        self.rr(&[0x39], R10, RAX); // cmp %r10, %rax (i vs len)
        self.jcc_local(CC_JAE, "p6_hex_end");
        self.bytes(&[0x48, 0x0F, 0xB6, 0x0C, 0x07]); // movzbq (%rdi,%rax), %rcx
        self.rr(&[0x89], RCX, RDX); // mov %rcx, %rdx
        self.imm8_reg(1, RDX, 0x20); // or $0x20, %rdx (fold case)
        self.imm8_reg(7, RDX, 0x30); // cmp $'0', %rdx
        self.jcc_local(CC_JB, "p6_hex_end");
        self.imm8_reg(7, RDX, 0x39); // cmp $'9', %rdx
        self.jcc_local(CC_JBE, "p6_hex_num");
        self.imm8_reg(7, RDX, 0x61); // cmp $'a', %rdx
        self.jcc_local(CC_JB, "p6_hex_end");
        self.imm8_reg(7, RDX, 0x66); // cmp $'f', %rdx
        self.jcc_local(CC_JA, "p6_hex_end");
        self.imm8_reg(5, RDX, 0x61); // sub $'a', %rdx
        self.imm8_reg(0, RDX, 10); // add $10, %rdx
        self.jmp_local("p6_hex_acc");
        self.local("p6_hex_num");
        self.imm8_reg(5, RDX, 0x30); // sub $'0', %rdx
        self.local("p6_hex_acc");
        self.shift_imm8(4, R11, 4); // shl $4, %r11 (value *= 16)
        self.rr(&[0x01], RDX, R11); // add %rdx, %r11 (+ digit)
        self.reg_op(&[0xFF], 0, RBX); // inc %rbx (digits)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (i)
        self.imm8_reg(7, RBX, 4); // cmp $4, %rbx
        self.jcc_local(CC_JA, "p6_fail");
        self.jmp_local("p6_hex");
        self.local("p6_hex_end");
        self.rr(&[0x85], RBX, RBX); // test %rbx, %rbx (digits)
        self.jcc_local(CC_JE, "p6_fail");
        // Store the group big-endian (network order): copy the
        // value to %rdx, byteswap it there, store %dx. %r11
        // keeps the raw value (the embedded-IPv4 check below
        // needs it).
        self.rr(&[0x89], R8, RCX); // mov %r8, %rcx (groups)
        self.shift_imm8(4, RCX, 1); // shl $1, %rcx (byte offset)
        self.rr(&[0x01], RSI, RCX); // add %rsi, %rcx (addr)
        self.rr(&[0x89], R11, RDX); // mov %r11, %rdx (value)
        self.bytes(&[0x66, 0xC1, 0xC2, 0x08]); // rol $8, %dx
        self.bytes(&[0x66, 0x89, 0x11]); // mov %dx, (%rcx)
        self.reg_op(&[0xFF], 0, R8); // inc %r8 (groups)
        // What follows the group?
        self.rr(&[0x39], R10, RAX); // cmp %r10, %rax (i vs len)
        self.jcc_local(CC_JAE, "p6_fail");
        self.bytes(&[0x48, 0x0F, 0xB6, 0x0C, 0x07]); // movzbq (%rdi,%rax), %rcx
        self.mov_imm32_reg(RDX, 0x3A); // ':'
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JE, "p6_colon");
        self.mov_imm32_reg(RDX, 0x2E); // '.'
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JE, "p6_v4");
        self.mov_imm32_reg(RDX, 0x5D); // ']'
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JE, "p6_bracket");
        self.jmp_local("p6_fail");
        self.local("p6_colon");
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (past ':')
        self.rr(&[0x39], R10, RAX); // cmp %r10, %rax (i vs len)
        self.jcc_local(CC_JAE, "p6_fail");
        self.bytes(&[0x48, 0x0F, 0xB6, 0x0C, 0x07]); // movzbq (%rdi,%rax), %rcx
        self.mov_imm32_reg(RDX, 0x3A); // ':'
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JNE, "p6_loop");
        // A second ':' — the compression point (only once).
        self.rr(&[0x85], R9, R9); // test %r9, %r9 (compress)
        self.jcc_local(CC_JNS, "p6_fail");
        self.rr(&[0x89], R8, R9); // mov %r8, %r9 (compress = groups)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (past ':')
        self.jmp_local("p6_loop");
        // Embedded IPv4 tail: the last group is octet 1.
        self.local("p6_v4");
        self.mov_imm32_reg(RCX, 255);
        self.rr(&[0x39], RCX, R11); // cmp %rcx, %r11 (value vs 255)
        self.jcc_local(CC_JA, "p6_fail");
        // Byte address of the tail: out + 2*(groups-1).
        self.rr(&[0x89], R8, RCX); // mov %r8, %rcx (groups)
        self.reg_op(&[0xFF], 1, RCX); // dec %rcx
        self.shift_imm8(4, RCX, 1); // shl $1, %rcx
        self.rr(&[0x01], RSI, RCX); // add %rsi, %rcx (addr)
        self.bytes(&[0x44, 0x88, 0x19]); // mov %r11b, (%rcx) (octet 1)
        self.reg_op(&[0xFF], 0, RCX); // inc %rcx (addr++)
        // Keep the write pointer in %r11: the digit loop below
        // clobbers %rcx. %r11's group value is spent.
        self.rr(&[0x89], RCX, R11); // mov %rcx, %r11 (write ptr)
        self.push_reg(R9); // save compress (digit counter below)
        self.mov_imm32_reg(RBX, 3); // 3 octets left
        self.local("p6_v4_octet");
        self.rr(&[0x39], R10, RAX); // cmp %r10, %rax (i vs len)
        self.jcc_local(CC_JAE, "p6_v4_fail");
        self.bytes(&[0x48, 0x0F, 0xB6, 0x14, 0x07]); // movzbq (%rdi,%rax), %rdx
        self.mov_imm32_reg(RCX, 0x2E); // '.'
        self.rr(&[0x39], RCX, RDX); // cmp %rcx, %rdx
        self.jcc_local(CC_JNE, "p6_v4_fail");
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (past '.')
        self.mov_imm32_reg(RDX, 0); // value = 0
        self.mov_imm32_reg(R9, 0); // digits = 0
        self.local("p6_v4_digit");
        self.rr(&[0x39], R10, RAX); // cmp %r10, %rax (i vs len)
        self.jcc_local(CC_JAE, "p6_v4_dend");
        self.bytes(&[0x48, 0x0F, 0xB6, 0x0C, 0x07]); // movzbq (%rdi,%rax), %rcx
        self.imm8_reg(7, RCX, 0x30); // cmp $'0', %rcx
        self.jcc_local(CC_JB, "p6_v4_dend");
        self.imm8_reg(7, RCX, 0x39); // cmp $'9', %rcx
        self.jcc_local(CC_JA, "p6_v4_dend");
        self.imm8_reg(5, RCX, 0x30); // sub $'0', %rcx
        self.bytes(&[0x48, 0x8D, 0x14, 0x92]); // lea (%rdx,%rdx,4), %rdx
        self.rr(&[0x01], RDX, RDX); // add %rdx, %rdx (value *= 10)
        self.rr(&[0x01], RCX, RDX); // add %rcx, %rdx (+ digit)
        self.reg_op(&[0xFF], 0, R9); // inc %r9 (digits)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (i)
        self.imm8_reg(7, R9, 3); // cmp $3, %r9
        self.jcc_local(CC_JA, "p6_v4_fail");
        self.jmp_local("p6_v4_digit");
        self.local("p6_v4_dend");
        self.rr(&[0x85], R9, R9); // test %r9, %r9 (digits)
        self.jcc_local(CC_JE, "p6_v4_fail");
        self.mov_imm32_reg(RCX, 255);
        self.rr(&[0x39], RCX, RDX); // cmp %rcx, %rdx (value vs 255)
        self.jcc_local(CC_JA, "p6_v4_fail");
        // Store the octet byte at the write pointer in %r11.
        self.bytes(&[0x41, 0x88, 0x13]); // mov %dl, (%r11)
        self.reg_op(&[0xFF], 0, R11); // inc %r11 (write ptr++)
        self.reg_op(&[0xFF], 1, RBX); // dec %rbx (remaining)
        self.jcc_local(CC_JNE, "p6_v4_octet");
        self.pop_reg(R9); // restore compress
        self.reg_op(&[0xFF], 0, R8); // inc %r8 (groups: v4 tail = 2 groups)
        self.rr(&[0x39], R10, RAX); // cmp %r10, %rax (i vs len)
        self.jcc_local(CC_JAE, "p6_fail");
        self.bytes(&[0x48, 0x0F, 0xB6, 0x0C, 0x07]); // movzbq (%rdi,%rax), %rcx
        self.mov_imm32_reg(RDX, 0x5D); // ']'
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JNE, "p6_fail");
        self.jmp_local("p6_bracket");
        self.local("p6_v4_fail");
        self.pop_reg(R9); // restore compress
        self.jmp_local("p6_fail");
        // ']' reached: validate group counts, shift the tail
        // when compressed, then parse the port.
        self.local("p6_bracket");
        self.rr(&[0x89], RAX, RBX); // mov %rax, %rbx (save i)
        self.rr(&[0x85], R9, R9); // test %r9, %r9 (compress)
        self.jcc_local(CC_JS, "p6_nocompress");
        self.mov_imm32_reg(RCX, 7);
        self.rr(&[0x39], RCX, R8); // cmp %rcx, %r8 (groups vs 7)
        self.jcc_local(CC_JA, "p6_fail");
        self.rr(&[0x89], R8, RCX); // mov %r8, %rcx (groups)
        self.rr(&[0x2B], RCX, R9); // sub %r9, %rcx (tail groups)
        self.rr(&[0x85], RCX, RCX); // test %rcx, %rcx (tail)
        self.jcc_local(CC_JE, "p6_zero");
        // Copy 2*tail bytes backwards: src = out + 2*groups,
        // dst = out + 16.
        self.shift_imm8(4, RCX, 1); // shl $1, %rcx (byte count)
        self.rr(&[0x89], R8, RDX); // mov %r8, %rdx (groups)
        self.shift_imm8(4, RDX, 1); // shl $1, %rdx
        self.rr(&[0x01], RSI, RDX); // add %rsi, %rdx (src end)
        self.rr(&[0x89], RSI, R11); // mov %rsi, %r11 (dst end)
        self.imm8_reg(0, R11, 16); // add $16, %r11
        self.local("p6_copy");
        self.reg_op(&[0xFF], 1, RDX); // dec %rdx (src--)
        self.reg_op(&[0xFF], 1, R11); // dec %r11 (dst--)
        self.bytes(&[0x48, 0x0F, 0xB6, 0x02]); // movzbq (%rdx), %rax
        self.bytes(&[0x41, 0x88, 0x03]); // mov %al, (%r11)
        self.reg_op(&[0xFF], 1, RCX); // dec %rcx (count--)
        self.jcc_local(CC_JNE, "p6_copy");
        self.local("p6_zero");
        // Zero out[2*compress .. 16-2*tail].
        self.rr(&[0x89], R9, RCX); // mov %r9, %rcx (compress)
        self.shift_imm8(4, RCX, 1); // shl $1, %rcx
        self.rr(&[0x01], RSI, RCX); // add %rsi, %rcx (ptr)
        self.mov_imm32_reg(RDX, 8);
        self.rr(&[0x2B], RDX, R8); // sub %r8, %rdx (8 - groups)
        self.shift_imm8(4, RDX, 1); // shl $1, %rdx (count)
        self.local("p6_zloop");
        self.rr(&[0x85], RDX, RDX); // test %rdx, %rdx
        self.jcc_local(CC_JE, "p6_port");
        self.bytes(&[0xC6, 0x01, 0x00]); // movb $0, (%rcx)
        self.reg_op(&[0xFF], 0, RCX); // inc %rcx
        self.reg_op(&[0xFF], 1, RDX); // dec %rdx
        self.jmp_local("p6_zloop");
        self.local("p6_nocompress");
        self.mov_imm32_reg(RCX, 8);
        self.rr(&[0x39], RCX, R8); // cmp %rcx, %r8 (groups vs 8)
        self.jcc_local(CC_JNE, "p6_fail");
        self.local("p6_port");
        self.rr(&[0x89], RBX, RAX); // mov %rbx, %rax (restore i)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (past ']')
        self.rr(&[0x39], R10, RAX); // cmp %r10, %rax (i vs len)
        self.jcc_local(CC_JAE, "p6_fail");
        self.bytes(&[0x48, 0x0F, 0xB6, 0x0C, 0x07]); // movzbq (%rdi,%rax), %rcx
        self.mov_imm32_reg(RDX, 0x3A); // ':'
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JNE, "p6_fail");
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (past ':')
        self.mov_imm32_reg(R8, 0); // port = 0
        self.mov_imm32_reg(R9, 0); // digits = 0
        self.local("p6_pdigit");
        self.rr(&[0x39], R10, RAX); // cmp %r10, %rax (i vs len)
        self.jcc_local(CC_JAE, "p6_pend");
        self.bytes(&[0x48, 0x0F, 0xB6, 0x0C, 0x07]); // movzbq (%rdi,%rax), %rcx
        self.imm8_reg(7, RCX, 0x30); // cmp $'0', %rcx
        self.jcc_local(CC_JB, "p6_pend");
        self.imm8_reg(7, RCX, 0x39); // cmp $'9', %rcx
        self.jcc_local(CC_JA, "p6_pend");
        self.imm8_reg(5, RCX, 0x30); // sub $'0', %rcx
        self.bytes(&[0x4F, 0x8D, 0x04, 0x80]); // lea (%r8,%r8,4), %r8
        self.rr(&[0x01], R8, R8); // add %r8, %r8 (value *= 10)
        self.rr(&[0x01], RCX, R8); // add %rcx, %r8 (+ digit)
        self.reg_op(&[0xFF], 0, R9); // inc %r9 (digits)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (i)
        self.imm8_reg(7, R9, 5); // cmp $5, %r9
        self.jcc_local(CC_JA, "p6_fail");
        self.jmp_local("p6_pdigit");
        self.local("p6_pend");
        self.rr(&[0x85], R9, R9); // test %r9, %r9 (digits)
        self.jcc_local(CC_JE, "p6_fail");
        self.rr(&[0x39], R10, RAX); // cmp %r10, %rax (i vs len)
        self.jcc_local(CC_JNE, "p6_fail");
        self.mov_imm32_reg(RCX, 65535);
        self.rr(&[0x39], RCX, R8); // cmp %rcx, %r8 (port vs 65535)
        self.jcc_local(CC_JA, "p6_fail");
        self.mem_base(&[0x89], R8, RSI, 16); // mov %r8, 16(%rsi) (port)
        self.mov_imm32_reg(RAX, 2); // family = 2 (IPv6)
        self.pop_reg(RBX);
        self.ret();
        self.local("p6_fail");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (family = 0)
        self.pop_reg(RBX);
        self.ret();
    }

    /// `std::net`: `ferra_net_sockaddr(ip in %rdi, port in %rsi,
    /// dst in %rdx)` — fill a 16-byte `sockaddr_in` at `dst`
    /// (family AF_INET, port in network order, address bytes,
    /// `sin_zero` cleared). Leaf, no calls.
    fn emit_net_sockaddr(&mut self) {
        self.sym("ferra_net_sockaddr");
        self.bytes(&[0x66, 0xC7, 0x02, 0x02, 0x00]); // movw $2, (%rdx) (AF_INET)
        self.rr(&[0x89], RSI, RAX); // mov %rsi, %rax (port)
        self.bytes(&[0x66, 0xC1, 0xC0, 0x08]); // rol $8, %ax (host -> network order)
        self.bytes(&[0x66, 0x89, 0x42, 0x02]); // movw %ax, 2(%rdx) (sin_port)
        self.rr(&[0x89], RDI, RCX); // mov %rdi, %rcx (ip)
        self.bytes(&[0x89, 0x4A, 0x04]); // mov %ecx, 4(%rdx) (sin_addr)
        self.mem_base(&[0xC7], 0, RDX, 8); // movq $0, 8(%rdx) (sin_zero)
        self.u32(0);
        self.ret();
    }

    /// v4.2: `ferra_net_sockaddr6(addr in %rdi, port in %rsi,
    /// dst in %rdx)`: build a 28-byte `sockaddr_in6` at `dst`
    /// (family 10, port network order, flowinfo 0, the 16
    /// address bytes from `addr`, scope id 0). No return value.
    fn emit_net_sockaddr6(&mut self) {
        self.sym("ferra_net_sockaddr6");
        // AF_INET6 is 10 on Linux, 23 on Windows; the rest of
        // the 28-byte layout (port, flowinfo, address, scope)
        // is identical (docs/design/NET.md §1.9).
        if self.is_windows() {
            self.bytes(&[0x66, 0xC7, 0x02, 0x17, 0x00]); // movw $23, (%rdx)
        } else {
            self.bytes(&[0x66, 0xC7, 0x02, 0x0A, 0x00]); // movw $10, (%rdx)
        }
        // Port: network order via rol $8 on the low 16 bits.
        self.mov_imm32_reg(RCX, 0);
        self.rr(&[0x89], RSI, RCX); // mov %rsi, %rcx (port)
        self.bytes(&[0x66, 0xC1, 0xC1, 0x08]); // rol $8, %cx
        self.bytes(&[0x66, 0x89, 0x4A, 0x02]); // mov %cx, 2(%rdx)
        self.mov_imm32_reg(RCX, 0);
        self.mem_base(&[0x89], RCX, RDX, 4); // mov %rcx, 4(%rdx) (flowinfo)
        // Copy the 16 address bytes (two 8-byte moves).
        self.mem_base(&[0x8B], RCX, RDI, 0); // mov (%rdi), %rcx
        self.mem_base(&[0x89], RCX, RDX, 8); // mov %rcx, 8(%rdx)
        self.mem_base(&[0x8B], RCX, RDI, 8); // mov 8(%rdi), %rcx
        self.mem_base(&[0x89], RCX, RDX, 16); // mov %rcx, 16(%rdx)
        self.mov_imm32_reg(RCX, 0);
        self.mem_base(&[0x89], RCX, RDX, 24); // mov %rcx, 24(%rdx) (scope)
        self.ret();
    }

    /// v4.2: `ferra_net_put_ipv6(addr in %rdi, dst in %rsi)
    /// -> %rax` = end pointer (one past the last byte written).
    /// Writes the shortest RFC 5952 form of the 16 address
    /// bytes (no brackets): the longest run of zero groups is
    /// compressed to `::` (leftmost on a tie, a single zero
    /// group is not compressed), other groups print as
    /// lowercase hex without leading zeros. Leaf, no calls;
    /// `%rbx`/`%r12` (pushed callee-saved) hold the best run
    /// and the group index. Registers: `%r10` = emitted flag,
    /// `%r8` = current run start / nibble shift, `%r9` =
    /// current run length / printed flag, `%rcx`/`%rdx` =
    /// scratch.
    fn emit_net_put_ipv6(&mut self) {
        self.sym("ferra_net_put_ipv6");
        self.push_reg(RBX);
        self.push_reg(R12);
        // First pass: find the longest zero run (groups 0..8).
        // best_start in %rbx (-1 = none), best_len in %r12.
        self.mov_imm32_reg(RBX, 0xFFFF_FFFF); // best_start = -1
        self.mov_imm32_reg(R12, 0); // best_len = 0
        self.mov_imm32_reg(R8, 0); // cur_start = 0
        self.mov_imm32_reg(R9, 0); // cur_len = 0
        self.mov_imm32_reg(RAX, 0); // g = 0
        self.local("pv_scan_body");
        // group g: load big-endian u16 at addr[2*g].
        self.rr(&[0x89], RAX, RCX); // mov %rax, %rcx (g)
        self.shift_imm8(4, RCX, 1); // shl $1, %rcx
        self.rr(&[0x01], RDI, RCX); // add %rdi, %rcx (addr)
        self.mem_base(&[0x0F, 0xB7], RDX, RCX, 0); // movzwq (%rcx), %rdx
        self.bytes(&[0x66, 0xC1, 0xCA, 0x08]); // ror $8, %dx (host order)
        self.rr(&[0x85], RDX, RDX); // test %rdx, %rdx (zero?)
        self.jcc_local(CC_JNE, "pv_nz");
        // Zero group: extend the current run.
        self.rr(&[0x85], R9, R9); // test %r9, %r9 (cur_len)
        self.jcc_local(CC_JNE, "pv_ext");
        self.rr(&[0x89], RAX, R8); // mov %rax, %r8 (cur_start = g)
        self.local("pv_ext");
        self.reg_op(&[0xFF], 0, R9); // inc %r9 (cur_len)
        self.jmp_local("pv_next");
        self.local("pv_nz");
        // Non-zero: close the current run if it beats the best.
        self.rr(&[0x39], R12, R9); // cmp %r12, %r9 (cur_len vs best_len)
        self.jcc_local(CC_JBE, "pv_noreset");
        self.rr(&[0x89], R8, RBX); // mov %r8, %rbx (best_start = cur_start)
        self.rr(&[0x89], R9, R12); // mov %r9, %r12 (best_len = cur_len)
        self.local("pv_noreset");
        self.mov_imm32_reg(R9, 0); // cur_len = 0
        self.local("pv_next");
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (g)
        self.mov_imm32_reg(RCX, 8);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (g vs 8)
        self.jcc_local(CC_JB, "pv_scan_body");
        // Close a trailing run.
        self.rr(&[0x39], R12, R9); // cmp %r12, %r9 (cur_len vs best_len)
        self.jcc_local(CC_JBE, "pv_emit");
        self.rr(&[0x89], R8, RBX); // mov %r8, %rbx (best_start)
        self.rr(&[0x89], R9, R12); // mov %r9, %r12 (best_len)
        self.local("pv_emit");
        // A single zero group is not compressed.
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x39], RCX, R12); // cmp %rcx, %r12 (best_len vs 1)
        self.jcc_local(CC_JA, "pv_go");
        self.mov_imm32_reg(RBX, 0xFFFF_FFFF); // best_start = -1
        self.mov_imm32_reg(R12, 0); // best_len = 0
        self.local("pv_go");
        // Second pass: emit groups, skipping the best run.
        // %rax = g, %r10 = emitted-anything flag.
        self.mov_imm32_reg(RAX, 0); // g = 0
        self.mov_imm32_reg(R10, 0); // emitted = 0
        self.local("pv_loop");
        self.mov_imm32_reg(RCX, 8);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (g vs 8)
        self.jcc_local(CC_JAE, "pv_done");
        // Inside the best run? (best_start -1 = none: every g
        // is below it unsigned, so this always falls through
        // to pv_group.)
        self.rr(&[0x39], RBX, RAX); // cmp %rbx, %rax (g vs best_start)
        self.jcc_local(CC_JB, "pv_group");
        self.rr(&[0x89], RBX, RCX); // mov %rbx, %rcx (best_start)
        self.rr(&[0x01], R12, RCX); // add %r12, %rcx (best end)
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (g vs best end)
        self.jcc_local(CC_JAE, "pv_group");
        // In the run: emit "::" once (at its start), skip the rest.
        self.rr(&[0x39], RBX, RAX); // cmp %rbx, %rax (g vs best_start)
        self.jcc_local(CC_JNE, "pv_skip");
        self.mov_imm32_reg(RCX, 0x3A); // ':'
        self.bytes(&[0x88, 0x0E]); // mov %cl, (%rsi)
        self.reg_op(&[0xFF], 0, RSI); // inc %rsi
        self.bytes(&[0x88, 0x0E]); // mov %cl, (%rsi)
        self.reg_op(&[0xFF], 0, RSI); // inc %rsi
        self.mov_imm32_reg(R10, 1); // emitted = 1
        self.local("pv_skip");
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (g)
        self.jmp_local("pv_loop");
        self.local("pv_group");
        // Separator ':' before every group except the first
        // emitted one (the "::" above already counts as emitted)
        // — and except the group right after the "::" run,
        // which the "::" already separates ("::1", not ":::1").
        self.rr(&[0x85], R10, R10); // test %r10, %r10 (emitted?)
        self.jcc_local(CC_JE, "pv_nosep");
        self.rr(&[0x89], RBX, RCX); // mov %rbx, %rcx (best_start)
        self.rr(&[0x01], R12, RCX); // add %r12, %rcx (best end)
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (g vs best end)
        self.jcc_local(CC_JE, "pv_nosep");
        self.mov_imm32_reg(RCX, 0x3A); // ':'
        self.bytes(&[0x88, 0x0E]); // mov %cl, (%rsi)
        self.reg_op(&[0xFF], 0, RSI); // inc %rsi
        self.local("pv_nosep");
        // Load group g, print hex without leading zeros.
        // %r8 = shift (12, 8, 4, 0), %r9 = printed-anything.
        self.mov_imm32_reg(R8, 12); // shift = 12
        self.mov_imm32_reg(R9, 0); // printed = 0
        self.rr(&[0x89], RAX, RCX); // mov %rax, %rcx (g)
        self.shift_imm8(4, RCX, 1); // shl $1, %rcx
        self.rr(&[0x01], RDI, RCX); // add %rdi, %rcx (addr)
        self.mem_base(&[0x0F, 0xB7], RDX, RCX, 0); // movzwq (%rcx), %rdx
        self.bytes(&[0x66, 0xC1, 0xCA, 0x08]); // ror $8, %dx (host order)
        self.local("pv_nib_body");
        // Nibble = (value >> shift) & 0xF. The shift destroys
        // %rdx, so the value is reloaded at pv_nib_next.
        self.rr(&[0x89], R8, RCX); // mov %r8, %rcx (shift)
        self.bytes(&[0x48, 0xD3, 0xEA]); // shr %cl, %rdx
        self.mov_imm32_reg(RCX, 0xF);
        self.rr(&[0x21], RCX, RDX); // and %rcx, %rdx (nibble)
        self.rr(&[0x85], RDX, RDX); // test %rdx, %rdx (nibble?)
        self.jcc_local(CC_JNE, "pv_digit");
        self.rr(&[0x85], R9, R9); // test %r9, %r9 (printed?)
        self.jcc_local(CC_JNE, "pv_digit");
        self.rr(&[0x85], R8, R8); // test %r8, %r8 (shift == 0?)
        self.jcc_local(CC_JNE, "pv_nib_next");
        self.local("pv_digit");
        // Digit char: < 10 ? '0'+d : 'a'+d-10.
        self.mov_imm32_reg(RCX, 10);
        self.rr(&[0x39], RCX, RDX); // cmp %rcx, %rdx (nibble vs 10)
        self.jcc_local(CC_JAE, "pv_letter");
        self.imm8_reg(0, RDX, 0x30); // add $'0', %rdx
        self.jmp_local("pv_put");
        self.local("pv_letter");
        self.imm8_reg(5, RDX, 10); // sub $10, %rdx
        self.imm8_reg(0, RDX, 0x61); // add $'a', %rdx
        self.local("pv_put");
        self.bytes(&[0x88, 0x16]); // mov %dl, (%rsi)
        self.reg_op(&[0xFF], 0, RSI); // inc %rsi
        self.mov_imm32_reg(R9, 1); // printed = 1
        self.local("pv_nib_next");
        // Reload the group value for the next nibble.
        self.rr(&[0x89], RAX, RCX); // mov %rax, %rcx (g)
        self.shift_imm8(4, RCX, 1); // shl $1, %rcx
        self.rr(&[0x01], RDI, RCX); // add %rdi, %rcx (addr)
        self.mem_base(&[0x0F, 0xB7], RDX, RCX, 0); // movzwq (%rcx), %rdx
        self.bytes(&[0x66, 0xC1, 0xCA, 0x08]); // ror $8, %dx
        self.imm8_reg(5, R8, 4); // sub $4, %r8 (shift -= 4)
        self.jcc_local(CC_JNS, "pv_nib_body");
        self.mov_imm32_reg(R10, 1); // emitted = 1
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (g)
        self.jmp_local("pv_loop");
        self.local("pv_done");
        self.rr(&[0x89], RSI, RAX); // mov %rsi, %rax (end)
        self.pop_reg(R12);
        self.pop_reg(RBX);
        self.ret();
    }

    /// v4.2: `ferra_net_box_new(fd in %rdi) -> %rax` = a
    /// 16-byte heap box `[fd:8][flags:8]`, flags zero. Used by
    /// every socket constructor (bind/connect/accept/clone) so
    /// the box layout is defined in one place. (The atomic box
    /// precedent: save the value, alloc, store, restore.)
    fn emit_net_box_new(&mut self) {
        self.sym("ferra_net_box_new");
        self.push_reg(RDI); // save fd
        self.mov_imm32_reg(RDI, 16);
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.pop_reg(RCX); // pop %rcx (fd)
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) (fd)
        self.mem_base(&[0xC7], 0, RAX, 8); // movq $0, 8(%rax) (flags)
        self.u32(0);
        self.ret();
    }

    /// `std::net`: `ferra_net_put_u32(dst in %rdi, value in %rsi)
    /// -> %rax` — write `value` as decimal ASCII at `dst`,
    /// return the end pointer (one past the last digit). Leaf, no
    /// calls; digits are pushed on the stack and popped in
    /// order. Used to format the sender address in `recv_from`.
    fn emit_net_put_u32(&mut self) {
        self.sym("ferra_net_put_u32");
        self.rr(&[0x85], RSI, RSI); // test %rsi, %rsi
        self.jcc_local(CC_JNE, "pu_loop");
        self.bytes(&[0xC6, 0x07, 0x30]); // movb $'0', (%rdi)
        self.mem_base(&[0x8D], RAX, RDI, 1); // lea 1(%rdi), %rax
        self.ret();
        self.local("pu_loop");
        self.bytes(&[0x31, 0xC9]); // xor %ecx, %ecx (digit count)
        self.local("pu_div");
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.rr(&[0x89], RSI, RAX); // mov %rsi, %rax (value)
        self.mov_imm32_reg(R8, 10); // mov $10, %r8
        self.reg_op(&[0xF7], 6, R8); // div %r8 (rax = quot, rdx = rem)
        self.push_reg(RDX); // push %rdx (digit)
        self.reg_op(&[0xFF], 0, RCX); // inc %rcx (count)
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (quotient)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "pu_div");
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax (out cursor)
        self.local("pu_out");
        self.rr(&[0x85], RCX, RCX); // test %rcx, %rcx
        self.jcc_local(CC_JE, "pu_done");
        self.pop_reg(RDX); // pop %rdx (digit)
        self.bytes(&[0x80, 0xC2, 0x30]); // add $'0', %dl
        self.bytes(&[0x88, 0x10]); // mov %dl, (%rax)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.reg_op(&[0xFF], 1, RCX); // dec %rcx
        self.jmp_local("pu_out");
        self.local("pu_done");
        self.ret();
    }

    /// `std::net`: `ferra_net_tcp_bind(addr in %rdi) ->
    /// Result<TcpListener, String>` — `socket` + `bind` +
    /// `listen(fd, 128)`, with `SO_REUSEADDR` set so repeated
    /// test runs rebind promptly (it does not allow two
    /// simultaneous binds, so the bind-failure test still
    /// passes). Frame (80 bytes): -8 addr, -16 fd, -24 ip,
    /// -32 port, -40 optval, -64 sockaddr (16 bytes).
    /// `std::net`: `ferra_net_tcp_bind(addr in %rdi) ->
    /// Result<TcpListener, String>` — `socket` + `bind` +
    /// `listen`. IPv4 and IPv6 (v4.2): the address family from
    /// `ferra_net_parse_addr` selects `AF_INET`/`AF_INET6`,
    /// the sockaddr builder and length, and v6 sets
    /// `IPV6_V6ONLY` before binding. Frame (112 bytes): -8
    /// addr, -16 fd, -24 family, -40 optval, -64..-40 parse-out
    /// (addr at -64, port at -48), -96..-68 sockaddr (28 bytes).
    fn emit_net_tcp_bind(&mut self) {
        self.sym("ferra_net_tcp_bind");
        self.emit_net_frame(112);
        self.mem_rbp(&[0x89], RDI, -8); // mov %rdi, -8(%rbp) (addr)
        self.mem_rbp(&[0x8D], RSI, -64); // lea -64(%rbp), %rsi (parse-out)
        self.call_sym("ferra_net_parse_addr");
        self.mem_rbp(&[0x89], RAX, -24); // mov %rax, -24(%rbp) (family)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (family)
        self.jcc_local(CC_JE, "tb_bad_addr");
        // socket(family == 1 ? AF_INET=2 : AF_INET6=10,
        // SOCK_STREAM=1, 0).
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 1)
        self.jcc_local(CC_JE, "tb_sock4");
        self.mov_imm32_reg(RAX, 41);
        self.mov_imm32_reg(RDI, 10); // AF_INET6
        self.jmp_local("tb_sock");
        self.local("tb_sock4");
        self.mov_imm32_reg(RAX, 41);
        self.mov_imm32_reg(RDI, 2); // AF_INET
        self.local("tb_sock");
        self.mov_imm32_reg(RSI, 1); // SOCK_STREAM
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "tb_bind_err");
        self.mem_rbp(&[0x89], RAX, -16); // mov %rax, -16(%rbp) (fd)
        // setsockopt(fd, SOL_SOCKET=1, SO_REUSEADDR=2, &optval, 4);
        // the result is ignored — binding proceeds regardless.
        self.mem_rbp(&[0xC7], 0, -40); // movq $1, -40(%rbp) (optval)
        self.u32(1);
        self.mem_rbp(&[0x8B], RAX, -16); // mov -16(%rbp), %rax (fd)
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.mov_imm32_reg(RSI, 1); // SOL_SOCKET
        self.mov_imm32_reg(RDX, 2); // SO_REUSEADDR
        self.mem_rbp(&[0x8D], R10, -40); // lea -40(%rbp), %r10
        self.mov_imm32_reg(R8, 4); // optlen
        self.mov_imm32_reg(RAX, 54); // setsockopt
        self.syscall();
        // v6 only: setsockopt(fd, IPPROTO_IPV6=41,
        // IPV6_V6ONLY=26, &optval, 4) — v6 listeners are
        // v6-only (no v4-mapped addresses).
        self.mem_rbp(&[0x8B], RAX, -24); // mov -24(%rbp), %rax (family)
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 1)
        self.jcc_local(CC_JE, "tb_sockaddr");
        self.mem_rbp(&[0x8B], RAX, -16); // mov -16(%rbp), %rax (fd)
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.mov_imm32_reg(RSI, 41); // IPPROTO_IPV6
        self.mov_imm32_reg(RDX, 26); // IPV6_V6ONLY
        self.mem_rbp(&[0x8D], R10, -40); // lea -40(%rbp), %r10
        self.mov_imm32_reg(R8, 4); // optlen
        self.mov_imm32_reg(RAX, 54); // setsockopt
        self.syscall();
        // Build the sockaddr (v4: 16 bytes, v6: 28 bytes).
        self.local("tb_sockaddr");
        self.mem_rbp(&[0x8B], RAX, -24); // mov -24(%rbp), %rax (family)
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 1)
        self.jcc_local(CC_JE, "tb_sa4");
        self.mem_rbp(&[0x8D], RDI, -64); // lea -64(%rbp), %rdi (addr)
        self.mem_rbp(&[0x8B], RSI, -48); // mov -48(%rbp), %rsi (port)
        self.mem_rbp(&[0x8D], RDX, -96); // lea -96(%rbp), %rdx (sockaddr)
        self.call_sym("ferra_net_sockaddr6");
        self.mov_imm32_reg(R10, 28); // socklen
        self.jmp_local("tb_bind");
        self.local("tb_sa4");
        self.mem_rbp(&[0x8B], RAX, -64); // mov -64(%rbp), %rax (ip)
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.mem_rbp(&[0x8B], RAX, -48); // mov -48(%rbp), %rax (port)
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi
        self.mem_rbp(&[0x8D], RDX, -96); // lea -96(%rbp), %rdx (sockaddr)
        self.call_sym("ferra_net_sockaddr");
        self.mov_imm32_reg(R10, 16); // socklen
        self.local("tb_bind");
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mem_rbp(&[0x8D], RSI, -96); // lea -96(%rbp), %rsi
        self.rr(&[0x89], R10, RDX); // mov %r10, %rdx (socklen)
        self.mov_imm32_reg(RAX, 49); // bind
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "tb_close_err");
        // listen(fd, 128).
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mov_imm32_reg(RSI, 128);
        self.mov_imm32_reg(RAX, 50); // listen
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "tb_close_err");
        // Box the fd and return Ok.
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.call_sym("ferra_net_box_new");
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (payload)
        self.emit_net_ok_ret();
        // Error paths: close the fd, then Err("cannot bind
        // address"); a socket failure has no fd to close.
        self.local("tb_close_err");
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mov_imm32_reg(RAX, 3); // close
        self.syscall();
        self.local("tb_bind_err");
        self.emit_net_err(".Lferra_net_bind_err");
        self.local("tb_bad_addr");
        self.emit_net_err(".Lferra_net_invalid_addr");
    }

    /// `std::net`: `ferra_net_udp_bind(addr in %rdi) ->
    /// Result<UdpSocket, String>` — like `ferra_net_tcp_bind`
    /// but `SOCK_DGRAM` and no `listen`. Same frame layout.
    /// `std::net`: `ferra_net_udp_bind(addr in %rdi) ->
    /// Result<UdpSocket, String>` — like `ferra_net_tcp_bind`
    /// but `SOCK_DGRAM` and no `listen`. Same frame layout
    /// (112 bytes).
    fn emit_net_udp_bind(&mut self) {
        self.sym("ferra_net_udp_bind");
        self.emit_net_frame(112);
        self.mem_rbp(&[0x89], RDI, -8); // mov %rdi, -8(%rbp) (addr)
        self.mem_rbp(&[0x8D], RSI, -64); // lea -64(%rbp), %rsi (parse-out)
        self.call_sym("ferra_net_parse_addr");
        self.mem_rbp(&[0x89], RAX, -24); // mov %rax, -24(%rbp) (family)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (family)
        self.jcc_local(CC_JE, "ub_bad_addr");
        // socket(family == 1 ? AF_INET=2 : AF_INET6=10,
        // SOCK_DGRAM=2, 0).
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 1)
        self.jcc_local(CC_JE, "ub_sock4");
        self.mov_imm32_reg(RAX, 41);
        self.mov_imm32_reg(RDI, 10); // AF_INET6
        self.jmp_local("ub_sock");
        self.local("ub_sock4");
        self.mov_imm32_reg(RAX, 41);
        self.mov_imm32_reg(RDI, 2); // AF_INET
        self.local("ub_sock");
        self.mov_imm32_reg(RSI, 2); // SOCK_DGRAM
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "ub_bind_err");
        self.mem_rbp(&[0x89], RAX, -16); // mov %rax, -16(%rbp) (fd)
        // setsockopt(fd, SOL_SOCKET=1, SO_REUSEADDR=2, &optval, 4).
        self.mem_rbp(&[0xC7], 0, -40); // movq $1, -40(%rbp) (optval)
        self.u32(1);
        self.mem_rbp(&[0x8B], RAX, -16); // mov -16(%rbp), %rax (fd)
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.mov_imm32_reg(RSI, 1); // SOL_SOCKET
        self.mov_imm32_reg(RDX, 2); // SO_REUSEADDR
        self.mem_rbp(&[0x8D], R10, -40); // lea -40(%rbp), %r10
        self.mov_imm32_reg(R8, 4); // optlen
        self.mov_imm32_reg(RAX, 54); // setsockopt
        self.syscall();
        // v6 only: setsockopt(fd, IPPROTO_IPV6=41,
        // IPV6_V6ONLY=26, &optval, 4).
        self.mem_rbp(&[0x8B], RAX, -24); // mov -24(%rbp), %rax (family)
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 1)
        self.jcc_local(CC_JE, "ub_sockaddr");
        self.mem_rbp(&[0x8B], RAX, -16); // mov -16(%rbp), %rax (fd)
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.mov_imm32_reg(RSI, 41); // IPPROTO_IPV6
        self.mov_imm32_reg(RDX, 26); // IPV6_V6ONLY
        self.mem_rbp(&[0x8D], R10, -40); // lea -40(%rbp), %r10
        self.mov_imm32_reg(R8, 4); // optlen
        self.mov_imm32_reg(RAX, 54); // setsockopt
        self.syscall();
        // Build the sockaddr (v4: 16 bytes, v6: 28 bytes).
        self.local("ub_sockaddr");
        self.mem_rbp(&[0x8B], RAX, -24); // mov -24(%rbp), %rax (family)
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 1)
        self.jcc_local(CC_JE, "ub_sa4");
        self.mem_rbp(&[0x8D], RDI, -64); // lea -64(%rbp), %rdi (addr)
        self.mem_rbp(&[0x8B], RSI, -48); // mov -48(%rbp), %rsi (port)
        self.mem_rbp(&[0x8D], RDX, -96); // lea -96(%rbp), %rdx (sockaddr)
        self.call_sym("ferra_net_sockaddr6");
        self.mov_imm32_reg(R10, 28); // socklen
        self.jmp_local("ub_bind");
        self.local("ub_sa4");
        self.mem_rbp(&[0x8B], RAX, -64); // mov -64(%rbp), %rax (ip)
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.mem_rbp(&[0x8B], RAX, -48); // mov -48(%rbp), %rax (port)
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi
        self.mem_rbp(&[0x8D], RDX, -96); // lea -96(%rbp), %rdx (sockaddr)
        self.call_sym("ferra_net_sockaddr");
        self.mov_imm32_reg(R10, 16); // socklen
        self.local("ub_bind");
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mem_rbp(&[0x8D], RSI, -96); // lea -96(%rbp), %rsi
        self.rr(&[0x89], R10, RDX); // mov %r10, %rdx (socklen)
        self.mov_imm32_reg(RAX, 49); // bind
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "ub_close_err");
        // Box the fd and return Ok.
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.call_sym("ferra_net_box_new");
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (payload)
        self.emit_net_ok_ret();
        self.local("ub_close_err");
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mov_imm32_reg(RAX, 3); // close
        self.syscall();
        self.local("ub_bind_err");
        self.emit_net_err(".Lferra_net_bind_err");
        self.local("ub_bad_addr");
        self.emit_net_err(".Lferra_net_invalid_addr");
    }

    /// `std::net`: `ferra_net_tcp_accept(listener box in %rdi)
    /// -> Result<TcpStream, String>` — one blocking `accept`
    /// (no peer address requested). Leaf, no frame.
    fn emit_net_tcp_accept(&mut self) {
        self.sym("ferra_net_tcp_accept");
        self.rr(&[0x89], RDI, R10); // mov %rdi, %r10 (box, for EAGAIN check)
        self.mem_base(&[0x8B], RDI, RDI, 0); // mov (%rdi), %rdi (fd)
        self.mov_imm32_reg(RAX, 43); // accept
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (no addr)
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx (no addrlen)
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "ta_eagain");
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (fd)
        self.call_sym("ferra_net_box_new");
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (payload)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.call_sym("ferra_enum_new");
        self.ret();
        // EAGAIN on a nonblocking listener is "would block"
        // (accept has no timeout bit: SO_RCVTIMEO does not
        // affect it); anything else is the generic error.
        self.local("ta_eagain");
        self.mov_imm32_reg(RCX, 0xFFFF_FFF5); // -11 (EAGAIN)
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax
        self.jcc_local(CC_JNE, "ta_err");
        self.mem_base(&[0x8B], RDX, R10, 8); // mov 8(%r10), %rdx (flags)
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x85], RCX, RDX); // test $1, %rdx (nonblocking?)
        self.jcc_local(CC_JNE, "ta_would_block");
        self.local("ta_err");
        self.lea_rip(RDI, ".Lferra_net_accept_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (Err payload)
        self.mov_imm32_reg(RDI, 1); // mov $1, %rdi (tag 1 = Err)
        self.call_sym("ferra_enum_new");
        self.ret();
        self.local("ta_would_block");
        self.lea_rip(RDI, ".Lferra_net_would_block");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (Err payload)
        self.mov_imm32_reg(RDI, 1); // mov $1, %rdi (tag 1 = Err)
        self.call_sym("ferra_enum_new");
        self.ret();
    }

    /// `std::net`: `ferra_net_tcp_connect(addr in %rdi) ->
    /// Result<TcpStream, String>` — `socket` + `connect`. Same
    /// frame layout as the bind helpers.
    /// `std::net`: `ferra_net_tcp_connect(addr in %rdi) ->
    /// Result<TcpStream, String>` — `socket` + `connect`. Same
    /// frame layout as the bind helpers (112 bytes).
    fn emit_net_tcp_connect(&mut self) {
        self.sym("ferra_net_tcp_connect");
        self.emit_net_frame(112);
        self.mem_rbp(&[0x89], RDI, -8); // mov %rdi, -8(%rbp) (addr)
        self.mem_rbp(&[0x8D], RSI, -64); // lea -64(%rbp), %rsi (parse-out)
        self.call_sym("ferra_net_parse_addr");
        self.mem_rbp(&[0x89], RAX, -24); // mov %rax, -24(%rbp) (family)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (family)
        self.jcc_local(CC_JE, "tc_bad_addr");
        // socket(family == 1 ? AF_INET=2 : AF_INET6=10,
        // SOCK_STREAM=1, 0).
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 1)
        self.jcc_local(CC_JE, "tc_sock4");
        self.mov_imm32_reg(RAX, 41);
        self.mov_imm32_reg(RDI, 10); // AF_INET6
        self.jmp_local("tc_sock");
        self.local("tc_sock4");
        self.mov_imm32_reg(RAX, 41);
        self.mov_imm32_reg(RDI, 2); // AF_INET
        self.local("tc_sock");
        self.mov_imm32_reg(RSI, 1); // SOCK_STREAM
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "tc_conn_err");
        self.mem_rbp(&[0x89], RAX, -16); // mov %rax, -16(%rbp) (fd)
        // Build the sockaddr (v4: 16 bytes, v6: 28 bytes).
        self.mem_rbp(&[0x8B], RAX, -24); // mov -24(%rbp), %rax (family)
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 1)
        self.jcc_local(CC_JE, "tc_sa4");
        self.mem_rbp(&[0x8D], RDI, -64); // lea -64(%rbp), %rdi (addr)
        self.mem_rbp(&[0x8B], RSI, -48); // mov -48(%rbp), %rsi (port)
        self.mem_rbp(&[0x8D], RDX, -96); // lea -96(%rbp), %rdx (sockaddr)
        self.call_sym("ferra_net_sockaddr6");
        self.mov_imm32_reg(R10, 28); // socklen
        self.jmp_local("tc_connect");
        self.local("tc_sa4");
        self.mem_rbp(&[0x8B], RAX, -64); // mov -64(%rbp), %rax (ip)
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.mem_rbp(&[0x8B], RAX, -48); // mov -48(%rbp), %rax (port)
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi
        self.mem_rbp(&[0x8D], RDX, -96); // lea -96(%rbp), %rdx (sockaddr)
        self.call_sym("ferra_net_sockaddr");
        self.mov_imm32_reg(R10, 16); // socklen
        self.local("tc_connect");
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mem_rbp(&[0x8D], RSI, -96); // lea -96(%rbp), %rsi
        self.rr(&[0x89], R10, RDX); // mov %r10, %rdx (socklen)
        self.mov_imm32_reg(RAX, 42); // connect
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "tc_close_err");
        // Box the fd and return Ok.
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.call_sym("ferra_net_box_new");
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (payload)
        self.emit_net_ok_ret();
        self.local("tc_close_err");
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mov_imm32_reg(RAX, 3); // close
        self.syscall();
        self.local("tc_conn_err");
        self.emit_net_err(".Lferra_net_connect_err");
        self.local("tc_bad_addr");
        self.emit_net_err(".Lferra_net_invalid_addr");
    }

    /// `std::net`: `ferra_net_tcp_read(stream box in %rdi, max
    /// in %rsi) -> Result<Vec<u8>, String>` — ONE `read`
    /// syscall into a `Vec` of capacity `max`; the packed bytes
    /// are then expanded backwards into the Vec's 8-byte slots
    /// (slot `i` = byte `i`, safe since `8i >= i`). An empty
    /// `Vec` means EOF. Frame (64 bytes): -8 box, -16 fd,
    /// -24 max, -32 vec, -40 n, -48 data.
    fn emit_net_tcp_read(&mut self) {
        self.sym("ferra_net_tcp_read");
        self.emit_net_frame(64);
        self.mem_rbp(&[0x89], RDI, -8); // mov %rdi, -8(%rbp) (box)
        self.mem_rbp(&[0x89], RSI, -24); // mov %rsi, -24(%rbp) (max)
        self.rr(&[0x85], RSI, RSI); // test %rsi, %rsi
        self.jcc_local(CC_JLE, "tr_size_err");
        // fd = *box.
        self.mem_rbp(&[0x8B], RAX, -8); // mov -8(%rbp), %rax (box)
        self.mem_base(&[0x8B], RAX, RAX, 0); // mov (%rax), %rax (fd)
        self.mem_rbp(&[0x89], RAX, -16); // mov %rax, -16(%rbp) (fd)
        // vec = ferra_alloc(16 + max * 8); len = 0, cap = max.
        self.mem_rbp(&[0x8B], RAX, -24); // mov -24(%rbp), %rax (max)
        self.shift_imm8(4, RAX, 3); // shl $3, %rax
        self.imm8_reg(0, RAX, 16); // add $16, %rax
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.call_sym("ferra_alloc");
        self.mem_rbp(&[0x89], RAX, -32); // mov %rax, -32(%rbp) (vec)
        self.mem_base(&[0xC7], 0, RAX, 0); // movq $0, (%rax) (len)
        self.u32(0);
        self.mem_rbp(&[0x8B], RCX, -24); // mov -24(%rbp), %rcx (max)
        self.mem_base(&[0x89], RCX, RAX, 8); // mov %rcx, 8(%rax) (cap)
        // n = read(fd, vec + 16, max).
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mem_rbp(&[0x8B], RSI, -32); // mov -32(%rbp), %rsi (vec)
        self.imm8_reg(0, RSI, 16); // add $16, %rsi (data)
        self.mem_rbp(&[0x8B], RDX, -24); // mov -24(%rbp), %rdx (max)
        self.mov_imm32_reg(RAX, 0); // read
        self.syscall();
        self.mem_rbp(&[0x89], RAX, -40); // mov %rax, -40(%rbp) (n)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "tr_eagain");
        self.jcc_local(CC_JE, "tr_done"); // n == 0: EOF, empty Vec
        // Expand the packed bytes backwards into slots.
        self.mem_rbp(&[0x8B], RSI, -32); // mov -32(%rbp), %rsi (vec)
        self.imm8_reg(0, RSI, 16); // add $16, %rsi (data)
        self.mem_rbp(&[0x89], RSI, -48); // mov %rsi, -48(%rbp) (data)
        self.mem_rbp(&[0x8B], RAX, -40); // mov -40(%rbp), %rax (n)
        self.reg_op(&[0xFF], 1, RAX); // dec %rax (i = n - 1)
        self.local("tr_expand");
        self.mem_rbp(&[0x8B], RSI, -48); // mov -48(%rbp), %rsi (data)
        self.movzbq_indexed(R8, RSI); // movzbq (%rsi,%rax), %r8 (byte i)
        self.rr(&[0x89], RAX, RCX); // mov %rax, %rcx (i)
        self.shift_imm8(4, RCX, 3); // shl $3, %rcx (i * 8)
        self.rr(&[0x01], RSI, RCX); // add %rsi, %rcx (slot addr)
        self.mem_base(&[0x89], R8, RCX, 0); // mov %r8, (%rcx) (slot i)
        self.reg_op(&[0xFF], 1, RAX); // dec %rax (i--)
        self.jcc_local(CC_JNS, "tr_expand");
        // len = n.
        self.mem_rbp(&[0x8B], RCX, -40); // mov -40(%rbp), %rcx (n)
        self.mem_rbp(&[0x8B], RAX, -32); // mov -32(%rbp), %rax (vec)
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) (len)
        self.local("tr_done");
        self.mem_rbp(&[0x8B], RSI, -32); // mov -32(%rbp), %rsi (vec)
        self.emit_net_ok_ret();
        // EAGAIN: "would block" when nonblocking, "timed out"
        // when a read timeout is set, else the generic error.
        self.local("tr_eagain");
        self.emit_net_eagain(-8, 2, "tr_eagain_done", "tr_would_block", "tr_timed_out");
        self.local("tr_read_err");
        self.mem_rbp(&[0x8B], RDI, -32); // mov -32(%rbp), %rdi (vec)
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_read_err");
        self.local("tr_would_block");
        self.mem_rbp(&[0x8B], RDI, -32); // mov -32(%rbp), %rdi (vec)
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_would_block");
        self.local("tr_timed_out");
        self.mem_rbp(&[0x8B], RDI, -32); // mov -32(%rbp), %rdi (vec)
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_timed_out");
        self.local("tr_size_err");
        self.emit_net_err(".Lferra_net_readsize_err");
    }

    /// `std::net`: `ferra_net_tcp_write_all(stream box in %rdi,
    /// slots in %rsi, len in %rdx) -> Result<(), String>` —
    /// pack the `Vec<u8>` slots into a temp buffer, then loop
    /// `write` until everything is out (a `write` returning 0
    /// is treated as an error, so no partial write is ever
    /// visible). Frame (64 bytes): -8 box, -16 fd, -24 slots,
    /// -32 len, -40 packed, -48 done.
    fn emit_net_tcp_write_all(&mut self) {
        self.sym("ferra_net_tcp_write_all");
        self.emit_net_frame(64);
        self.mem_rbp(&[0x89], RDI, -8); // mov %rdi, -8(%rbp) (box)
        self.mem_rbp(&[0x89], RSI, -24); // mov %rsi, -24(%rbp) (slots)
        self.mem_rbp(&[0x89], RDX, -32); // mov %rdx, -32(%rbp) (len)
        // fd = *box.
        self.mem_rbp(&[0x8B], RAX, -8); // mov -8(%rbp), %rax (box)
        self.mem_base(&[0x8B], RAX, RAX, 0); // mov (%rax), %rax (fd)
        self.mem_rbp(&[0x89], RAX, -16); // mov %rax, -16(%rbp) (fd)
        // Empty write: nothing to do.
        self.mem_rbp(&[0x8B], RAX, -32); // mov -32(%rbp), %rax (len)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "tw_ok");
        // packed = ferra_alloc(len).
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (len)
        self.call_sym("ferra_alloc");
        self.mem_rbp(&[0x89], RAX, -40); // mov %rax, -40(%rbp) (packed)
        // Pack: packed[i] = slots[i] & 0xFF.
        self.bytes(&[0x31, 0xC9]); // xor %ecx, %ecx (i = 0)
        self.local("tw_pack");
        self.mem_rbp(&[0x3B], RCX, -32); // cmp -32(%rbp), %rcx (len vs i)
        self.jcc_local(CC_JAE, "tw_pack_done");
        self.mem_rbp(&[0x8B], RSI, -24); // mov -24(%rbp), %rsi (slots)
        self.rr(&[0x89], RCX, RAX); // mov %rcx, %rax (i)
        self.shift_imm8(4, RAX, 3); // shl $3, %rax (i * 8)
        self.rr(&[0x01], RSI, RAX); // add %rsi, %rax (slot addr)
        self.mem_base(&[0x8B], RAX, RAX, 0); // mov (%rax), %rax (slot)
        self.mem_rbp(&[0x8B], RSI, -40); // mov -40(%rbp), %rsi (packed)
        self.bytes(&[0x88, 0x04, 0x0E]); // mov %al, (%rsi,%rcx)
        self.reg_op(&[0xFF], 0, RCX); // inc %rcx (i++)
        self.jmp_local("tw_pack");
        self.local("tw_pack_done");
        // done = 0; loop write(fd, packed + done, len - done).
        self.mem_rbp(&[0xC7], 0, -48); // movq $0, -48(%rbp) (done)
        self.u32(0);
        self.local("tw_loop");
        self.mem_rbp(&[0x8B], RAX, -48); // mov -48(%rbp), %rax (done)
        self.mem_rbp(&[0x3B], RAX, -32); // cmp -32(%rbp), %rax (len vs done)
        self.jcc_local(CC_JAE, "tw_free_ok");
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mem_rbp(&[0x8B], RSI, -40); // mov -40(%rbp), %rsi (packed)
        self.mem_rbp(&[0x03], RSI, -48); // add -48(%rbp), %rsi (+ done)
        self.mem_rbp(&[0x8B], RDX, -32); // mov -32(%rbp), %rdx (len)
        self.mem_rbp(&[0x2B], RDX, -48); // sub -48(%rbp), %rdx (- done)
        self.mov_imm32_reg(RAX, 1); // write
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JLE, "tw_eagain");
        self.mem_rbp(&[0x01], RAX, -48); // add %rax, -48(%rbp) (done += n)
        self.jmp_local("tw_loop");
        self.local("tw_free_ok");
        self.mem_rbp(&[0x8B], RDI, -40); // mov -40(%rbp), %rdi (packed)
        self.call_sym("ferra_free");
        self.local("tw_ok");
        self.emit_net_ok_unit_ret();
        // EAGAIN: "would block" when nonblocking, "timed out"
        // when a write timeout is set, else the generic error.
        self.local("tw_eagain");
        self.emit_net_eagain(-8, 4, "tw_eagain_done", "tw_would_block", "tw_timed_out");
        self.local("tw_err");
        self.mem_rbp(&[0x8B], RDI, -40); // mov -40(%rbp), %rdi (packed)
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_write_err");
        self.local("tw_would_block");
        self.mem_rbp(&[0x8B], RDI, -40); // mov -40(%rbp), %rdi (packed)
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_would_block");
        self.local("tw_timed_out");
        self.mem_rbp(&[0x8B], RDI, -40); // mov -40(%rbp), %rdi (packed)
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_timed_out");
    }

    /// `std::net`: `ferra_net_tcp_write_str(stream box in %rdi,
    /// str in %rsi) -> Result<(), String>` — like
    /// `ferra_net_tcp_write_all`, but the string's bytes are
    /// already packed, so no temp buffer. Frame (48 bytes):
    /// -8 box, -16 fd, -24 str, -32 len, -40 done.
    fn emit_net_tcp_write_str(&mut self) {
        self.sym("ferra_net_tcp_write_str");
        self.emit_net_frame(48);
        self.mem_rbp(&[0x89], RDI, -8); // mov %rdi, -8(%rbp) (box)
        self.mem_rbp(&[0x89], RSI, -24); // mov %rsi, -24(%rbp) (str)
        self.mem_base(&[0x8B], RAX, RSI, -8); // mov -8(%rsi), %rax (len)
        self.mem_rbp(&[0x89], RAX, -32); // mov %rax, -32(%rbp) (len)
        // fd = *box.
        self.mem_rbp(&[0x8B], RAX, -8); // mov -8(%rbp), %rax (box)
        self.mem_base(&[0x8B], RAX, RAX, 0); // mov (%rax), %rax (fd)
        self.mem_rbp(&[0x89], RAX, -16); // mov %rax, -16(%rbp) (fd)
        // Empty write: nothing to do.
        self.mem_rbp(&[0x8B], RAX, -32); // mov -32(%rbp), %rax (len)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "ts_ok");
        // done = 0; loop write(fd, str + done, len - done).
        self.mem_rbp(&[0xC7], 0, -40); // movq $0, -40(%rbp) (done)
        self.u32(0);
        self.local("ts_loop");
        self.mem_rbp(&[0x8B], RAX, -40); // mov -40(%rbp), %rax (done)
        self.mem_rbp(&[0x3B], RAX, -32); // cmp -32(%rbp), %rax (len vs done)
        self.jcc_local(CC_JAE, "ts_ok");
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mem_rbp(&[0x8B], RSI, -24); // mov -24(%rbp), %rsi (str)
        self.mem_rbp(&[0x03], RSI, -40); // add -40(%rbp), %rsi (+ done)
        self.mem_rbp(&[0x8B], RDX, -32); // mov -32(%rbp), %rdx (len)
        self.mem_rbp(&[0x2B], RDX, -40); // sub -40(%rbp), %rdx (- done)
        self.mov_imm32_reg(RAX, 1); // write
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JLE, "ts_eagain");
        self.mem_rbp(&[0x01], RAX, -40); // add %rax, -40(%rbp) (done += n)
        self.jmp_local("ts_loop");
        self.local("ts_ok");
        self.emit_net_ok_unit_ret();
        // EAGAIN: "would block" when nonblocking, "timed out"
        // when a write timeout is set, else the generic error.
        self.local("ts_eagain");
        self.emit_net_eagain(-8, 4, "ts_eagain_done", "ts_would_block", "ts_timed_out");
        self.local("ts_err");
        self.emit_net_err(".Lferra_net_write_err");
        self.local("ts_would_block");
        self.emit_net_err(".Lferra_net_would_block");
        self.local("ts_timed_out");
        self.emit_net_err(".Lferra_net_timed_out");
    }

    /// `std::net`: `ferra_net_udp_send_to(socket box in %rdi,
    /// slots in %rsi, len in %rdx, addr in %rcx) -> Result<i32,
    /// String>` — pack the `Vec<u8>` slots, then loop `sendto`
    /// until everything is out (a `sendto` returning 0 is an
    /// error). An empty payload sends one empty datagram and
    /// returns 0. Frame (160 bytes): -8 box, -16 fd, -24 slots,
    /// -32 len, -40 addr, -48 family, -56 socklen, -64 packed,
    /// -72 done, -112..-88 parse-out (addr at -112, port at
    /// -96), -144..-116 sockaddr (28 bytes).
    fn emit_net_udp_send_to(&mut self) {
        self.sym("ferra_net_udp_send_to");
        self.emit_net_frame(160);
        self.mem_rbp(&[0x89], RDI, -8); // mov %rdi, -8(%rbp) (box)
        self.mem_rbp(&[0x89], RSI, -24); // mov %rsi, -24(%rbp) (slots)
        self.mem_rbp(&[0x89], RDX, -32); // mov %rdx, -32(%rbp) (len)
        self.mem_rbp(&[0x89], RCX, -40); // mov %rcx, -40(%rbp) (addr)
        self.mem_rbp(&[0x8B], RDI, -40); // mov -40(%rbp), %rdi (addr)
        self.mem_rbp(&[0x8D], RSI, -112); // lea -112(%rbp), %rsi (parse-out)
        self.call_sym("ferra_net_parse_addr");
        self.mem_rbp(&[0x89], RAX, -48); // mov %rax, -48(%rbp) (family)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (family)
        self.jcc_local(CC_JE, "us_bad_addr");
        // fd = *box.
        self.mem_rbp(&[0x8B], RAX, -8); // mov -8(%rbp), %rax (box)
        self.mem_base(&[0x8B], RAX, RAX, 0); // mov (%rax), %rax (fd)
        self.mem_rbp(&[0x89], RAX, -16); // mov %rax, -16(%rbp) (fd)
        // Build the destination sockaddr (v4: 16 bytes, v6: 28).
        self.mem_rbp(&[0x8B], RAX, -48); // mov -48(%rbp), %rax (family)
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 1)
        self.jcc_local(CC_JE, "us_sa4");
        self.mem_rbp(&[0x8D], RDI, -112); // lea -112(%rbp), %rdi (addr)
        self.mem_rbp(&[0x8B], RSI, -96); // mov -96(%rbp), %rsi (port)
        self.mem_rbp(&[0x8D], RDX, -144); // lea -144(%rbp), %rdx (sockaddr)
        self.call_sym("ferra_net_sockaddr6");
        self.mem_rbp(&[0xC7], 0, -56); // movq $28, -56(%rbp) (socklen)
        self.u32(28);
        self.jmp_local("us_sa_done");
        self.local("us_sa4");
        self.mem_rbp(&[0x8B], RAX, -112); // mov -112(%rbp), %rax (ip)
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.mem_rbp(&[0x8B], RAX, -96); // mov -96(%rbp), %rax (port)
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi
        self.mem_rbp(&[0x8D], RDX, -144); // lea -144(%rbp), %rdx (sockaddr)
        self.call_sym("ferra_net_sockaddr");
        self.mem_rbp(&[0xC7], 0, -56); // movq $16, -56(%rbp) (socklen)
        self.u32(16);
        self.local("us_sa_done");
        // Empty payload: one zero-length datagram, return 0.
        self.mem_rbp(&[0x8B], RAX, -32); // mov -32(%rbp), %rax (len)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "us_empty");
        // packed = ferra_alloc(len); pack the slots.
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (len)
        self.call_sym("ferra_alloc");
        self.mem_rbp(&[0x89], RAX, -64); // mov %rax, -64(%rbp) (packed)
        self.bytes(&[0x31, 0xC9]); // xor %ecx, %ecx (i = 0)
        self.local("us_pack");
        self.mem_rbp(&[0x3B], RCX, -32); // cmp -32(%rbp), %rcx (len vs i)
        self.jcc_local(CC_JAE, "us_pack_done");
        self.mem_rbp(&[0x8B], RSI, -24); // mov -24(%rbp), %rsi (slots)
        self.rr(&[0x89], RCX, RAX); // mov %rcx, %rax (i)
        self.shift_imm8(4, RAX, 3); // shl $3, %rax (i * 8)
        self.rr(&[0x01], RSI, RAX); // add %rsi, %rax (slot addr)
        self.mem_base(&[0x8B], RAX, RAX, 0); // mov (%rax), %rax (slot)
        self.mem_rbp(&[0x8B], RSI, -64); // mov -64(%rbp), %rsi (packed)
        self.bytes(&[0x88, 0x04, 0x0E]); // mov %al, (%rsi,%rcx)
        self.reg_op(&[0xFF], 0, RCX); // inc %rcx (i++)
        self.jmp_local("us_pack");
        self.local("us_pack_done");
        // done = 0; loop sendto(fd, packed + done, len - done,
        // 0, sockaddr, 16).
        self.mem_rbp(&[0xC7], 0, -72); // movq $0, -72(%rbp) (done)
        self.u32(0);
        self.local("us_loop");
        self.mem_rbp(&[0x8B], RAX, -72); // mov -72(%rbp), %rax (done)
        self.mem_rbp(&[0x3B], RAX, -32); // cmp -32(%rbp), %rax (len vs done)
        self.jcc_local(CC_JAE, "us_free_ok");
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mem_rbp(&[0x8B], RSI, -64); // mov -64(%rbp), %rsi (packed)
        self.mem_rbp(&[0x03], RSI, -72); // add -72(%rbp), %rsi (+ done)
        self.mem_rbp(&[0x8B], RDX, -32); // mov -32(%rbp), %rdx (len)
        self.mem_rbp(&[0x2B], RDX, -72); // sub -72(%rbp), %rdx (- done)
        self.bytes(&[0x45, 0x31, 0xD2]); // xor %r10d, %r10d (flags = 0)
        self.mem_rbp(&[0x8D], R8, -144); // lea -144(%rbp), %r8 (sockaddr)
        self.mem_rbp(&[0x8B], R9, -56); // mov -56(%rbp), %r9 (socklen)
        self.mov_imm32_reg(RAX, 44); // sendto
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JLE, "us_eagain");
        self.mem_rbp(&[0x01], RAX, -72); // add %rax, -72(%rbp) (done += n)
        self.jmp_local("us_loop");
        self.local("us_free_ok");
        self.mem_rbp(&[0x8B], RDI, -64); // mov -64(%rbp), %rdi (packed)
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RSI, -72); // mov -72(%rbp), %rsi (sent, payload)
        self.emit_net_ok_ret();
        self.local("us_empty");
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mem_rbp(&[0x8B], RSI, -24); // mov -24(%rbp), %rsi (slots)
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx (len = 0)
        self.bytes(&[0x45, 0x31, 0xD2]); // xor %r10d, %r10d (flags = 0)
        self.mem_rbp(&[0x8D], R8, -144); // lea -144(%rbp), %r8 (sockaddr)
        self.mem_rbp(&[0x8B], R9, -56); // mov -56(%rbp), %r9 (socklen)
        self.mov_imm32_reg(RAX, 44); // sendto
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "us_empty_eagain");
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (sent = 0)
        self.emit_net_ok_ret();
        // EAGAIN: "would block" when nonblocking, "timed out"
        // when a write timeout is set, else the generic error.
        self.local("us_eagain");
        self.emit_net_eagain(-8, 4, "us_eagain_done", "us_would_block", "us_timed_out");
        self.local("us_err");
        self.mem_rbp(&[0x8B], RDI, -64); // mov -64(%rbp), %rdi (packed)
        self.call_sym("ferra_free");
        self.local("us_err_no_free");
        self.emit_net_err(".Lferra_net_send_err");
        self.local("us_would_block");
        self.mem_rbp(&[0x8B], RDI, -64); // mov -64(%rbp), %rdi (packed)
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_would_block");
        self.local("us_timed_out");
        self.mem_rbp(&[0x8B], RDI, -64); // mov -64(%rbp), %rdi (packed)
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_timed_out");
        // Empty-payload path: no packed buffer to free.
        self.local("us_empty_eagain");
        self.emit_net_eagain(-8, 4, "us_empty_eagain_done", "us_would_block_nf", "us_timed_out_nf");
        self.jmp_local("us_err_no_free");
        self.local("us_would_block_nf");
        self.emit_net_err(".Lferra_net_would_block");
        self.local("us_timed_out_nf");
        self.emit_net_err(".Lferra_net_timed_out");
        self.local("us_bad_addr");
        self.emit_net_err(".Lferra_net_invalid_addr");
    }

    /// `std::net`: `ferra_net_udp_recv_from(socket box in %rdi,
    /// max in %rsi) -> Result<(Vec<u8>, String), String>` — one
    /// `recvfrom`; the payload `Vec` is built like
    /// `ferra_net_tcp_read` (datagrams longer than `max` are
    /// truncated by the kernel), and the sender is formatted as
    /// `"a.b.c.d:port"` from the returned `sockaddr_in`. The
    /// pair goes in the 24-byte multi-slot `Result` box
    /// (`[tag][vec][sender]`). Frame (128 bytes): -8 box,
    /// -16 fd, -24 max, -32 vec, -40 n, -48 addrlen, -56 cursor
    /// (then sender), -64 data, -80 sockaddr (16 bytes),
    /// -120 sender buffer (32 bytes).
    fn emit_net_udp_recv_from(&mut self) {
        self.sym("ferra_net_udp_recv_from");
        self.emit_net_frame(128);
        self.mem_rbp(&[0x89], RDI, -8); // mov %rdi, -8(%rbp) (box)
        self.mem_rbp(&[0x89], RSI, -24); // mov %rsi, -24(%rbp) (max)
        self.rr(&[0x85], RSI, RSI); // test %rsi, %rsi
        self.jcc_local(CC_JLE, "ur_size_err");
        // fd = *box.
        self.mem_rbp(&[0x8B], RAX, -8); // mov -8(%rbp), %rax (box)
        self.mem_base(&[0x8B], RAX, RAX, 0); // mov (%rax), %rax (fd)
        self.mem_rbp(&[0x89], RAX, -16); // mov %rax, -16(%rbp) (fd)
        // vec = ferra_alloc(16 + max * 8); len = 0, cap = max.
        self.mem_rbp(&[0x8B], RAX, -24); // mov -24(%rbp), %rax (max)
        self.shift_imm8(4, RAX, 3); // shl $3, %rax
        self.imm8_reg(0, RAX, 16); // add $16, %rax
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.call_sym("ferra_alloc");
        self.mem_rbp(&[0x89], RAX, -32); // mov %rax, -32(%rbp) (vec)
        self.mem_base(&[0xC7], 0, RAX, 0); // movq $0, (%rax) (len)
        self.u32(0);
        self.mem_rbp(&[0x8B], RCX, -24); // mov -24(%rbp), %rcx (max)
        self.mem_base(&[0x89], RCX, RAX, 8); // mov %rcx, 8(%rax) (cap)
        // n = recvfrom(fd, vec + 16, max, 0, sockaddr, &addrlen).
        self.mem_rbp(&[0xC7], 0, -48); // movq $16, -48(%rbp) (addrlen)
        self.u32(16);
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mem_rbp(&[0x8B], RSI, -32); // mov -32(%rbp), %rsi (vec)
        self.imm8_reg(0, RSI, 16); // add $16, %rsi (data)
        self.mem_rbp(&[0x8B], RDX, -24); // mov -24(%rbp), %rdx (max)
        self.bytes(&[0x45, 0x31, 0xD2]); // xor %r10d, %r10d (flags = 0)
        self.mem_rbp(&[0x8D], R8, -80); // lea -80(%rbp), %r8 (sockaddr)
        self.mem_rbp(&[0x8D], R9, -48); // lea -48(%rbp), %r9 (&addrlen)
        self.mov_imm32_reg(RAX, 45); // recvfrom
        self.syscall();
        self.mem_rbp(&[0x89], RAX, -40); // mov %rax, -40(%rbp) (n)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "ur_eagain");
        // Expand the packed bytes backwards into slots.
        self.mem_rbp(&[0x8B], RSI, -32); // mov -32(%rbp), %rsi (vec)
        self.imm8_reg(0, RSI, 16); // add $16, %rsi (data)
        self.mem_rbp(&[0x89], RSI, -64); // mov %rsi, -64(%rbp) (data)
        self.mem_rbp(&[0x8B], RAX, -40); // mov -40(%rbp), %rax (n)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "ur_sender");
        self.reg_op(&[0xFF], 1, RAX); // dec %rax (i = n - 1)
        self.local("ur_expand");
        self.mem_rbp(&[0x8B], RSI, -64); // mov -64(%rbp), %rsi (data)
        self.movzbq_indexed(R8, RSI); // movzbq (%rsi,%rax), %r8 (byte i)
        self.rr(&[0x89], RAX, RCX); // mov %rax, %rcx (i)
        self.shift_imm8(4, RCX, 3); // shl $3, %rcx (i * 8)
        self.rr(&[0x01], RSI, RCX); // add %rsi, %rcx (slot addr)
        self.mem_base(&[0x89], R8, RCX, 0); // mov %r8, (%rcx) (slot i)
        self.reg_op(&[0xFF], 1, RAX); // dec %rax (i--)
        self.jcc_local(CC_JNS, "ur_expand");
        // len = n.
        self.mem_rbp(&[0x8B], RCX, -40); // mov -40(%rbp), %rcx (n)
        self.mem_rbp(&[0x8B], RAX, -32); // mov -32(%rbp), %rax (vec)
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) (len)
        self.local("ur_sender");
        // Format "a.b.c.d:port" into the stack buffer with
        // `ferra_net_put_u32`; the cursor lives in -56(%rbp).
        self.mem_rbp(&[0x8D], RAX, -120); // lea -120(%rbp), %rax (buf)
        self.mem_rbp(&[0x89], RAX, -56); // mov %rax, -56(%rbp) (cursor)
        // Octet 1 (sockaddr+4), then '.'.
        self.mem_rbp(&[0x8B], RDI, -56); // mov -56(%rbp), %rdi (cursor)
        self.mem_rbp(&[0x0F, 0xB6], RSI, -76); // movzbq -76(%rbp), %rsi
        self.call_sym("ferra_net_put_u32");
        self.mem_rbp(&[0x89], RAX, -56); // mov %rax, -56(%rbp) (cursor)
        self.mem_rbp(&[0x8B], RAX, -56); // mov -56(%rbp), %rax
        self.bytes(&[0xC6, 0x00, 0x2E]); // movb $'.', (%rax)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_rbp(&[0x89], RAX, -56); // mov %rax, -56(%rbp)
        // Octet 2, then '.'.
        self.mem_rbp(&[0x8B], RDI, -56); // mov -56(%rbp), %rdi (cursor)
        self.mem_rbp(&[0x0F, 0xB6], RSI, -75); // movzbq -75(%rbp), %rsi
        self.call_sym("ferra_net_put_u32");
        self.mem_rbp(&[0x89], RAX, -56); // mov %rax, -56(%rbp) (cursor)
        self.mem_rbp(&[0x8B], RAX, -56); // mov -56(%rbp), %rax
        self.bytes(&[0xC6, 0x00, 0x2E]); // movb $'.', (%rax)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_rbp(&[0x89], RAX, -56); // mov %rax, -56(%rbp)
        // Octet 3, then '.'.
        self.mem_rbp(&[0x8B], RDI, -56); // mov -56(%rbp), %rdi (cursor)
        self.mem_rbp(&[0x0F, 0xB6], RSI, -74); // movzbq -74(%rbp), %rsi
        self.call_sym("ferra_net_put_u32");
        self.mem_rbp(&[0x89], RAX, -56); // mov %rax, -56(%rbp) (cursor)
        self.mem_rbp(&[0x8B], RAX, -56); // mov -56(%rbp), %rax
        self.bytes(&[0xC6, 0x00, 0x2E]); // movb $'.', (%rax)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_rbp(&[0x89], RAX, -56); // mov %rax, -56(%rbp)
        // Octet 4, then ':'.
        self.mem_rbp(&[0x8B], RDI, -56); // mov -56(%rbp), %rdi (cursor)
        self.mem_rbp(&[0x0F, 0xB6], RSI, -73); // movzbq -73(%rbp), %rsi
        self.call_sym("ferra_net_put_u32");
        self.mem_rbp(&[0x89], RAX, -56); // mov %rax, -56(%rbp) (cursor)
        self.mem_rbp(&[0x8B], RAX, -56); // mov -56(%rbp), %rax
        self.bytes(&[0xC6, 0x00, 0x3A]); // movb $':', (%rax)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_rbp(&[0x89], RAX, -56); // mov %rax, -56(%rbp)
        // Port: sin_port is network order — swap the bytes.
        self.mem_rbp(&[0x8B], RDI, -56); // mov -56(%rbp), %rdi (cursor)
        self.mem_rbp(&[0x0F, 0xB7], RAX, -78); // movzwq -78(%rbp), %rax
        self.bytes(&[0x66, 0xC1, 0xC0, 0x08]); // rol $8, %ax
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (port)
        self.call_sym("ferra_net_put_u32");
        self.mem_rbp(&[0x89], RAX, -56); // mov %rax, -56(%rbp) (cursor)
        // sender = String::from the buffer (len = cursor - buf).
        self.mem_rbp(&[0x8B], RAX, -56); // mov -56(%rbp), %rax (end)
        self.mem_rbp(&[0x8D], RCX, -120); // lea -120(%rbp), %rcx (buf)
        self.rr(&[0x2B], RAX, RCX); // sub %rcx, %rax (len = end - buf)
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (len)
        self.mem_rbp(&[0x8D], RDI, -120); // lea -120(%rbp), %rdi (buf)
        self.call_sym("ferra_string_from_bytes");
        self.mem_rbp(&[0x89], RAX, -56); // mov %rax, -56(%rbp) (sender)
        // Ok((vec, sender)): a 24-byte box [tag][vec][sender].
        self.mov_imm32_reg(RDI, 24);
        self.call_sym("ferra_alloc");
        self.mem_base(&[0xC7], 0, RAX, 0); // movq $0, (%rax) (tag 0)
        self.u32(0);
        self.mem_rbp(&[0x8B], RCX, -32); // mov -32(%rbp), %rcx (vec)
        self.mem_base(&[0x89], RCX, RAX, 8); // mov %rcx, 8(%rax)
        self.mem_rbp(&[0x8B], RCX, -56); // mov -56(%rbp), %rcx (sender)
        self.mem_base(&[0x89], RCX, RAX, 16); // mov %rcx, 16(%rax)
        self.b(0xC9); // leave
        self.ret();
        // EAGAIN: "would block" when nonblocking, "timed out"
        // when a read timeout is set, else the generic error.
        self.local("ur_eagain");
        self.emit_net_eagain(-8, 2, "ur_eagain_done", "ur_would_block", "ur_timed_out");
        self.local("ur_recv_err");
        self.mem_rbp(&[0x8B], RDI, -32); // mov -32(%rbp), %rdi (vec)
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_recv_err");
        self.local("ur_would_block");
        self.mem_rbp(&[0x8B], RDI, -32); // mov -32(%rbp), %rdi (vec)
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_would_block");
        self.local("ur_timed_out");
        self.mem_rbp(&[0x8B], RDI, -32); // mov -32(%rbp), %rdi (vec)
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_timed_out");
        self.local("ur_size_err");
        self.emit_net_err(".Lferra_net_readsize_err");
    }

    /// `std::net`: `ferra_net_close(box in %rdi)` — the
    /// `DropKind::NetSocket` finaliser: close the fd inside the
    /// box (never free the box itself — the slot drop does that
    /// like `Mutex` boxes). A null box or a negative fd is a
    /// no-op. Leaf, no frame.
    fn emit_net_close(&mut self) {
        self.sym("ferra_net_close");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JE, "nc_done");
        self.mem_base(&[0x8B], RAX, RDI, 0); // mov (%rdi), %rax (fd)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "nc_done");
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (fd)
        self.mov_imm32_reg(RAX, 3); // close
        self.syscall();
        self.local("nc_done");
        self.ret();
    }

    /// v4.2: `ferra_net_shutdown(box in %rdi, how in %rsi) ->
    /// Result<(), String>` — `shutdown(fd, how)` (0 = read, 1
    /// = write, 2 = both); any other `how` is
    /// `Err("invalid shutdown")`, a syscall failure is
    /// `Err("shutdown failed")`. Leaf, no frame.
    fn emit_net_shutdown(&mut self) {
        self.sym("ferra_net_shutdown");
        self.rr(&[0x85], RSI, RSI); // test %rsi, %rsi (how)
        self.jcc_local(CC_JS, "ns_invalid");
        self.mov_imm32_reg(RCX, 2);
        self.rr(&[0x39], RCX, RSI); // cmp %rcx, %rsi (how vs 2)
        self.jcc_local(CC_JA, "ns_invalid");
        self.mem_base(&[0x8B], RDI, RDI, 0); // mov (%rdi), %rdi (fd)
        self.mov_imm32_reg(RAX, 48); // shutdown
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "ns_err");
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (unit payload)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.call_sym("ferra_enum_new");
        self.ret();
        self.local("ns_invalid");
        self.lea_rip(RDI, ".Lferra_net_invalid_shutdown");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (Err payload)
        self.mov_imm32_reg(RDI, 1); // mov $1, %rdi (tag 1 = Err)
        self.call_sym("ferra_enum_new");
        self.ret();
        self.local("ns_err");
        self.lea_rip(RDI, ".Lferra_net_shutdown_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (Err payload)
        self.mov_imm32_reg(RDI, 1); // mov $1, %rdi (tag 1 = Err)
        self.call_sym("ferra_enum_new");
        self.ret();
    }

    /// v4.2: `ferra_net_clone(box in %rdi) -> Result<Box,
    /// String>` — `dup` the fd into a fresh 16-byte box that
    /// copies the old box's flags word (the dup'd fd shares
    /// the file status flags with the original, so the flags
    /// word stays accurate). A `dup` failure is
    /// `Err("clone failed")`. The caller (IR lowering) gives
    /// the Result the receiver's socket type. Leaf, no frame.
    fn emit_net_clone(&mut self) {
        self.sym("ferra_net_clone");
        self.rr(&[0x89], RDI, R10); // mov %rdi, %r10 (box)
        self.mem_base(&[0x8B], RDI, RDI, 0); // mov (%rdi), %rdi (fd)
        self.mov_imm32_reg(RAX, 32); // dup
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "nc_clone_err");
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (new fd)
        self.call_sym("ferra_net_box_new");
        self.mem_base(&[0x8B], RCX, R10, 8); // mov 8(%r10), %rcx (flags)
        self.mem_base(&[0x89], RCX, RAX, 8); // mov %rcx, 8(%rax) (flags)
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (payload)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.call_sym("ferra_enum_new");
        self.ret();
        self.local("nc_clone_err");
        self.lea_rip(RDI, ".Lferra_net_clone_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (Err payload)
        self.mov_imm32_reg(RDI, 1); // mov $1, %rdi (tag 1 = Err)
        self.call_sym("ferra_enum_new");
        self.ret();
    }

    /// v4.2: `ferra_net_set_read_timeout` /
    /// `ferra_net_set_write_timeout(box in %rdi, ms in %rsi)
    /// -> Result<(), String>` — `setsockopt(fd, SOL_SOCKET,
    /// SO_RCVTIMEO=20 / SO_SNDTIMEO=21, &timeval, 16)`. A
    /// negative `ms` is `Err("invalid timeout")`, a syscall
    /// failure is `Err("cannot set timeout")`. `ms == 0`
    /// disables the timeout (zero timeval) and clears the
    /// flags bit (bit 1 = read, bit 2 = write); `ms > 0` sets
    /// it. Frame (48 bytes): -8 box, -16 ms, -32 timeval sec,
    /// -24 timeval usec.
    fn emit_net_set_timeout(&mut self, read: bool) {
        if read {
            self.sym("ferra_net_set_read_timeout");
        } else {
            self.sym("ferra_net_set_write_timeout");
        }
        self.emit_net_frame(48);
        self.mem_rbp(&[0x89], RDI, -8); // mov %rdi, -8(%rbp) (box)
        self.mem_rbp(&[0x89], RSI, -16); // mov %rsi, -16(%rbp) (ms)
        self.rr(&[0x85], RSI, RSI); // test %rsi, %rsi (ms)
        self.jcc_local(CC_JS, "nt_invalid");
        // timeval: sec = ms / 1000, usec = (ms % 1000) * 1000.
        self.rr(&[0x89], RSI, RAX); // mov %rsi, %rax (ms)
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.mov_imm32_reg(RCX, 1000);
        self.reg_op(&[0xF7], 6, RCX); // div %rcx (rax = sec, rdx = rem)
        self.mem_rbp(&[0x89], RAX, -32); // mov %rax, -32(%rbp) (sec)
        self.rr(&[0x89], RDX, RAX); // mov %rdx, %rax (rem)
        self.bytes(&[0x48, 0x69, 0xC0, 0xE8, 0x03, 0x00, 0x00]); // imul $1000, %rax, %rax
        self.mem_rbp(&[0x89], RAX, -24); // mov %rax, -24(%rbp) (usec)
        // setsockopt(fd, SOL_SOCKET=1, opt, &timeval, 16).
        self.mem_rbp(&[0x8B], RAX, -8); // mov -8(%rbp), %rax (box)
        self.mem_base(&[0x8B], RAX, RAX, 0); // mov (%rax), %rax (fd)
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.mov_imm32_reg(RSI, 1); // SOL_SOCKET
        if read {
            self.mov_imm32_reg(RDX, 20); // SO_RCVTIMEO
        } else {
            self.mov_imm32_reg(RDX, 21); // SO_SNDTIMEO
        }
        self.mem_rbp(&[0x8D], R10, -32); // lea -32(%rbp), %r10 (timeval)
        self.mov_imm32_reg(R8, 16); // optlen
        self.mov_imm32_reg(RAX, 54); // setsockopt
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "nt_err");
        // Update the flags bit (set when ms > 0, clear when 0).
        self.mem_rbp(&[0x8B], RCX, -8); // mov -8(%rbp), %rcx (box)
        self.mem_base(&[0x8B], RDX, RCX, 8); // mov 8(%rcx), %rdx (flags)
        self.mem_rbp(&[0x8B], RAX, -16); // mov -16(%rbp), %rax (ms)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (ms)
        self.jcc_local(CC_JE, "nt_clear");
        if read {
            self.mov_imm32_reg(RCX, 2); // bit 1 (read timeout)
        } else {
            self.mov_imm32_reg(RCX, 4); // bit 2 (write timeout)
        }
        self.rr(&[0x09], RCX, RDX); // or %rcx, %rdx (set bit)
        self.jmp_local("nt_store");
        self.local("nt_clear");
        if read {
            self.mov_imm32_reg(RCX, 0xFFFF_FFFD); // ~2
        } else {
            self.mov_imm32_reg(RCX, 0xFFFF_FFFB); // ~4
        }
        self.rr(&[0x21], RCX, RDX); // and %rcx, %rdx (clear bit)
        self.local("nt_store");
        self.mem_rbp(&[0x8B], RCX, -8); // mov -8(%rbp), %rcx (box)
        self.mem_base(&[0x89], RDX, RCX, 8); // mov %rdx, 8(%rcx) (flags)
        self.emit_net_ok_unit_ret();
        self.local("nt_invalid");
        self.emit_net_err(".Lferra_net_invalid_timeout");
        self.local("nt_err");
        self.emit_net_err(".Lferra_net_set_timeout_err");
    }

    /// v4.2: `ferra_net_set_nonblocking(box in %rdi, enable in
    /// %rsi) -> Result<(), String>` — `fcntl(fd, F_GETFL)` then
    /// `fcntl(fd, F_SETFL, flags |/& ~O_NONBLOCK)`; either
    /// failure is `Err("cannot set nonblocking")`. The box's
    /// flags bit 0 tracks the mode. Leaf, no frame.
    fn emit_net_set_nonblocking(&mut self) {
        self.sym("ferra_net_set_nonblocking");
        self.rr(&[0x89], RDI, R10); // mov %rdi, %r10 (box)
        self.rr(&[0x89], RSI, R9); // mov %rsi, %r9 (enable)
        self.mem_base(&[0x8B], RDI, RDI, 0); // mov (%rdi), %rdi (fd)
        self.mov_imm32_reg(RAX, 72); // fcntl
        self.mov_imm32_reg(RSI, 3); // F_GETFL
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "nb_err");
        self.rr(&[0x89], RAX, RCX); // mov %rax, %rcx (flags)
        self.rr(&[0x85], R9, R9); // test %r9, %r9 (enable?)
        self.jcc_local(CC_JE, "nb_clear");
        self.mov_imm32_reg(RDX, 0x800); // O_NONBLOCK
        self.rr(&[0x09], RDX, RCX); // or %rdx, %rcx (set bit)
        self.jmp_local("nb_set");
        self.local("nb_clear");
        self.mov_imm32_reg(RDX, 0xFFFF_F7FF); // ~O_NONBLOCK
        self.rr(&[0x21], RDX, RCX); // and %rdx, %rcx (clear bit)
        self.local("nb_set");
        self.mem_base(&[0x8B], RDI, R10, 0); // mov (%r10), %rdi (fd)
        self.rr(&[0x89], RCX, RDX); // mov %rcx, %rdx (new flags)
        self.mov_imm32_reg(RSI, 4); // F_SETFL
        self.mov_imm32_reg(RAX, 72); // fcntl
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "nb_err");
        // Update the box's flags bit 0.
        self.mem_base(&[0x8B], RDX, R10, 8); // mov 8(%r10), %rdx (flags)
        self.rr(&[0x85], R9, R9); // test %r9, %r9 (enable?)
        self.jcc_local(CC_JE, "nb_clrbit");
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x09], RCX, RDX); // or %rcx, %rdx (set bit 0)
        self.jmp_local("nb_store");
        self.local("nb_clrbit");
        self.mov_imm32_reg(RCX, 0xFFFF_FFFE); // ~1
        self.rr(&[0x21], RCX, RDX); // and %rcx, %rdx (clear bit 0)
        self.local("nb_store");
        self.mem_base(&[0x89], RDX, R10, 8); // mov %rdx, 8(%r10) (flags)
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (unit payload)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.call_sym("ferra_enum_new");
        self.ret();
        self.local("nb_err");
        self.lea_rip(RDI, ".Lferra_net_set_nb_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (Err payload)
        self.mov_imm32_reg(RDI, 1); // mov $1, %rdi (tag 1 = Err)
        self.call_sym("ferra_enum_new");
        self.ret();
    }

    /// v4.2: `ferra_net_local_addr(box in %rdi) ->
    /// Result<String, String>` — `getsockname` into a 28-byte
    /// sockaddr, then format `"a.b.c.d:port"` (v4) or
    /// `"[ipv6]:port"` (v6, via `ferra_net_put_ipv6`). A
    /// syscall failure is `Err("cannot get local address")`.
    /// Frame (128 bytes): -8 box, -16 fd, -48 sockaddr (28
    /// bytes), -56 addrlen, -64 cursor, -112..-64 buffer (48
    /// bytes: the longest v6 form is 47).
    fn emit_net_local_addr(&mut self) {
        self.sym("ferra_net_local_addr");
        self.emit_net_frame(128);
        self.mem_rbp(&[0x89], RDI, -8); // mov %rdi, -8(%rbp) (box)
        // fd = *box.
        self.mem_rbp(&[0x8B], RAX, -8); // mov -8(%rbp), %rax (box)
        self.mem_base(&[0x8B], RAX, RAX, 0); // mov (%rax), %rax (fd)
        self.mem_rbp(&[0x89], RAX, -16); // mov %rax, -16(%rbp) (fd)
        // getsockname(fd, sockaddr, &addrlen).
        self.mem_rbp(&[0xC7], 0, -56); // movq $28, -56(%rbp) (addrlen)
        self.u32(28);
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mem_rbp(&[0x8D], RSI, -48); // lea -48(%rbp), %rsi (sockaddr)
        self.mem_rbp(&[0x8D], RDX, -56); // lea -56(%rbp), %rdx (&addrlen)
        self.mov_imm32_reg(RAX, 51); // getsockname
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "la_err");
        // Buffer cursor = buf.
        self.mem_rbp(&[0x8D], RAX, -112); // lea -112(%rbp), %rax (buf)
        self.mem_rbp(&[0x89], RAX, -64); // mov %rax, -64(%rbp) (cursor)
        // Dispatch on the family (sockaddr+0, 16-bit).
        self.mem_rbp(&[0x0F, 0xB7], RAX, -48); // movzwq -48(%rbp), %rax
        self.mov_imm32_reg(RCX, 2);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 2)
        self.jcc_local(CC_JE, "la_v4");
        self.mov_imm32_reg(RCX, 10);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 10)
        self.jcc_local(CC_JE, "la_v6");
        self.jmp_local("la_err");
        // v4: "a.b.c.d:port" (octets at sockaddr+4..+7).
        self.local("la_v4");
        self.mem_rbp(&[0x8B], RDI, -64); // mov -64(%rbp), %rdi (cursor)
        self.mem_rbp(&[0x0F, 0xB6], RSI, -44); // movzbq -44(%rbp), %rsi
        self.call_sym("ferra_net_put_u32");
        self.mem_rbp(&[0x89], RAX, -64); // mov %rax, -64(%rbp) (cursor)
        self.mem_rbp(&[0x8B], RAX, -64); // mov -64(%rbp), %rax
        self.bytes(&[0xC6, 0x00, 0x2E]); // movb $'.', (%rax)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_rbp(&[0x89], RAX, -64); // mov %rax, -64(%rbp)
        self.mem_rbp(&[0x8B], RDI, -64); // mov -64(%rbp), %rdi (cursor)
        self.mem_rbp(&[0x0F, 0xB6], RSI, -43); // movzbq -43(%rbp), %rsi
        self.call_sym("ferra_net_put_u32");
        self.mem_rbp(&[0x89], RAX, -64); // mov %rax, -64(%rbp) (cursor)
        self.mem_rbp(&[0x8B], RAX, -64); // mov -64(%rbp), %rax
        self.bytes(&[0xC6, 0x00, 0x2E]); // movb $'.', (%rax)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_rbp(&[0x89], RAX, -64); // mov %rax, -64(%rbp)
        self.mem_rbp(&[0x8B], RDI, -64); // mov -64(%rbp), %rdi (cursor)
        self.mem_rbp(&[0x0F, 0xB6], RSI, -42); // movzbq -42(%rbp), %rsi
        self.call_sym("ferra_net_put_u32");
        self.mem_rbp(&[0x89], RAX, -64); // mov %rax, -64(%rbp) (cursor)
        self.mem_rbp(&[0x8B], RAX, -64); // mov -64(%rbp), %rax
        self.bytes(&[0xC6, 0x00, 0x2E]); // movb $'.', (%rax)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_rbp(&[0x89], RAX, -64); // mov %rax, -64(%rbp)
        self.mem_rbp(&[0x8B], RDI, -64); // mov -64(%rbp), %rdi (cursor)
        self.mem_rbp(&[0x0F, 0xB6], RSI, -41); // movzbq -41(%rbp), %rsi
        self.call_sym("ferra_net_put_u32");
        self.mem_rbp(&[0x89], RAX, -64); // mov %rax, -64(%rbp) (cursor)
        self.mem_rbp(&[0x8B], RAX, -64); // mov -64(%rbp), %rax
        self.bytes(&[0xC6, 0x00, 0x3A]); // movb $':', (%rax)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_rbp(&[0x89], RAX, -64); // mov %rax, -64(%rbp)
        self.jmp_local("la_port");
        // v6: "[ipv6]:port" (address at sockaddr+8).
        self.local("la_v6");
        self.mem_rbp(&[0x8B], RAX, -64); // mov -64(%rbp), %rax (cursor)
        self.bytes(&[0xC6, 0x00, 0x5B]); // movb $'[', (%rax)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_rbp(&[0x89], RAX, -64); // mov %rax, -64(%rbp)
        self.mem_rbp(&[0x8D], RDI, -40); // lea -40(%rbp), %rdi (addr)
        self.mem_rbp(&[0x8B], RSI, -64); // mov -64(%rbp), %rsi (cursor)
        self.call_sym("ferra_net_put_ipv6");
        self.mem_rbp(&[0x89], RAX, -64); // mov %rax, -64(%rbp) (cursor)
        self.mem_rbp(&[0x8B], RAX, -64); // mov -64(%rbp), %rax
        self.bytes(&[0xC6, 0x00, 0x5D]); // movb $']', (%rax)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.bytes(&[0xC6, 0x00, 0x3A]); // movb $':', (%rax)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_rbp(&[0x89], RAX, -64); // mov %rax, -64(%rbp)
        // Port: network order at sockaddr+2 — swap the bytes.
        self.local("la_port");
        self.mem_rbp(&[0x8B], RDI, -64); // mov -64(%rbp), %rdi (cursor)
        self.mem_rbp(&[0x0F, 0xB7], RAX, -46); // movzwq -46(%rbp), %rax
        self.bytes(&[0x66, 0xC1, 0xC0, 0x08]); // rol $8, %ax
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (port)
        self.call_sym("ferra_net_put_u32");
        self.mem_rbp(&[0x89], RAX, -64); // mov %rax, -64(%rbp) (cursor)
        // sender = String::from the buffer (len = cursor - buf).
        self.mem_rbp(&[0x8B], RAX, -64); // mov -64(%rbp), %rax (end)
        self.mem_rbp(&[0x8D], RCX, -112); // lea -112(%rbp), %rcx (buf)
        self.rr(&[0x2B], RAX, RCX); // sub %rcx, %rax (len = end - buf)
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (len)
        self.mem_rbp(&[0x8D], RDI, -112); // lea -112(%rbp), %rdi (buf)
        self.call_sym("ferra_string_from_bytes");
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (payload)
        self.emit_net_ok_ret();
        self.local("la_err");
        self.emit_net_err(".Lferra_net_local_addr_err");
    }

    // ---------- `std::net` on Windows (docs/design/NET.md §1.9) ----------
    //
    // Winsock 2 (`ws2_32.dll`) variants of the socket helpers
    // above, with the same internal System V signatures, box
    // layout (`[SOCKET:8][flags:8]`), `Result` boxes and fixed
    // error strings as Linux. Differences that matter:
    // `SOCKET` is a 64-bit handle and `INVALID_SOCKET` is -1
    // (checked with a full-width compare, never a sign test);
    // int-returning calls fail with `SOCKET_ERROR` (-1 in
    // `%eax`); `AF_INET6` is 23, `SOL_SOCKET` is 0xFFFF,
    // `SO_REUSEADDR` is 4, `IPV6_V6ONLY` is 27, timeouts are a
    // `DWORD` of milliseconds (`SO_RCVTIMEO` 0x1006 /
    // `SO_SNDTIMEO` 0x1005), and non-blocking mode is
    // `ioctlsocket(FIONBIO)` instead of `fcntl(O_NONBLOCK)`.
    // `WSAStartup` runs lazily, once, under an SRWLOCK
    // (`ferra_win_wsa_init`), so programs that never open a
    // socket never initialise Winsock. There is no
    // `WSACleanup`: process exit tears Winsock down, the same
    // policy as every other runtime resource here.

    /// `cmp $imm32, %eax` — the `SOCKET_ERROR` (-1) check for
    /// int-returning Winsock calls (the upper 32 bits of `%rax`
    /// are undefined for an `int` return, so a 64-bit compare
    /// against -1 would be wrong).
    fn cmp_eax_imm32(&mut self, imm: u32) {
        self.b(0x3D); // cmp $imm32, %eax
        self.u32(imm);
    }

    /// Windows only: `ferra_win_wsa_init() -> %rax` (0 = ready,
    /// -1 = `WSAStartup` failed). Lazy and once-only: an
    /// SRWLOCK (`ferra_wsa_lock`) serialises first use from
    /// any thread, `ferra_wsa_ready` records success. A failure
    /// leaves the flag clear, so a later call retries. Frame
    /// (432 bytes): -8 result, -424..-17 `WSADATA` (408 bytes).
    fn emit_win_wsa_init(&mut self) {
        self.sym("ferra_win_wsa_init");
        self.emit_net_frame(432);
        self.mem_rbp(&[0xC7], 0, -8); // movq $0, -8(%rbp) (result)
        self.u32(0);
        self.lea_rip(RCX, "ferra_wsa_lock");
        self.win_prologue(0);
        self.win_call("AcquireSRWLockExclusive");
        self.load_rip(RAX, "ferra_wsa_ready");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (ready?)
        self.jcc_local(CC_JNE, "wsa_release");
        // WSAStartup(MAKEWORD(2, 2), &wsadata).
        self.mov_imm32_reg(RCX, 0x0202);
        self.mem_rbp(&[0x8D], RDX, -424); // lea -424(%rbp), %rdx
        self.win_prologue(0);
        self.win_call("WSAStartup");
        self.bytes(&[0x85, 0xC0]); // test %eax, %eax (0 = success)
        self.jcc_local(CC_JE, "wsa_ready_set");
        self.mem_rbp(&[0xC7], 0, -8); // movq $-1, -8(%rbp) (result)
        self.u32(0xFFFF_FFFF);
        self.jmp_local("wsa_release");
        self.local("wsa_ready_set");
        self.mov_imm32_reg(RAX, 1);
        self.store_rip(RAX, "ferra_wsa_ready");
        self.local("wsa_release");
        self.lea_rip(RCX, "ferra_wsa_lock");
        self.win_prologue(0);
        self.win_call("ReleaseSRWLockExclusive");
        self.mem_rbp(&[0x8B], RAX, -8); // mov -8(%rbp), %rax (result)
        self.b(0xC9); // leave
        self.ret();
    }

    /// Windows analogue of `emit_net_eagain`: classify a failed
    /// Winsock call via `WSAGetLastError`. `WSAEWOULDBLOCK`
    /// (10035, non-blocking) and `WSAETIMEDOUT` (10060, a
    /// `SO_RCVTIMEO`/`SO_SNDTIMEO` expiry) both route through
    /// the box flags word exactly like Linux `EAGAIN`:
    /// non-blocking bit 0 → `would_block`, else the
    /// `timeout_bit` (2 = read, 4 = write) → `timed_out`, else
    /// fall through to `done` (the generic error path the
    /// caller writes next). Any other error code also falls
    /// through to `done`. `check` is this site's scratch label.
    /// Clobbers `%rax`, `%rcx`, `%rdx`; must be emitted
    /// immediately after the failing call, before any other
    /// Winsock call can overwrite the last-error code.
    fn emit_win_net_eagain(
        &mut self,
        box_slot: i32,
        timeout_bit: u32,
        check: &'static str,
        done: &'static str,
        would_block: &'static str,
        timed_out: &'static str,
    ) {
        self.win_prologue(0);
        self.win_call("WSAGetLastError"); // eax = WSA error code
        self.cmp_eax_imm32(10035); // WSAEWOULDBLOCK
        self.jcc_local(CC_JE, check);
        self.cmp_eax_imm32(10060); // WSAETIMEDOUT
        self.jcc_local(CC_JE, check);
        self.jmp_local(done);
        self.local(check);
        self.mem_rbp(&[0x8B], RCX, box_slot); // mov box_slot(%rbp), %rcx (box)
        self.mem_base(&[0x8B], RDX, RCX, 8); // mov 8(%rcx), %rdx (flags)
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x85], RCX, RDX); // test $1, %rdx (nonblocking?)
        self.jcc_local(CC_JNE, would_block);
        self.mov_imm32_reg(RCX, timeout_bit);
        self.rr(&[0x85], RCX, RDX); // test $bit, %rdx (timeout set?)
        self.jcc_local(CC_JNE, timed_out);
        self.local(done);
    }

    /// Windows only: format the sockaddr at `sockaddr_disp`
    /// (`%rbp`-relative) as `"a.b.c.d:port"` (AF_INET) or
    /// `"[ipv6]:port"` (AF_INET6 = 23) at the cursor in
    /// `cursor_slot`, advancing the cursor past the port. The
    /// caller initialises the cursor to its buffer start and
    /// defines `err` (unknown family). Used by
    /// `ferra_net_udp_recv_from` and `ferra_net_local_addr`;
    /// the sockaddr layouts match Linux field-for-field
    /// (family/port/address at the same offsets), only the
    /// AF_INET6 value differs.
    fn emit_win_format_addr(
        &mut self,
        sockaddr_disp: i32,
        cursor_slot: i32,
        v4: &'static str,
        v6: &'static str,
        port: &'static str,
        err: &'static str,
    ) {
        self.mem_rbp(&[0x0F, 0xB7], RAX, sockaddr_disp); // movzwq family, %rax
        self.mov_imm32_reg(RCX, 2); // AF_INET
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 2)
        self.jcc_local(CC_JE, v4);
        self.mov_imm32_reg(RCX, 23); // AF_INET6 (Windows)
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 23)
        self.jcc_local(CC_JE, v6);
        self.jmp_local(err);
        // v4: four octets at sockaddr+4..+7, then ':'.
        self.local(v4);
        for i in 0..4 {
            self.mem_rbp(&[0x8B], RDI, cursor_slot); // cursor
            self.mem_rbp(&[0x0F, 0xB6], RSI, sockaddr_disp + 4 + i); // octet
            self.call_sym("ferra_net_put_u32");
            self.mem_rbp(&[0x89], RAX, cursor_slot); // cursor = end
            self.mem_rbp(&[0x8B], RAX, cursor_slot);
            self.bytes(&[0xC6, 0x00, if i < 3 { 0x2E } else { 0x3A }]); // '.' / ':'
            self.reg_op(&[0xFF], 0, RAX); // inc %rax
            self.mem_rbp(&[0x89], RAX, cursor_slot);
        }
        self.jmp_local(port);
        // v6: '[' + RFC 5952 form (address at sockaddr+8) + "]:".
        self.local(v6);
        self.mem_rbp(&[0x8B], RAX, cursor_slot);
        self.bytes(&[0xC6, 0x00, 0x5B]); // movb $'[', (%rax)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_rbp(&[0x89], RAX, cursor_slot);
        self.mem_rbp(&[0x8D], RDI, sockaddr_disp + 8); // addr
        self.mem_rbp(&[0x8B], RSI, cursor_slot); // cursor
        self.call_sym("ferra_net_put_ipv6");
        self.mem_rbp(&[0x89], RAX, cursor_slot);
        self.mem_rbp(&[0x8B], RAX, cursor_slot);
        self.bytes(&[0xC6, 0x00, 0x5D]); // movb $']', (%rax)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.bytes(&[0xC6, 0x00, 0x3A]); // movb $':', (%rax)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_rbp(&[0x89], RAX, cursor_slot);
        // Port: network order at sockaddr+2 — swap the bytes.
        self.local(port);
        self.mem_rbp(&[0x8B], RDI, cursor_slot); // cursor
        self.mem_rbp(&[0x0F, 0xB7], RAX, sockaddr_disp + 2); // sin_port
        self.bytes(&[0x66, 0xC1, 0xC0, 0x08]); // rol $8, %ax
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (port)
        self.call_sym("ferra_net_put_u32");
        self.mem_rbp(&[0x89], RAX, cursor_slot); // cursor = end
    }

    /// Windows `ferra_net_tcp_bind` / `ferra_net_udp_bind`
    /// (addr in %rdi) -> `Result<Socket, String>`: parse,
    /// `WSAStartup` (lazy), `socket` + `bind` (+ `listen` for
    /// TCP). Same 112-byte frame as Linux. The reuse option
    /// differs by design: Linux `SO_REUSEADDR` lets a TCP
    /// listener rebind past `TIME_WAIT` but never allows two
    /// simultaneous listeners, while Windows `SO_REUSEADDR`
    /// *does* allow a duplicate bind — so the TCP listener
    /// sets `SO_EXCLUSIVEADDRUSE` instead, preserving the
    /// Ferra-level "second bind fails" semantics. UDP keeps
    /// `SO_REUSEADDR` (duplicate UDP binds are allowed on
    /// Linux too). Option failures are ignored, as on Linux.
    fn emit_net_bind_win(&mut self, udp: bool) {
        let (bad, sock4, sock, sockaddr, sa4, bind, close_err, bind_err) = if udp {
            (
                "wub_bad_addr",
                "wub_sock4",
                "wub_sock",
                "wub_sockaddr",
                "wub_sa4",
                "wub_bind",
                "wub_close_err",
                "wub_bind_err",
            )
        } else {
            (
                "wtb_bad_addr",
                "wtb_sock4",
                "wtb_sock",
                "wtb_sockaddr",
                "wtb_sa4",
                "wtb_bind",
                "wtb_close_err",
                "wtb_bind_err",
            )
        };
        if udp {
            self.sym("ferra_net_udp_bind");
        } else {
            self.sym("ferra_net_tcp_bind");
        }
        self.emit_net_frame(112);
        self.mem_rbp(&[0x89], RDI, -8); // mov %rdi, -8(%rbp) (addr)
        self.mem_rbp(&[0x8D], RSI, -64); // lea -64(%rbp), %rsi (parse-out)
        self.call_sym("ferra_net_parse_addr");
        self.mem_rbp(&[0x89], RAX, -24); // mov %rax, -24(%rbp) (family)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (family)
        self.jcc_local(CC_JE, bad);
        self.call_sym("ferra_win_wsa_init");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (WSA ready?)
        self.jcc_local(CC_JNE, bind_err);
        // socket(family == 1 ? AF_INET=2 : AF_INET6=23, type, 0).
        self.mem_rbp(&[0x8B], RAX, -24); // mov -24(%rbp), %rax (family)
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 1)
        self.jcc_local(CC_JE, sock4);
        self.mov_imm32_reg(RCX, 23); // AF_INET6 (Windows)
        self.jmp_local(sock);
        self.local(sock4);
        self.mov_imm32_reg(RCX, 2); // AF_INET
        self.local(sock);
        self.mov_imm32_reg(RDX, if udp { 2 } else { 1 }); // SOCK_DGRAM / STREAM
        self.bytes(&[0x45, 0x31, 0xC0]); // xor %r8d, %r8d (protocol 0)
        self.win_prologue(0);
        self.win_call("socket");
        self.cmp_imm32_reg(RAX, 0xFFFF_FFFF); // INVALID_SOCKET?
        self.jcc_local(CC_JE, bind_err);
        self.mem_rbp(&[0x89], RAX, -16); // mov %rax, -16(%rbp) (socket)
        if udp {
            // WSAIoctl(s, SIO_UDP_CONNRESET=0x9800000C, &FALSE,
            // 4, NULL, 0, &bytes, NULL, NULL): Winsock otherwise
            // fails a later `recvfrom` with WSAECONNRESET when
            // an earlier `sendto` drew an ICMP port-unreachable
            // — Linux never does that, and a DNS-style client
            // would see a spurious `Err("recv failed")`. The
            // result is ignored (older Winsock may not support
            // the ioctl; binding proceeds regardless).
            self.mem_rbp(&[0xC7], 0, -40); // movq $0, -40(%rbp) (FALSE)
            self.u32(0);
            self.mem_rbp(&[0x8B], RCX, -16); // socket
            self.mov_imm32_reg(RDX, 0x9800_000C); // SIO_UDP_CONNRESET
            self.mem_rbp(&[0x8D], R8, -40); // &FALSE
            self.mov_imm32_reg(R9, 4); // cbInBuffer
            self.mem_rbp(&[0x8D], RAX, -32); // &bytes returned (stack arg 7)
            self.win_prologue(5);
            self.mov_imm32_rsp(32, 0); // lpvOutBuffer = NULL
            self.mov_imm32_rsp(40, 0); // cbOutBuffer = 0
            self.mov_reg_rsp(RAX, 48); // lpcbBytesReturned
            self.mov_imm32_rsp(56, 0); // lpOverlapped = NULL
            self.mov_imm32_rsp(64, 0); // lpCompletionRoutine = NULL
            self.win_call("WSAIoctl");
        }
        // setsockopt(s, SOL_SOCKET=0xFFFF, reuse-opt, &optval, 4);
        // the result is ignored — binding proceeds regardless.
        self.mem_rbp(&[0xC7], 0, -40); // movq $1, -40(%rbp) (optval)
        self.u32(1);
        self.mem_rbp(&[0x8B], RCX, -16); // mov -16(%rbp), %rcx (socket)
        self.mov_imm32_reg_zext(RDX, 0xFFFF); // SOL_SOCKET
        if udp {
            self.mov_imm32_reg(R8, 4); // SO_REUSEADDR (Windows)
        } else {
            self.mov_imm32_reg(R8, 0xFFFF_FFFB); // SO_EXCLUSIVEADDRUSE (~4)
        }
        self.mem_rbp(&[0x8D], R9, -40); // lea -40(%rbp), %r9 (&optval)
        self.win_prologue(1);
        self.mov_imm32_rsp(32, 4); // optlen
        self.win_call("setsockopt");
        // v6 only: setsockopt(s, IPPROTO_IPV6=41,
        // IPV6_V6ONLY=27 (Windows; 26 on Linux), &optval, 4).
        self.mem_rbp(&[0x8B], RAX, -24); // mov -24(%rbp), %rax (family)
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 1)
        self.jcc_local(CC_JE, sockaddr);
        self.mem_rbp(&[0x8B], RCX, -16); // socket
        self.mov_imm32_reg(RDX, 41); // IPPROTO_IPV6
        self.mov_imm32_reg(R8, 27); // IPV6_V6ONLY (Windows)
        self.mem_rbp(&[0x8D], R9, -40); // &optval
        self.win_prologue(1);
        self.mov_imm32_rsp(32, 4); // optlen
        self.win_call("setsockopt");
        // Build the sockaddr (v4: 16 bytes, v6: 28 bytes).
        self.local(sockaddr);
        self.mem_rbp(&[0x8B], RAX, -24); // family
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 1)
        self.jcc_local(CC_JE, sa4);
        self.mem_rbp(&[0x8D], RDI, -64); // addr
        self.mem_rbp(&[0x8B], RSI, -48); // port
        self.mem_rbp(&[0x8D], RDX, -96); // sockaddr
        self.call_sym("ferra_net_sockaddr6");
        self.mov_imm32_reg(R10, 28); // socklen
        self.jmp_local(bind);
        self.local(sa4);
        self.mem_rbp(&[0x8B], RAX, -64); // ip
        self.rr(&[0x89], RAX, RDI);
        self.mem_rbp(&[0x8B], RAX, -48); // port
        self.rr(&[0x89], RAX, RSI);
        self.mem_rbp(&[0x8D], RDX, -96); // sockaddr
        self.call_sym("ferra_net_sockaddr");
        self.mov_imm32_reg(R10, 16); // socklen
        self.local(bind);
        self.mem_rbp(&[0x8B], RCX, -16); // socket
        self.mem_rbp(&[0x8D], RDX, -96); // sockaddr
        self.rr(&[0x89], R10, R8); // mov %r10, %r8 (socklen)
        self.win_prologue(0);
        self.win_call("bind");
        self.cmp_eax_imm32(0xFFFF_FFFF); // SOCKET_ERROR?
        self.jcc_local(CC_JE, close_err);
        if !udp {
            // listen(s, 128).
            self.mem_rbp(&[0x8B], RCX, -16); // socket
            self.mov_imm32_reg(RDX, 128); // backlog
            self.win_prologue(0);
            self.win_call("listen");
            self.cmp_eax_imm32(0xFFFF_FFFF); // SOCKET_ERROR?
            self.jcc_local(CC_JE, close_err);
        }
        self.mem_rbp(&[0x8B], RDI, -16); // socket
        self.call_sym("ferra_net_box_new");
        self.rr(&[0x89], RAX, RSI); // payload
        self.emit_net_ok_ret();
        self.local(close_err);
        self.mem_rbp(&[0x8B], RCX, -16); // socket
        self.win_prologue(0);
        self.win_call("closesocket");
        self.local(bind_err);
        self.emit_net_err(".Lferra_net_bind_err");
        self.local(bad);
        self.emit_net_err(".Lferra_net_invalid_addr");
    }

    fn emit_net_tcp_bind_win(&mut self) {
        self.emit_net_bind_win(false);
    }

    fn emit_net_udp_bind_win(&mut self) {
        self.emit_net_bind_win(true);
    }

    /// Windows `ferra_net_tcp_accept` (listener box in %rdi)
    /// -> `Result<TcpStream, String>`: one blocking `accept`
    /// (no peer address). The accepted socket is forced back
    /// to blocking mode with `ioctlsocket(FIONBIO, 0)`:
    /// Winsock accepted sockets inherit the listener's
    /// properties (including non-blocking mode), while Linux
    /// `accept` does not inherit `O_NONBLOCK` — and the new
    /// box's flags word starts at 0 either way. Frame (48
    /// bytes): -8 box, -16 socket, -24 FIONBIO mode.
    fn emit_net_tcp_accept_win(&mut self) {
        self.sym("ferra_net_tcp_accept");
        self.emit_net_frame(48);
        self.mem_rbp(&[0x89], RDI, -8); // box
        self.mem_base(&[0x8B], RCX, RDI, 0); // mov (%rdi), %rcx (socket)
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx (no addr)
        self.bytes(&[0x45, 0x31, 0xC0]); // xor %r8d, %r8d (no addrlen)
        self.win_prologue(0);
        self.win_call("accept");
        self.cmp_imm32_reg(RAX, 0xFFFF_FFFF); // INVALID_SOCKET?
        self.jcc_local(CC_JE, "wta_eagain");
        self.mem_rbp(&[0x89], RAX, -16); // socket
        self.mem_rbp(&[0xC7], 0, -24); // movq $0, -24(%rbp) (blocking)
        self.u32(0);
        self.rr(&[0x89], RAX, RCX); // socket
        self.mov_imm32_reg(RDX, 0x8004_667E); // FIONBIO
        self.mem_rbp(&[0x8D], R8, -24); // &mode
        self.win_prologue(0);
        self.win_call("ioctlsocket"); // result ignored
        self.mem_rbp(&[0x8B], RDI, -16); // socket
        self.call_sym("ferra_net_box_new");
        self.rr(&[0x89], RAX, RSI); // payload
        self.emit_net_ok_ret();
        // WSAEWOULDBLOCK on a nonblocking listener is "would
        // block"; anything else (incl. a timeout code, which
        // accept does not produce) is the generic error.
        self.local("wta_eagain");
        self.emit_win_net_eagain(-8, 2, "wta_check", "wta_done", "wta_wb", "wta_err");
        self.local("wta_err");
        self.emit_net_err(".Lferra_net_accept_err");
        self.local("wta_wb");
        self.emit_net_err(".Lferra_net_would_block");
    }

    /// Windows `ferra_net_tcp_connect` (addr in %rdi) ->
    /// `Result<TcpStream, String>`: parse, lazy `WSAStartup`,
    /// `socket` + blocking `connect`. Same frame as bind.
    fn emit_net_tcp_connect_win(&mut self) {
        self.sym("ferra_net_tcp_connect");
        self.emit_net_frame(112);
        self.mem_rbp(&[0x89], RDI, -8); // addr
        self.mem_rbp(&[0x8D], RSI, -64); // parse-out
        self.call_sym("ferra_net_parse_addr");
        self.mem_rbp(&[0x89], RAX, -24); // family
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (family)
        self.jcc_local(CC_JE, "wtc_bad_addr");
        self.call_sym("ferra_win_wsa_init");
        self.rr(&[0x85], RAX, RAX); // WSA ready?
        self.jcc_local(CC_JNE, "wtc_conn_err");
        self.mem_rbp(&[0x8B], RAX, -24); // family
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 1)
        self.jcc_local(CC_JE, "wtc_sock4");
        self.mov_imm32_reg(RCX, 23); // AF_INET6 (Windows)
        self.jmp_local("wtc_sock");
        self.local("wtc_sock4");
        self.mov_imm32_reg(RCX, 2); // AF_INET
        self.local("wtc_sock");
        self.mov_imm32_reg(RDX, 1); // SOCK_STREAM
        self.bytes(&[0x45, 0x31, 0xC0]); // xor %r8d, %r8d (protocol 0)
        self.win_prologue(0);
        self.win_call("socket");
        self.cmp_imm32_reg(RAX, 0xFFFF_FFFF); // INVALID_SOCKET?
        self.jcc_local(CC_JE, "wtc_conn_err");
        self.mem_rbp(&[0x89], RAX, -16); // socket
        self.mem_rbp(&[0x8B], RAX, -24); // family
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 1)
        self.jcc_local(CC_JE, "wtc_sa4");
        self.mem_rbp(&[0x8D], RDI, -64); // addr
        self.mem_rbp(&[0x8B], RSI, -48); // port
        self.mem_rbp(&[0x8D], RDX, -96); // sockaddr
        self.call_sym("ferra_net_sockaddr6");
        self.mov_imm32_reg(R10, 28); // socklen
        self.jmp_local("wtc_connect");
        self.local("wtc_sa4");
        self.mem_rbp(&[0x8B], RAX, -64); // ip
        self.rr(&[0x89], RAX, RDI);
        self.mem_rbp(&[0x8B], RAX, -48); // port
        self.rr(&[0x89], RAX, RSI);
        self.mem_rbp(&[0x8D], RDX, -96); // sockaddr
        self.call_sym("ferra_net_sockaddr");
        self.mov_imm32_reg(R10, 16); // socklen
        self.local("wtc_connect");
        self.mem_rbp(&[0x8B], RCX, -16); // socket
        self.mem_rbp(&[0x8D], RDX, -96); // sockaddr
        self.rr(&[0x89], R10, R8); // socklen
        self.win_prologue(0);
        self.win_call("connect");
        self.cmp_eax_imm32(0xFFFF_FFFF); // SOCKET_ERROR?
        self.jcc_local(CC_JE, "wtc_close_err");
        self.mem_rbp(&[0x8B], RDI, -16); // socket
        self.call_sym("ferra_net_box_new");
        self.rr(&[0x89], RAX, RSI); // payload
        self.emit_net_ok_ret();
        self.local("wtc_close_err");
        self.mem_rbp(&[0x8B], RCX, -16); // socket
        self.win_prologue(0);
        self.win_call("closesocket");
        self.local("wtc_conn_err");
        self.emit_net_err(".Lferra_net_connect_err");
        self.local("wtc_bad_addr");
        self.emit_net_err(".Lferra_net_invalid_addr");
    }

    /// Windows `ferra_net_tcp_read` (stream box in %rdi, max
    /// in %rsi) -> `Result<Vec<u8>, String>`: ONE `recv` into
    /// a `Vec` of capacity `max`, then the same backwards
    /// byte-to-slot expansion as Linux. `recv` returning 0 is
    /// EOF (empty `Vec`), `SOCKET_ERROR` classifies through
    /// `emit_win_net_eagain`. Same 64-byte frame as Linux.
    fn emit_net_tcp_read_win(&mut self) {
        self.sym("ferra_net_tcp_read");
        self.emit_net_frame(64);
        self.mem_rbp(&[0x89], RDI, -8); // box
        self.mem_rbp(&[0x89], RSI, -24); // max
        self.rr(&[0x85], RSI, RSI); // test %rsi, %rsi (max)
        self.jcc_local(CC_JLE, "wtr_size_err");
        self.mem_rbp(&[0x8B], RAX, -8); // box
        self.mem_base(&[0x8B], RAX, RAX, 0); // socket
        self.mem_rbp(&[0x89], RAX, -16); // socket
        self.mem_rbp(&[0x8B], RAX, -24); // max
        self.shift_imm8(4, RAX, 3); // shl $3, %rax
        self.imm8_reg(0, RAX, 16); // add $16, %rax
        self.rr(&[0x89], RAX, RDI);
        self.call_sym("ferra_alloc");
        self.mem_rbp(&[0x89], RAX, -32); // vec
        self.mem_base(&[0xC7], 0, RAX, 0); // len = 0
        self.u32(0);
        self.mem_rbp(&[0x8B], RCX, -24); // max
        self.mem_base(&[0x89], RCX, RAX, 8); // cap = max
        // n = recv(s, vec + 16, max, 0).
        self.mem_rbp(&[0x8B], RCX, -16); // socket
        self.mem_rbp(&[0x8B], RDX, -32); // vec
        self.imm8_reg(0, RDX, 16); // data
        self.mem_rbp(&[0x8B], R8, -24); // max
        self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d (flags 0)
        self.win_prologue(0);
        self.win_call("recv");
        self.cmp_eax_imm32(0xFFFF_FFFF); // SOCKET_ERROR?
        self.jcc_local(CC_JE, "wtr_eagain");
        self.zext_eax(); // n (an int return)
        self.mem_rbp(&[0x89], RAX, -40); // n
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (n)
        self.jcc_local(CC_JE, "wtr_done"); // n == 0: EOF, empty Vec
        self.mem_rbp(&[0x8B], RSI, -32); // vec
        self.imm8_reg(0, RSI, 16); // data
        self.mem_rbp(&[0x89], RSI, -48); // data
        self.mem_rbp(&[0x8B], RAX, -40); // n
        self.reg_op(&[0xFF], 1, RAX); // dec %rax (i = n - 1)
        self.local("wtr_expand");
        self.mem_rbp(&[0x8B], RSI, -48); // data
        self.movzbq_indexed(R8, RSI); // byte i
        self.rr(&[0x89], RAX, RCX); // i
        self.shift_imm8(4, RCX, 3); // i * 8
        self.rr(&[0x01], RSI, RCX); // slot addr
        self.mem_base(&[0x89], R8, RCX, 0); // slot i = byte i
        self.reg_op(&[0xFF], 1, RAX); // dec %rax (i--)
        self.jcc_local(CC_JNS, "wtr_expand");
        self.mem_rbp(&[0x8B], RCX, -40); // n
        self.mem_rbp(&[0x8B], RAX, -32); // vec
        self.mem_base(&[0x89], RCX, RAX, 0); // len = n
        self.local("wtr_done");
        self.mem_rbp(&[0x8B], RSI, -32); // vec
        self.emit_net_ok_ret();
        self.local("wtr_eagain");
        self.emit_win_net_eagain(-8, 2, "wtr_check", "wtr_done_err", "wtr_wb", "wtr_to");
        self.local("wtr_read_err");
        self.mem_rbp(&[0x8B], RDI, -32); // vec
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_read_err");
        self.local("wtr_wb");
        self.mem_rbp(&[0x8B], RDI, -32); // vec
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_would_block");
        self.local("wtr_to");
        self.mem_rbp(&[0x8B], RDI, -32); // vec
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_timed_out");
        self.local("wtr_size_err");
        self.emit_net_err(".Lferra_net_readsize_err");
    }

    /// Windows `ferra_net_tcp_write_all` (stream box in %rdi,
    /// slots in %rsi, len in %rdx) -> `Result<(), String>`:
    /// pack the `Vec<u8>` slots, then loop `send` until
    /// everything is out (a `send` returning 0 is an error,
    /// as on Linux). Each `send` is capped at 1 GiB because
    /// Winsock takes an `int` length where Linux `write`
    /// takes `size_t`. Same 64-byte frame as Linux.
    fn emit_net_tcp_write_all_win(&mut self) {
        self.sym("ferra_net_tcp_write_all");
        self.emit_net_frame(64);
        self.mem_rbp(&[0x89], RDI, -8); // box
        self.mem_rbp(&[0x89], RSI, -24); // slots
        self.mem_rbp(&[0x89], RDX, -32); // len
        self.mem_rbp(&[0x8B], RAX, -8); // box
        self.mem_base(&[0x8B], RAX, RAX, 0); // socket
        self.mem_rbp(&[0x89], RAX, -16); // socket
        self.mem_rbp(&[0x8B], RAX, -32); // len
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (len)
        self.jcc_local(CC_JE, "wtw_ok");
        self.rr(&[0x89], RAX, RDI); // len
        self.call_sym("ferra_alloc");
        self.mem_rbp(&[0x89], RAX, -40); // packed
        self.bytes(&[0x31, 0xC9]); // xor %ecx, %ecx (i = 0)
        self.local("wtw_pack");
        self.mem_rbp(&[0x3B], RCX, -32); // cmp len, %rcx (i)
        self.jcc_local(CC_JAE, "wtw_pack_done");
        self.mem_rbp(&[0x8B], RSI, -24); // slots
        self.rr(&[0x89], RCX, RAX); // i
        self.shift_imm8(4, RAX, 3); // i * 8
        self.rr(&[0x01], RSI, RAX); // slot addr
        self.mem_base(&[0x8B], RAX, RAX, 0); // slot
        self.mem_rbp(&[0x8B], RSI, -40); // packed
        self.bytes(&[0x88, 0x04, 0x0E]); // mov %al, (%rsi,%rcx)
        self.reg_op(&[0xFF], 0, RCX); // inc %rcx (i++)
        self.jmp_local("wtw_pack");
        self.local("wtw_pack_done");
        self.mem_rbp(&[0xC7], 0, -48); // done = 0
        self.u32(0);
        self.local("wtw_loop");
        self.mem_rbp(&[0x8B], RAX, -48); // done
        self.mem_rbp(&[0x3B], RAX, -32); // cmp len, %rax (done)
        self.jcc_local(CC_JAE, "wtw_free_ok");
        self.mem_rbp(&[0x8B], RCX, -16); // socket
        self.mem_rbp(&[0x8B], RDX, -40); // packed
        self.mem_rbp(&[0x03], RDX, -48); // + done
        self.mem_rbp(&[0x8B], R8, -32); // len
        self.mem_rbp(&[0x2B], R8, -48); // - done (remaining)
        self.mov_imm32_reg(RAX, 0x4000_0000); // 1 GiB cap (int length)
        self.rr(&[0x39], RAX, R8); // cmp %rax, %r8 (remaining vs cap)
        self.jcc_local(CC_JBE, "wtw_send");
        self.rr(&[0x89], RAX, R8); // remaining = cap
        self.local("wtw_send");
        self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d (flags 0)
        self.win_prologue(0);
        self.win_call("send");
        self.cmp_eax_imm32(0xFFFF_FFFF); // SOCKET_ERROR?
        self.jcc_local(CC_JE, "wtw_eagain");
        self.bytes(&[0x85, 0xC0]); // test %eax, %eax (sent)
        self.jcc_local(CC_JE, "wtw_err"); // 0 with len > 0: error
        self.zext_eax();
        self.mem_rbp(&[0x01], RAX, -48); // done += n
        self.jmp_local("wtw_loop");
        self.local("wtw_free_ok");
        self.mem_rbp(&[0x8B], RDI, -40); // packed
        self.call_sym("ferra_free");
        self.local("wtw_ok");
        self.emit_net_ok_unit_ret();
        self.local("wtw_eagain");
        self.emit_win_net_eagain(-8, 4, "wtw_check", "wtw_done_err", "wtw_wb", "wtw_to");
        self.local("wtw_err");
        self.mem_rbp(&[0x8B], RDI, -40); // packed
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_write_err");
        self.local("wtw_wb");
        self.mem_rbp(&[0x8B], RDI, -40); // packed
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_would_block");
        self.local("wtw_to");
        self.mem_rbp(&[0x8B], RDI, -40); // packed
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_timed_out");
    }

    /// Windows `ferra_net_tcp_write_str` (stream box in %rdi,
    /// str in %rsi) -> `Result<(), String>`: like
    /// `ferra_net_tcp_write_all`, but the string's bytes are
    /// already packed. Same 48-byte frame as Linux.
    fn emit_net_tcp_write_str_win(&mut self) {
        self.sym("ferra_net_tcp_write_str");
        self.emit_net_frame(48);
        self.mem_rbp(&[0x89], RDI, -8); // box
        self.mem_rbp(&[0x89], RSI, -24); // str
        self.mem_base(&[0x8B], RAX, RSI, -8); // len
        self.mem_rbp(&[0x89], RAX, -32); // len
        self.mem_rbp(&[0x8B], RAX, -8); // box
        self.mem_base(&[0x8B], RAX, RAX, 0); // socket
        self.mem_rbp(&[0x89], RAX, -16); // socket
        self.mem_rbp(&[0x8B], RAX, -32); // len
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (len)
        self.jcc_local(CC_JE, "wts_ok");
        self.mem_rbp(&[0xC7], 0, -40); // done = 0
        self.u32(0);
        self.local("wts_loop");
        self.mem_rbp(&[0x8B], RAX, -40); // done
        self.mem_rbp(&[0x3B], RAX, -32); // cmp len, %rax (done)
        self.jcc_local(CC_JAE, "wts_ok");
        self.mem_rbp(&[0x8B], RCX, -16); // socket
        self.mem_rbp(&[0x8B], RDX, -24); // str
        self.mem_rbp(&[0x03], RDX, -40); // + done
        self.mem_rbp(&[0x8B], R8, -32); // len
        self.mem_rbp(&[0x2B], R8, -40); // - done (remaining)
        self.mov_imm32_reg(RAX, 0x4000_0000); // 1 GiB cap (int length)
        self.rr(&[0x39], RAX, R8); // cmp %rax, %r8 (remaining vs cap)
        self.jcc_local(CC_JBE, "wts_send");
        self.rr(&[0x89], RAX, R8); // remaining = cap
        self.local("wts_send");
        self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d (flags 0)
        self.win_prologue(0);
        self.win_call("send");
        self.cmp_eax_imm32(0xFFFF_FFFF); // SOCKET_ERROR?
        self.jcc_local(CC_JE, "wts_eagain");
        self.bytes(&[0x85, 0xC0]); // test %eax, %eax (sent)
        self.jcc_local(CC_JE, "wts_err"); // 0 with len > 0: error
        self.zext_eax();
        self.mem_rbp(&[0x01], RAX, -40); // done += n
        self.jmp_local("wts_loop");
        self.local("wts_ok");
        self.emit_net_ok_unit_ret();
        self.local("wts_eagain");
        self.emit_win_net_eagain(-8, 4, "wts_check", "wts_done_err", "wts_wb", "wts_to");
        self.local("wts_err");
        self.emit_net_err(".Lferra_net_write_err");
        self.local("wts_wb");
        self.emit_net_err(".Lferra_net_would_block");
        self.local("wts_to");
        self.emit_net_err(".Lferra_net_timed_out");
    }

    /// Windows `ferra_net_udp_send_to` (socket box in %rdi,
    /// slots in %rsi, len in %rdx, addr in %rcx) ->
    /// `Result<i32, String>`: pack the slots, then loop
    /// `sendto` until everything is out, exactly like Linux
    /// (an empty payload sends one empty datagram and returns
    /// 0). A payload over `i32::MAX` is `Err("send failed")`
    /// up front — Winsock takes an `int` length, and a real
    /// datagram that large fails in the kernel on both OSes.
    /// Same 160-byte frame as Linux.
    fn emit_net_udp_send_to_win(&mut self) {
        self.sym("ferra_net_udp_send_to");
        self.emit_net_frame(160);
        self.mem_rbp(&[0x89], RDI, -8); // box
        self.mem_rbp(&[0x89], RSI, -24); // slots
        self.mem_rbp(&[0x89], RDX, -32); // len
        self.mem_rbp(&[0x89], RCX, -40); // addr
        self.mem_rbp(&[0x8B], RDI, -40); // addr
        self.mem_rbp(&[0x8D], RSI, -112); // parse-out
        self.call_sym("ferra_net_parse_addr");
        self.mem_rbp(&[0x89], RAX, -48); // family
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (family)
        self.jcc_local(CC_JE, "wus_bad_addr");
        self.mem_rbp(&[0x8B], RAX, -8); // box
        self.mem_base(&[0x8B], RAX, RAX, 0); // socket
        self.mem_rbp(&[0x89], RAX, -16); // socket
        self.mem_rbp(&[0x8B], RAX, -48); // family
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (family vs 1)
        self.jcc_local(CC_JE, "wus_sa4");
        self.mem_rbp(&[0x8D], RDI, -112); // addr
        self.mem_rbp(&[0x8B], RSI, -96); // port
        self.mem_rbp(&[0x8D], RDX, -144); // sockaddr
        self.call_sym("ferra_net_sockaddr6");
        self.mem_rbp(&[0xC7], 0, -56); // socklen = 28
        self.u32(28);
        self.jmp_local("wus_sa_done");
        self.local("wus_sa4");
        self.mem_rbp(&[0x8B], RAX, -112); // ip
        self.rr(&[0x89], RAX, RDI);
        self.mem_rbp(&[0x8B], RAX, -96); // port
        self.rr(&[0x89], RAX, RSI);
        self.mem_rbp(&[0x8D], RDX, -144); // sockaddr
        self.call_sym("ferra_net_sockaddr");
        self.mem_rbp(&[0xC7], 0, -56); // socklen = 16
        self.u32(16);
        self.local("wus_sa_done");
        self.mem_rbp(&[0x8B], RAX, -32); // len
        self.mov_imm32_reg(RCX, 0x7FFF_FFFF); // i32::MAX
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (len vs max)
        self.jcc_local(CC_JA, "wus_err_no_free");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (len)
        self.jcc_local(CC_JE, "wus_empty");
        self.rr(&[0x89], RAX, RDI); // len
        self.call_sym("ferra_alloc");
        self.mem_rbp(&[0x89], RAX, -64); // packed
        self.bytes(&[0x31, 0xC9]); // xor %ecx, %ecx (i = 0)
        self.local("wus_pack");
        self.mem_rbp(&[0x3B], RCX, -32); // cmp len, %rcx (i)
        self.jcc_local(CC_JAE, "wus_pack_done");
        self.mem_rbp(&[0x8B], RSI, -24); // slots
        self.rr(&[0x89], RCX, RAX); // i
        self.shift_imm8(4, RAX, 3); // i * 8
        self.rr(&[0x01], RSI, RAX); // slot addr
        self.mem_base(&[0x8B], RAX, RAX, 0); // slot
        self.mem_rbp(&[0x8B], RSI, -64); // packed
        self.bytes(&[0x88, 0x04, 0x0E]); // mov %al, (%rsi,%rcx)
        self.reg_op(&[0xFF], 0, RCX); // inc %rcx (i++)
        self.jmp_local("wus_pack");
        self.local("wus_pack_done");
        self.mem_rbp(&[0xC7], 0, -72); // done = 0
        self.u32(0);
        self.local("wus_loop");
        self.mem_rbp(&[0x8B], RAX, -72); // done
        self.mem_rbp(&[0x3B], RAX, -32); // cmp len, %rax (done)
        self.jcc_local(CC_JAE, "wus_free_ok");
        // sendto(s, packed + done, len - done, 0, sockaddr, socklen).
        self.mem_rbp(&[0x8B], RCX, -16); // socket
        self.mem_rbp(&[0x8B], RDX, -64); // packed
        self.mem_rbp(&[0x03], RDX, -72); // + done
        self.mem_rbp(&[0x8B], R8, -32); // len
        self.mem_rbp(&[0x2B], R8, -72); // - done
        self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d (flags 0)
        self.mem_rbp(&[0x8D], RAX, -144); // sockaddr (stack arg 5)
        self.mem_rbp(&[0x8B], R10, -56); // socklen (stack arg 6)
        self.win_prologue(2);
        self.mov_reg_rsp(RAX, 32);
        self.mov_reg_rsp(R10, 40);
        self.win_call("sendto");
        self.cmp_eax_imm32(0xFFFF_FFFF); // SOCKET_ERROR?
        self.jcc_local(CC_JE, "wus_eagain");
        self.bytes(&[0x85, 0xC0]); // test %eax, %eax (sent)
        self.jcc_local(CC_JE, "wus_err"); // 0 with len > 0: error
        self.zext_eax();
        self.mem_rbp(&[0x01], RAX, -72); // done += n
        self.jmp_local("wus_loop");
        self.local("wus_free_ok");
        self.mem_rbp(&[0x8B], RDI, -64); // packed
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RSI, -72); // sent (payload)
        self.emit_net_ok_ret();
        self.local("wus_empty");
        self.mem_rbp(&[0x8B], RCX, -16); // socket
        self.mem_rbp(&[0x8B], RDX, -24); // slots (dummy buffer)
        self.bytes(&[0x45, 0x31, 0xC0]); // xor %r8d, %r8d (len 0)
        self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d (flags 0)
        self.mem_rbp(&[0x8D], RAX, -144); // sockaddr (stack arg 5)
        self.mem_rbp(&[0x8B], R10, -56); // socklen (stack arg 6)
        self.win_prologue(2);
        self.mov_reg_rsp(RAX, 32);
        self.mov_reg_rsp(R10, 40);
        self.win_call("sendto");
        self.cmp_eax_imm32(0xFFFF_FFFF); // SOCKET_ERROR?
        self.jcc_local(CC_JE, "wus_empty_eagain");
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (sent = 0)
        self.emit_net_ok_ret();
        self.local("wus_eagain");
        self.emit_win_net_eagain(-8, 4, "wus_check", "wus_done_err", "wus_wb", "wus_to");
        self.local("wus_err");
        self.mem_rbp(&[0x8B], RDI, -64); // packed
        self.call_sym("ferra_free");
        self.local("wus_err_no_free");
        self.emit_net_err(".Lferra_net_send_err");
        self.local("wus_wb");
        self.mem_rbp(&[0x8B], RDI, -64); // packed
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_would_block");
        self.local("wus_to");
        self.mem_rbp(&[0x8B], RDI, -64); // packed
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_timed_out");
        self.local("wus_empty_eagain");
        self.emit_win_net_eagain(
            -8,
            4,
            "wus_empty_check",
            "wus_empty_done",
            "wus_wb_nf",
            "wus_to_nf",
        );
        self.jmp_local("wus_err_no_free");
        self.local("wus_wb_nf");
        self.emit_net_err(".Lferra_net_would_block");
        self.local("wus_to_nf");
        self.emit_net_err(".Lferra_net_timed_out");
        self.local("wus_bad_addr");
        self.emit_net_err(".Lferra_net_invalid_addr");
    }

    /// Windows `ferra_net_udp_recv_from` (socket box in %rdi,
    /// max in %rsi) -> `Result<(Vec<u8>, String), String>`:
    /// one `recvfrom`; the payload `Vec` is built like
    /// `ferra_net_tcp_read` (oversized datagrams are truncated
    /// by the kernel — note Winsock instead fails an oversized
    /// datagram with `WSAEMSGSIZE` and discards it, which
    /// surfaces here as `Err("recv failed")`; see
    /// docs/design/NET.md §1.9). The sender is formatted as
    /// `"a.b.c.d:port"` or `"[ipv6]:port"` from a full 28-byte
    /// sockaddr (the Linux helper requests only 16 bytes and
    /// formats v4 only). Frame (176 bytes): -8 box, -16
    /// socket, -24 max, -32 vec, -40 n, -48 addrlen, -56
    /// cursor (then sender), -64 data, -96 sockaddr (28
    /// bytes), -160 sender buffer (64 bytes).
    fn emit_net_udp_recv_from_win(&mut self) {
        self.sym("ferra_net_udp_recv_from");
        self.emit_net_frame(176);
        self.mem_rbp(&[0x89], RDI, -8); // box
        self.mem_rbp(&[0x89], RSI, -24); // max
        self.rr(&[0x85], RSI, RSI); // test %rsi, %rsi (max)
        self.jcc_local(CC_JLE, "wur_size_err");
        self.mem_rbp(&[0x8B], RAX, -8); // box
        self.mem_base(&[0x8B], RAX, RAX, 0); // socket
        self.mem_rbp(&[0x89], RAX, -16); // socket
        self.mem_rbp(&[0x8B], RAX, -24); // max
        self.shift_imm8(4, RAX, 3); // shl $3, %rax
        self.imm8_reg(0, RAX, 16); // add $16, %rax
        self.rr(&[0x89], RAX, RDI);
        self.call_sym("ferra_alloc");
        self.mem_rbp(&[0x89], RAX, -32); // vec
        self.mem_base(&[0xC7], 0, RAX, 0); // len = 0
        self.u32(0);
        self.mem_rbp(&[0x8B], RCX, -24); // max
        self.mem_base(&[0x89], RCX, RAX, 8); // cap = max
        // n = recvfrom(s, vec + 16, max, 0, sockaddr, &addrlen).
        self.mem_rbp(&[0xC7], 0, -48); // addrlen = 28
        self.u32(28);
        self.mem_rbp(&[0x8B], RCX, -16); // socket
        self.mem_rbp(&[0x8B], RDX, -32); // vec
        self.imm8_reg(0, RDX, 16); // data
        self.mem_rbp(&[0x8B], R8, -24); // max
        self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d (flags 0)
        self.mem_rbp(&[0x8D], RAX, -96); // sockaddr (stack arg 5)
        self.mem_rbp(&[0x8D], R10, -48); // &addrlen (stack arg 6)
        self.win_prologue(2);
        self.mov_reg_rsp(RAX, 32);
        self.mov_reg_rsp(R10, 40);
        self.win_call("recvfrom");
        self.cmp_eax_imm32(0xFFFF_FFFF); // SOCKET_ERROR?
        self.jcc_local(CC_JE, "wur_eagain");
        self.zext_eax(); // n (an int return)
        self.mem_rbp(&[0x89], RAX, -40); // n
        self.mem_rbp(&[0x8B], RSI, -32); // vec
        self.imm8_reg(0, RSI, 16); // data
        self.mem_rbp(&[0x89], RSI, -64); // data
        self.mem_rbp(&[0x8B], RAX, -40); // n
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (n)
        self.jcc_local(CC_JE, "wur_sender");
        self.reg_op(&[0xFF], 1, RAX); // dec %rax (i = n - 1)
        self.local("wur_expand");
        self.mem_rbp(&[0x8B], RSI, -64); // data
        self.movzbq_indexed(R8, RSI); // byte i
        self.rr(&[0x89], RAX, RCX); // i
        self.shift_imm8(4, RCX, 3); // i * 8
        self.rr(&[0x01], RSI, RCX); // slot addr
        self.mem_base(&[0x89], R8, RCX, 0); // slot i = byte i
        self.reg_op(&[0xFF], 1, RAX); // dec %rax (i--)
        self.jcc_local(CC_JNS, "wur_expand");
        self.mem_rbp(&[0x8B], RCX, -40); // n
        self.mem_rbp(&[0x8B], RAX, -32); // vec
        self.mem_base(&[0x89], RCX, RAX, 0); // len = n
        self.local("wur_sender");
        self.mem_rbp(&[0x8D], RAX, -160); // sender buffer
        self.mem_rbp(&[0x89], RAX, -56); // cursor
        self.emit_win_format_addr(-96, -56, "wur_v4", "wur_v6", "wur_port", "wur_recv_err");
        self.mem_rbp(&[0x8B], RAX, -56); // end
        self.mem_rbp(&[0x8D], RCX, -160); // buffer
        self.rr(&[0x2B], RAX, RCX); // len = end - buffer
        self.rr(&[0x89], RAX, RSI); // len
        self.mem_rbp(&[0x8D], RDI, -160); // buffer
        self.call_sym("ferra_string_from_bytes");
        self.mem_rbp(&[0x89], RAX, -56); // sender
        // Ok((vec, sender)): a 24-byte box [tag][vec][sender].
        self.mov_imm32_reg(RDI, 24);
        self.call_sym("ferra_alloc");
        self.mem_base(&[0xC7], 0, RAX, 0); // tag 0
        self.u32(0);
        self.mem_rbp(&[0x8B], RCX, -32); // vec
        self.mem_base(&[0x89], RCX, RAX, 8);
        self.mem_rbp(&[0x8B], RCX, -56); // sender
        self.mem_base(&[0x89], RCX, RAX, 16);
        self.b(0xC9); // leave
        self.ret();
        self.local("wur_eagain");
        self.emit_win_net_eagain(-8, 2, "wur_check", "wur_done_err", "wur_wb", "wur_to");
        self.local("wur_recv_err");
        self.mem_rbp(&[0x8B], RDI, -32); // vec
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_recv_err");
        self.local("wur_wb");
        self.mem_rbp(&[0x8B], RDI, -32); // vec
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_would_block");
        self.local("wur_to");
        self.mem_rbp(&[0x8B], RDI, -32); // vec
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_timed_out");
        self.local("wur_size_err");
        self.emit_net_err(".Lferra_net_readsize_err");
    }

    /// Windows `ferra_net_close` (box in %rdi): the
    /// `DropKind::NetSocket` finaliser — `closesocket` the
    /// handle inside the box (never free the box itself). A
    /// null box or `INVALID_SOCKET` (-1) is a no-op; unlike a
    /// Linux fd, a `SOCKET` is not sign-checked. Leaf.
    fn emit_net_close_win(&mut self) {
        self.sym("ferra_net_close");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi (box)
        self.jcc_local(CC_JE, "wnc_done");
        self.mem_base(&[0x8B], RCX, RDI, 0); // socket
        self.cmp_imm32_reg(RCX, 0xFFFF_FFFF); // INVALID_SOCKET?
        self.jcc_local(CC_JE, "wnc_done");
        self.win_prologue(0);
        self.win_call("closesocket");
        self.local("wnc_done");
        self.ret();
    }

    /// Windows `ferra_net_shutdown` (box in %rdi, how in
    /// %rsi) -> `Result<(), String>`: `shutdown(s, how)` with
    /// the same 0/1/2 validation and error strings as Linux
    /// (`SD_RECEIVE`/`SD_SEND`/`SD_BOTH` are also 0/1/2).
    /// Frame (32 bytes): -8 box.
    fn emit_net_shutdown_win(&mut self) {
        self.sym("ferra_net_shutdown");
        self.emit_net_frame(32);
        self.mem_rbp(&[0x89], RDI, -8); // box
        self.rr(&[0x85], RSI, RSI); // test %rsi, %rsi (how)
        self.jcc_local(CC_JS, "wns_invalid");
        self.mov_imm32_reg(RCX, 2);
        self.rr(&[0x39], RCX, RSI); // cmp %rcx, %rsi (how vs 2)
        self.jcc_local(CC_JA, "wns_invalid");
        self.rr(&[0x89], RSI, RDX); // how
        self.mem_base(&[0x8B], RCX, RDI, 0); // socket
        self.win_prologue(0);
        self.win_call("shutdown");
        self.cmp_eax_imm32(0xFFFF_FFFF); // SOCKET_ERROR?
        self.jcc_local(CC_JE, "wns_err");
        self.emit_net_ok_unit_ret();
        self.local("wns_invalid");
        self.emit_net_err(".Lferra_net_invalid_shutdown");
        self.local("wns_err");
        self.emit_net_err(".Lferra_net_shutdown_err");
    }

    /// Windows `ferra_net_clone` (box in %rdi) ->
    /// `Result<Box, String>`: duplicate the socket with
    /// `WSADuplicateSocketW` + `WSASocketW(FROM_PROTOCOL_INFO,
    /// ...)` (the `try_clone` route Rust std uses; there is
    /// no `dup` for sockets), into a fresh box copying the
    /// flags word. The `WSAPROTOCOL_INFOW` buffer is 1024
    /// bytes (the struct itself is ~604). Frame (1088 bytes):
    /// -8 box, -1056..-33 protocol info.
    fn emit_net_clone_win(&mut self) {
        self.sym("ferra_net_clone");
        self.emit_net_frame(1088);
        self.mem_rbp(&[0x89], RDI, -8); // box
        self.win_prologue(0);
        self.win_call("GetCurrentProcessId");
        self.zext_eax(); // pid (a DWORD return)
        self.rr(&[0x89], RAX, RDX); // pid
        self.mem_rbp(&[0x8B], RAX, -8); // box
        self.mem_base(&[0x8B], RCX, RAX, 0); // socket
        self.mem_rbp(&[0x8D], R8, -1056); // &protocol info
        self.win_prologue(0);
        self.win_call("WSADuplicateSocketW");
        self.cmp_eax_imm32(0xFFFF_FFFF); // SOCKET_ERROR?
        self.jcc_local(CC_JE, "wnl_err");
        // WSASocketW(FROM_PROTOCOL_INFO=-1, -1, -1, &info, 0,
        // WSA_FLAG_OVERLAPPED=1 — the attribute `socket()`
        // sockets carry by default).
        self.mov_imm32_reg(RCX, 0xFFFF_FFFF);
        self.mov_imm32_reg(RDX, 0xFFFF_FFFF);
        self.mov_imm32_reg(R8, 0xFFFF_FFFF);
        self.mem_rbp(&[0x8D], R9, -1056); // &protocol info
        self.win_prologue(2);
        self.mov_imm32_rsp(32, 0); // group
        self.mov_imm32_rsp(40, 1); // WSA_FLAG_OVERLAPPED
        self.win_call("WSASocketW");
        self.cmp_imm32_reg(RAX, 0xFFFF_FFFF); // INVALID_SOCKET?
        self.jcc_local(CC_JE, "wnl_err");
        self.rr(&[0x89], RAX, RDI); // new socket
        self.call_sym("ferra_net_box_new");
        self.mem_rbp(&[0x8B], RCX, -8); // old box
        self.mem_base(&[0x8B], RCX, RCX, 8); // flags
        self.mem_base(&[0x89], RCX, RAX, 8); // flags (copied)
        self.rr(&[0x89], RAX, RSI); // payload
        self.emit_net_ok_ret();
        self.local("wnl_err");
        self.emit_net_err(".Lferra_net_clone_err");
    }

    /// Windows `ferra_net_set_read_timeout` /
    /// `ferra_net_set_write_timeout` (box in %rdi, ms in
    /// %rsi) -> `Result<(), String>`: `setsockopt(s,
    /// SOL_SOCKET=0xFFFF, SO_RCVTIMEO=0x1006 /
    /// SO_SNDTIMEO=0x1005, &dword_ms, 4)` — Winsock takes a
    /// `DWORD` of milliseconds where Linux takes a `timeval`.
    /// Same validation, flags bits and error strings as
    /// Linux; `ms == 0` disables the timeout on both. (The
    /// read/write label sets differ here; the Linux helper
    /// reuses one label set for both, in both compilers.)
    /// Frame (48 bytes): -8 box, -16 ms, -24 optval.
    fn emit_net_set_timeout_win(&mut self, read: bool) {
        let (invalid, clear, store, err) = if read {
            ("wnt_r_invalid", "wnt_r_clear", "wnt_r_store", "wnt_r_err")
        } else {
            ("wnt_w_invalid", "wnt_w_clear", "wnt_w_store", "wnt_w_err")
        };
        if read {
            self.sym("ferra_net_set_read_timeout");
        } else {
            self.sym("ferra_net_set_write_timeout");
        }
        self.emit_net_frame(48);
        self.mem_rbp(&[0x89], RDI, -8); // box
        self.mem_rbp(&[0x89], RSI, -16); // ms
        self.rr(&[0x85], RSI, RSI); // test %rsi, %rsi (ms)
        self.jcc_local(CC_JS, invalid);
        self.mem_rbp(&[0x89], RSI, -24); // optval = ms (DWORD)
        self.mem_base(&[0x8B], RCX, RDI, 0); // socket
        self.mov_imm32_reg_zext(RDX, 0xFFFF); // SOL_SOCKET
        self.mov_imm32_reg(R8, if read { 0x1006 } else { 0x1005 });
        self.mem_rbp(&[0x8D], R9, -24); // &optval
        self.win_prologue(1);
        self.mov_imm32_rsp(32, 4); // optlen
        self.win_call("setsockopt");
        self.cmp_eax_imm32(0xFFFF_FFFF); // SOCKET_ERROR?
        self.jcc_local(CC_JE, err);
        // Update the flags bit (set when ms > 0, clear when 0).
        self.mem_rbp(&[0x8B], RCX, -8); // box
        self.mem_base(&[0x8B], RDX, RCX, 8); // flags
        self.mem_rbp(&[0x8B], RAX, -16); // ms
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (ms)
        self.jcc_local(CC_JE, clear);
        self.mov_imm32_reg(RCX, if read { 2 } else { 4 }); // timeout bit
        self.rr(&[0x09], RCX, RDX); // or %rcx, %rdx (set bit)
        self.jmp_local(store);
        self.local(clear);
        self.mov_imm32_reg(RCX, if read { 0xFFFF_FFFD } else { 0xFFFF_FFFB });
        self.rr(&[0x21], RCX, RDX); // and %rcx, %rdx (clear bit)
        self.local(store);
        self.mem_rbp(&[0x8B], RCX, -8); // box
        self.mem_base(&[0x89], RDX, RCX, 8); // flags
        self.emit_net_ok_unit_ret();
        self.local(invalid);
        self.emit_net_err(".Lferra_net_invalid_timeout");
        self.local(err);
        self.emit_net_err(".Lferra_net_set_timeout_err");
    }

    /// Windows `ferra_net_set_nonblocking` (box in %rdi,
    /// enable in %rsi) -> `Result<(), String>`:
    /// `ioctlsocket(s, FIONBIO=0x8004667E, &mode)` with mode
    /// 1/0, where Linux flips `O_NONBLOCK` via `fcntl`. The
    /// box's flags bit 0 tracks the mode, as on Linux. Frame
    /// (48 bytes): -8 box, -16 enable, -24 mode.
    fn emit_net_set_nonblocking_win(&mut self) {
        self.sym("ferra_net_set_nonblocking");
        self.emit_net_frame(48);
        self.mem_rbp(&[0x89], RDI, -8); // box
        self.mem_rbp(&[0x89], RSI, -16); // enable
        self.mem_rbp(&[0xC7], 0, -24); // mode = 0 (blocking)
        self.u32(0);
        self.rr(&[0x85], RSI, RSI); // test %rsi, %rsi (enable?)
        self.jcc_local(CC_JE, "wnb_call");
        self.mem_rbp(&[0xC7], 0, -24); // mode = 1 (nonblocking)
        self.u32(1);
        self.local("wnb_call");
        self.mem_base(&[0x8B], RCX, RDI, 0); // socket
        self.mov_imm32_reg(RDX, 0x8004_667E); // FIONBIO
        self.mem_rbp(&[0x8D], R8, -24); // &mode
        self.win_prologue(0);
        self.win_call("ioctlsocket");
        self.cmp_eax_imm32(0xFFFF_FFFF); // SOCKET_ERROR?
        self.jcc_local(CC_JE, "wnb_err");
        self.mem_rbp(&[0x8B], RCX, -8); // box
        self.mem_base(&[0x8B], RDX, RCX, 8); // flags
        self.mem_rbp(&[0x8B], RAX, -16); // enable
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (enable?)
        self.jcc_local(CC_JE, "wnb_clrbit");
        self.mov_imm32_reg(RCX, 1);
        self.rr(&[0x09], RCX, RDX); // or %rcx, %rdx (set bit 0)
        self.jmp_local("wnb_store");
        self.local("wnb_clrbit");
        self.mov_imm32_reg(RCX, 0xFFFF_FFFE); // ~1
        self.rr(&[0x21], RCX, RDX); // and %rcx, %rdx (clear bit 0)
        self.local("wnb_store");
        self.mem_rbp(&[0x8B], RCX, -8); // box
        self.mem_base(&[0x89], RDX, RCX, 8); // flags
        self.emit_net_ok_unit_ret();
        self.local("wnb_err");
        self.emit_net_err(".Lferra_net_set_nb_err");
    }

    /// Windows `ferra_net_local_addr` (box in %rdi) ->
    /// `Result<String, String>`: `getsockname` into a 28-byte
    /// sockaddr, formatted `"a.b.c.d:port"` / `"[ipv6]:port"`
    /// (AF_INET6 = 23). Same 128-byte frame as Linux.
    fn emit_net_local_addr_win(&mut self) {
        self.sym("ferra_net_local_addr");
        self.emit_net_frame(128);
        self.mem_rbp(&[0x89], RDI, -8); // box
        self.mem_base(&[0x8B], RCX, RDI, 0); // socket
        self.mem_rbp(&[0xC7], 0, -56); // addrlen = 28
        self.u32(28);
        self.mem_rbp(&[0x8D], RDX, -48); // sockaddr
        self.mem_rbp(&[0x8D], R8, -56); // &addrlen
        self.win_prologue(0);
        self.win_call("getsockname");
        self.cmp_eax_imm32(0xFFFF_FFFF); // SOCKET_ERROR?
        self.jcc_local(CC_JE, "wla_err");
        self.mem_rbp(&[0x8D], RAX, -112); // buffer
        self.mem_rbp(&[0x89], RAX, -64); // cursor
        self.emit_win_format_addr(-48, -64, "wla_v4", "wla_v6", "wla_port", "wla_err");
        self.mem_rbp(&[0x8B], RAX, -64); // end
        self.mem_rbp(&[0x8D], RCX, -112); // buffer
        self.rr(&[0x2B], RAX, RCX); // len = end - buffer
        self.rr(&[0x89], RAX, RSI); // len
        self.mem_rbp(&[0x8D], RDI, -112); // buffer
        self.call_sym("ferra_string_from_bytes");
        self.rr(&[0x89], RAX, RSI); // payload
        self.emit_net_ok_ret();
        self.local("wla_err");
        self.emit_net_err(".Lferra_net_local_addr_err");
    }

    /// `std::net`: `ferra_utf8_validate(ptr in %rdi, len in
    /// %rsi) -> %rax` (1 = valid UTF-8, 0 = invalid). Full
    /// validation: overlong forms (C0/C1, E0 below A0, F0 below
    /// 90), surrogates (ED above 9F), and code points above
    /// U+10FFFF (F4 above 8F, F5+) are rejected; lone
    /// continuations and truncated sequences are rejected. Leaf,
    /// no calls; `%rdi` is reused as a constant scratch after
    /// the cursor is set up.
    fn emit_net_utf8_validate(&mut self) {
        self.sym("ferra_utf8_validate");
        // %rax = cursor, %rcx = end, %r8 = byte, %r9 =
        // remaining continuations, %r10 = second-byte low,
        // %rdx = second-byte high (then constant scratch).
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax (cursor)
        self.rr(&[0x89], RDI, RCX); // mov %rdi, %rcx (end)
        self.rr(&[0x01], RSI, RCX); // add %rsi, %rcx (end = ptr + len)
        self.local("uv_loop");
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (cursor vs end)
        self.jcc_local(CC_JAE, "uv_valid");
        self.movzbq_base(R8, RAX); // movzbq (%rax), %r8 (byte)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (cursor++)
        // ASCII fast path.
        self.mov_imm32_reg(RDX, 0x80);
        self.rr(&[0x39], RDX, R8); // cmp %rdx, %r8 (byte vs 0x80)
        self.jcc_local(CC_JB, "uv_loop");
        // 0x80..0xC1 (continuation / overlong): invalid.
        self.mov_imm32_reg(RDX, 0xC2);
        self.rr(&[0x39], RDX, R8); // cmp %rdx, %r8 (byte vs 0xC2)
        self.jcc_local(CC_JB, "uv_invalid");
        // 0xC2..0xDF: 2-byte; 0xE0..0xEF: 3-byte; 0xF0..0xF4:
        // 4-byte; 0xF5+: invalid.
        self.mov_imm32_reg(RDX, 0xE0);
        self.rr(&[0x39], RDX, R8); // cmp %rdx, %r8 (byte vs 0xE0)
        self.jcc_local(CC_JB, "uv_two");
        self.mov_imm32_reg(RDX, 0xF0);
        self.rr(&[0x39], RDX, R8); // cmp %rdx, %r8 (byte vs 0xF0)
        self.jcc_local(CC_JB, "uv_three");
        self.mov_imm32_reg(RDX, 0xF4);
        self.rr(&[0x39], RDX, R8); // cmp %rdx, %r8 (byte vs 0xF4)
        self.jcc_local(CC_JBE, "uv_four");
        self.jmp_local("uv_invalid");
        // 2-byte: one continuation in [0x80, 0xBF].
        self.local("uv_two");
        self.mov_imm32_reg(R9, 1); // remaining = 1
        self.mov_imm32_reg(R10, 0x80); // lo
        self.mov_imm32_reg(RDX, 0xBF); // hi
        self.jmp_local("uv_second");
        // 3-byte: two continuations; the second byte's range
        // depends on the lead: E0 -> [A0, BF] (no overlong),
        // ED -> [80, 9F] (no surrogates), else [80, BF].
        self.local("uv_three");
        self.mov_imm32_reg(R9, 2); // remaining = 2
        self.mov_imm32_reg(R10, 0x80); // lo
        self.mov_imm32_reg(RDX, 0xBF); // hi
        self.mov_imm32_reg(RDI, 0xE0);
        self.rr(&[0x39], RDI, R8); // cmp %rdi, %r8 (byte vs 0xE0)
        self.jcc_local(CC_JE, "uv_three_e0");
        self.mov_imm32_reg(RDI, 0xED);
        self.rr(&[0x39], RDI, R8); // cmp %rdi, %r8 (byte vs 0xED)
        self.jcc_local(CC_JE, "uv_three_ed");
        self.jmp_local("uv_second");
        self.local("uv_three_e0");
        self.mov_imm32_reg(R10, 0xA0); // lo = 0xA0
        self.jmp_local("uv_second");
        self.local("uv_three_ed");
        self.mov_imm32_reg(RDX, 0x9F); // hi = 0x9F
        self.jmp_local("uv_second");
        // 4-byte: three continuations; F0 -> [90, BF] (no
        // overlong), F4 -> [80, 8F] (<= U+10FFFF), else [80, BF].
        self.local("uv_four");
        self.mov_imm32_reg(R9, 3); // remaining = 3
        self.mov_imm32_reg(R10, 0x80); // lo
        self.mov_imm32_reg(RDX, 0xBF); // hi
        self.mov_imm32_reg(RDI, 0xF0);
        self.rr(&[0x39], RDI, R8); // cmp %rdi, %r8 (byte vs 0xF0)
        self.jcc_local(CC_JE, "uv_four_f0");
        self.mov_imm32_reg(RDI, 0xF4);
        self.rr(&[0x39], RDI, R8); // cmp %rdi, %r8 (byte vs 0xF4)
        self.jcc_local(CC_JE, "uv_four_f4");
        self.jmp_local("uv_second");
        self.local("uv_four_f0");
        self.mov_imm32_reg(R10, 0x90); // lo = 0x90
        self.jmp_local("uv_second");
        self.local("uv_four_f4");
        self.mov_imm32_reg(RDX, 0x8F); // hi = 0x8F
        self.jmp_local("uv_second");
        // The second byte must be in [lo, hi].
        self.local("uv_second");
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (cursor vs end)
        self.jcc_local(CC_JAE, "uv_invalid");
        self.movzbq_base(R8, RAX); // movzbq (%rax), %r8 (byte)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (cursor++)
        self.rr(&[0x39], R10, R8); // cmp %r10, %r8 (byte vs lo)
        self.jcc_local(CC_JB, "uv_invalid");
        self.rr(&[0x39], RDX, R8); // cmp %rdx, %r8 (byte vs hi)
        self.jcc_local(CC_JA, "uv_invalid");
        self.reg_op(&[0xFF], 1, R9); // dec %r9 (remaining--)
        self.jcc_local(CC_JE, "uv_loop");
        // The remaining bytes are plain continuations [0x80, 0xBF].
        self.local("uv_rest");
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (cursor vs end)
        self.jcc_local(CC_JAE, "uv_invalid");
        self.movzbq_base(R8, RAX); // movzbq (%rax), %r8 (byte)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (cursor++)
        self.mov_imm32_reg(RDX, 0x80);
        self.rr(&[0x39], RDX, R8); // cmp %rdx, %r8 (byte vs 0x80)
        self.jcc_local(CC_JB, "uv_invalid");
        self.mov_imm32_reg(RDX, 0xBF);
        self.rr(&[0x39], RDX, R8); // cmp %rdx, %r8 (byte vs 0xBF)
        self.jcc_local(CC_JA, "uv_invalid");
        self.reg_op(&[0xFF], 1, R9); // dec %r9 (remaining--)
        self.jcc_local(CC_JNE, "uv_rest");
        self.jmp_local("uv_loop");
        self.local("uv_valid");
        self.mov_imm32_reg(RAX, 1); // valid
        self.ret();
        self.local("uv_invalid");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (invalid)
        self.ret();
    }

    /// `std::net`: `ferra_string_from_utf8(vec in %rdi) ->
    /// Result<String, String>` — pack the `Vec`'s slots into a
    /// temp buffer, validate it as UTF-8, then build the `String`
    /// from the packed bytes (a `Vec<u8>`'s 8-byte slots cannot
    /// be reused as the `String`'s packed buffer, so this
    /// repacks — see docs/design/NET.md §1.3). The `Vec` is dropped on both
    /// paths. Frame (48 bytes): -8 vec, -16 len, -24 slots
    /// (then string), -32 packed.
    fn emit_string_from_utf8(&mut self) {
        self.sym("ferra_string_from_utf8");
        self.emit_net_frame(48);
        self.mem_rbp(&[0x89], RDI, -8); // mov %rdi, -8(%rbp) (vec)
        self.mem_base(&[0x8B], RAX, RDI, 0); // mov (%rdi), %rax (len)
        self.mem_rbp(&[0x89], RAX, -16); // mov %rax, -16(%rbp) (len)
        self.mem_base(&[0x8D], RAX, RDI, 16); // lea 16(%rdi), %rax (slots)
        self.mem_rbp(&[0x89], RAX, -24); // mov %rax, -24(%rbp) (slots)
        // Empty input: an empty String, no validation needed.
        self.mem_rbp(&[0x8B], RAX, -16); // mov -16(%rbp), %rax (len)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "fu_empty");
        // packed = ferra_alloc(len); pack the slots.
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (len)
        self.call_sym("ferra_alloc");
        self.mem_rbp(&[0x89], RAX, -32); // mov %rax, -32(%rbp) (packed)
        self.bytes(&[0x31, 0xC9]); // xor %ecx, %ecx (i = 0)
        self.local("fu_pack");
        self.mem_rbp(&[0x3B], RCX, -16); // cmp -16(%rbp), %rcx (len vs i)
        self.jcc_local(CC_JAE, "fu_pack_done");
        self.mem_rbp(&[0x8B], RSI, -24); // mov -24(%rbp), %rsi (slots)
        self.rr(&[0x89], RCX, RAX); // mov %rcx, %rax (i)
        self.shift_imm8(4, RAX, 3); // shl $3, %rax (i * 8)
        self.rr(&[0x01], RSI, RAX); // add %rsi, %rax (slot addr)
        self.mem_base(&[0x8B], RAX, RAX, 0); // mov (%rax), %rax (slot)
        self.mem_rbp(&[0x8B], RSI, -32); // mov -32(%rbp), %rsi (packed)
        self.bytes(&[0x88, 0x04, 0x0E]); // mov %al, (%rsi,%rcx)
        self.reg_op(&[0xFF], 0, RCX); // inc %rcx (i++)
        self.jmp_local("fu_pack");
        self.local("fu_pack_done");
        // Validate the packed bytes.
        self.mem_rbp(&[0x8B], RDI, -32); // mov -32(%rbp), %rdi (packed)
        self.mem_rbp(&[0x8B], RSI, -16); // mov -16(%rbp), %rsi (len)
        self.call_sym("ferra_utf8_validate");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "fu_invalid");
        // Build the String from the packed bytes.
        self.mem_rbp(&[0x8B], RDI, -32); // mov -32(%rbp), %rdi (packed)
        self.mem_rbp(&[0x8B], RSI, -16); // mov -16(%rbp), %rsi (len)
        self.call_sym("ferra_string_from_bytes");
        self.mem_rbp(&[0x89], RAX, -24); // mov %rax, -24(%rbp) (string)
        self.mem_rbp(&[0x8B], RDI, -32); // mov -32(%rbp), %rdi (packed)
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RDI, -8); // mov -8(%rbp), %rdi (vec)
        self.call_sym("ferra_drop_vec");
        self.mem_rbp(&[0x8B], RSI, -24); // mov -24(%rbp), %rsi (string)
        self.emit_net_ok_ret();
        self.local("fu_empty");
        self.mem_rbp(&[0x8B], RDI, -8); // mov -8(%rbp), %rdi (vec)
        self.call_sym("ferra_drop_vec");
        self.mem_rbp(&[0x8B], RDI, -24); // mov -24(%rbp), %rdi (slots)
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (len = 0)
        self.call_sym("ferra_string_from_bytes");
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (string)
        self.emit_net_ok_ret();
        self.local("fu_invalid");
        self.mem_rbp(&[0x8B], RDI, -32); // mov -32(%rbp), %rdi (packed)
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RDI, -8); // mov -8(%rbp), %rdi (vec)
        self.call_sym("ferra_drop_vec");
        self.emit_net_err(".Lferra_net_utf8_err");
    }

    /// `ferra_write_i64(value in %rdi, fd in %rsi)`: print as
    /// decimal. Works on the unsigned magnitude, so INT64_MIN
    /// prints correctly. The 32-byte scratch buffer lives on the
    /// stack (v0.1 used a `.bss` global; v0.2 has no writable
    /// segment).
    fn emit_write_i64(&mut self) {
        self.sym("ferra_write_i64");
        self.rr(&[0x89], RSI, R9); // mov %rsi, %r9 (save fd)
        self.imm8_reg(5, RSP, 32); // sub $32, %rsp (buffer)
        // REX is W+R (reg field r8 extended; SIB base rsp is not,
        // so no B bit — 0x49 here would turn the base into r12).
        self.bytes(&[0x4C, 0x8D, 0x44, 0x24, 0x20]); // lea 32(%rsp), %r8 (end)
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax
        self.rr(&[0x89], RAX, R10); // mov %rax, %r10 (original, for sign)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNS, "wi64_mag");
        self.reg_op(&[0xF7], 3, RAX); // neg %rax (unsigned magnitude)
        self.local("wi64_mag");
        self.mov_imm32_reg(RCX, 10); // mov $10, %rcx
        self.local("wi64_loop");
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.reg_op(&[0xF7], 6, RCX); // div %rcx (rax = quot, rdx = rem)
        self.bytes(&[0x80, 0xC2, 48]); // add $48, %dl ('0' + digit)
        self.reg_op(&[0xFF], 1, R8); // dec %r8
        self.bytes(&[0x41, 0x88, 0x10]); // mov %dl, (%r8)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "wi64_loop");
        self.rr(&[0x85], R10, R10); // test %r10, %r10
        self.jcc_local(CC_JNS, "wi64_write");
        self.reg_op(&[0xFF], 1, R8); // dec %r8
        self.bytes(&[0x41, 0xC6, 0x00, 45]); // movb $45, (%r8) ('-')
        self.local("wi64_write");
        self.rr(&[0x89], R8, RSI); // mov %r8, %rsi
        self.bytes(&[0x48, 0x8D, 0x54, 0x24, 0x20]); // lea 32(%rsp), %rdx
        self.rr(&[0x29], R8, RDX); // sub %r8, %rdx (length)
        self.rr(&[0x89], R9, RDI); // mov %r9, %rdi
        self.call_sym("ferra_write_fd");
        self.imm8_reg(0, RSP, 32); // add $32, %rsp
        self.ret();
    }

    /// `ferra_write_bool(value in %rdi, fd in %rsi)`: "true"/"false".
    fn emit_write_bool(&mut self) {
        self.sym("ferra_write_bool");
        self.rr(&[0x89], RSI, R8); // mov %rsi, %r8
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JE, "wb_false");
        self.lea_rip(RSI, ".Lferra_true");
        self.mov_imm32_reg(RDX, 4);
        self.jmp_local("wb_write");
        self.local("wb_false");
        self.lea_rip(RSI, ".Lferra_false");
        self.mov_imm32_reg(RDX, 5);
        self.local("wb_write");
        self.rr(&[0x89], R8, RDI); // mov %r8, %rdi
        self.call_sym("ferra_write_fd");
        self.ret();
    }

    /// `ferra_write_str(ptr in %rdi, fd in %rsi)`: length is
    /// `*(ptr - 8)`.
    fn emit_write_str(&mut self) {
        self.sym("ferra_write_str");
        self.rr(&[0x89], RSI, R8); // mov %rsi, %r8
        self.mem_base(&[0x8B], RDX, RDI, -8); // mov -8(%rdi), %rdx
        self.rr(&[0x89], RDI, RSI); // mov %rdi, %rsi
        self.rr(&[0x89], R8, RDI); // mov %r8, %rdi
        self.call_sym("ferra_write_fd");
        self.ret();
    }

    /// `ferra_str_eq(ptr1 in %rdi, ptr2 in %rsi)`: 1 if the
    /// contents are equal, 0 otherwise.
    fn emit_str_eq(&mut self) {
        self.sym("ferra_str_eq");
        self.mem_base(&[0x8B], RCX, RDI, -8); // mov -8(%rdi), %rcx
        self.mem_base(&[0x8B], RDX, RSI, -8); // mov -8(%rsi), %rdx
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JNE, "seq_false");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax
        self.local("seq_loop");
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax
        self.jcc_local(CC_JE, "seq_true");
        self.movzbq_indexed(R8, RDI); // movzbq (%rdi,%rax), %r8
        self.movzbq_indexed(R9, RSI); // movzbq (%rsi,%rax), %r9
        self.rr(&[0x39], R9, R8); // cmp %r9, %r8
        self.jcc_local(CC_JNE, "seq_false");
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.jmp_local("seq_loop");
        self.local("seq_true");
        self.bytes(&[0xB8, 0x01, 0x00, 0x00, 0x00]); // mov $1, %eax
        self.ret();
        self.local("seq_false");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax
        self.ret();
    }

    /// `ferra_str_cmp(ptr1 in %rdi, ptr2 in %rsi)`: -1/0/1,
    /// lexicographic (byte-wise, shorter-is-less on a common
    /// prefix). v1.1 (DOGFOOD item 2).
    fn emit_str_cmp(&mut self) {
        self.sym("ferra_str_cmp");
        self.mem_base(&[0x8B], RCX, RDI, -8); // mov -8(%rdi), %rcx (len1)
        self.mem_base(&[0x8B], RDX, RSI, -8); // mov -8(%rsi), %rdx (len2)
        self.rr(&[0x89], RCX, R8); // mov %rcx, %r8 (min = len1)
        self.rr(&[0x39], RDX, R8); // cmp %rdx, %r8
        self.jcc_local(CC_JBE, "sc_min"); // len1 <= len2: keep
        self.rr(&[0x89], RDX, R8); // mov %rdx, %r8 (min = len2)
        self.local("sc_min");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (i = 0)
        self.local("sc_loop");
        self.rr(&[0x39], R8, RAX); // cmp %r8, %rax
        self.jcc_local(CC_JE, "sc_len"); // i == min: decide by length
        self.movzbq_indexed(R9, RDI); // movzbq (%rdi,%rax), %r9
        self.movzbq_indexed(R10, RSI); // movzbq (%rsi,%rax), %r10
        self.rr(&[0x39], R10, R9); // cmp %r10, %r9
        self.jcc_local(CC_JNE, "sc_diff");
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.jmp_local("sc_loop");
        self.local("sc_diff");
        self.mov_imm32_reg(RAX, 1); // mov $1, %eax
        self.jcc_local(CC_JA, "sc_ret"); // byte1 > byte2 -> 1
        self.mov_imm32_reg(RAX, 0xFFFF_FFFF); // mov $-1, %eax
        self.ret();
        self.local("sc_len");
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JE, "sc_eq");
        self.mov_imm32_reg(RAX, 1); // mov $1, %eax
        self.jcc_local(CC_JA, "sc_ret"); // len1 > len2 -> 1
        self.mov_imm32_reg(RAX, 0xFFFF_FFFF); // mov $-1, %eax
        self.ret();
        self.local("sc_eq");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax
        self.local("sc_ret");
        self.ret();
    }

    /// v1.1 (DOGFOOD item 3): `ferra_str_lower` /
    /// `ferra_str_upper` (src ptr in `%rdi`): a fresh `String`
    /// with ASCII letters mapped to lower/upper case; non-ASCII
    /// bytes pass through unchanged.
    fn emit_str_case(&mut self, lower: bool) {
        let (name, lo, hi, adj_ext, lp, st, dn): (
            &'static str,
            u8,
            u8,
            u8,
            &'static str,
            &'static str,
            &'static str,
        ) = if lower {
            ("ferra_str_lower", 65, 90, 0, "sl_loop", "sl_store", "sl_done")
        } else {
            ("ferra_str_upper", 97, 122, 5, "su_loop", "su_store", "su_done")
        };
        self.sym(name);
        self.mem_base(&[0x8B], RAX, RDI, -8); // mov -8(%rdi), %rax (len)
        self.push_reg(RDI); // save src
        self.push_reg(RAX); // save len
        self.mem_base(&[0x8D], RDI, RAX, 8); // lea 8(%rax), %rdi (alloc len+8)
        self.call_sym("ferra_alloc");
        self.pop_reg(RCX); // len
        self.pop_reg(RSI); // src
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) (length prefix)
        self.mem_base(&[0x8D], R10, RAX, 8); // lea 8(%rax), %r10 (dst)
        // Note: the source stays in %rsi — `movzbq_indexed` only
        // supports low base registers, so it reads `(%rsi,%rax)`.
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (i = 0)
        self.local(lp);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax
        self.jcc_local(CC_JAE, dn); // i >= len: done
        self.movzbq_indexed(R8, RSI); // movzbq (%rsi,%rax), %r8
        self.imm8_reg(7, R8, lo); // cmp $lo, %r8
        self.jcc_local(CC_JB, st);
        self.imm8_reg(7, R8, hi); // cmp $hi, %r8
        self.jcc_local(CC_JA, st);
        self.imm8_reg(adj_ext, R8, 32); // add/sub $32, %r8
        self.local(st);
        self.bytes(&[0x45, 0x88, 0x04, 0x02]); // mov %r8b, (%r10,%rax)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.jmp_local(lp);
        self.local(dn);
        self.rr(&[0x89], R10, RAX); // mov %r10, %rax (data pointer)
        self.ret();
    }

    /// v1.1 (DOGFOOD item 3): `ferra_char_lower` /
    /// `ferra_char_upper` (code point in `%rdi`): the ASCII case
    /// mapping, or the input unchanged.
    fn emit_char_case(&mut self, lower: bool) {
        let (name, lo, hi, adj_ext, dn): (&'static str, u8, u8, u8, &'static str) =
            if lower {
                ("ferra_char_lower", 65, 90, 0, "cl_done")
            } else {
                ("ferra_char_upper", 97, 122, 5, "cu_done")
            };
        self.sym(name);
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax
        self.imm8_reg(7, RAX, lo); // cmp $lo, %rax
        self.jcc_local(CC_JB, dn);
        self.imm8_reg(7, RAX, hi); // cmp $hi, %rax
        self.jcc_local(CC_JA, dn);
        self.imm8_reg(adj_ext, RAX, 32); // add/sub $32, %rax
        self.local(dn);
        self.ret();
    }

    /// A panic helper: write `len` bytes of `data` to stderr, then
    /// exit 101.
    fn emit_panic(&mut self, sym: &'static str, data: &'static str, len: usize) {
        self.sym(sym);
        self.mov_imm32_reg(RDI, 2); // stderr
        self.lea_rip(RSI, data);
        self.mov_imm32_reg(RDX, len as u32);
        self.call_sym("ferra_write_fd");
        // v1.2: exit the whole process with code 101 (see
        // `IrInstr::Exit`) — `ferra_exit` never returns.
        self.mov_imm32_reg(RDI, 101);
        self.jmp_code("ferra_exit");
    }

    /// `ferra_string_from(src ptr in %rdi)`: heap-allocate a copy
    /// of a `&str`/`String` — length prefix + copied bytes — and
    /// return the data pointer (same layout as a literal).
    fn emit_string_from(&mut self) {
        self.sym("ferra_string_from");
        self.mem_base(&[0x8B], RAX, RDI, -8); // mov -8(%rdi), %rax (len)
        self.push_reg(RDI); // save src
        self.push_reg(RAX); // save len
        self.mem_base(&[0x8D], RDI, RAX, 8); // lea 8(%rax), %rdi (alloc len+8)
        self.call_sym("ferra_alloc");
        self.pop_reg(RCX); // len
        self.pop_reg(RSI); // src
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) (length prefix)
        self.mem_base(&[0x8D], RDI, RAX, 8); // lea 8(%rax), %rdi (dst)
        self.bytes(&[0xF3, 0xA4]); // rep movsb (copy len bytes)
        self.mem_base(&[0x8D], RAX, RAX, 8); // lea 8(%rax), %rax (data pointer)
        self.ret();
    }

    /// `ferra_box_new(value in %rdi)`: allocate one 8-byte slot,
    /// store the value, return the pointer.
    fn emit_box_new(&mut self) {
        self.sym("ferra_box_new");
        self.push_reg(RDI); // save value
        self.mov_imm32_reg(RDI, 8);
        self.call_sym("ferra_alloc");
        self.pop_reg(RCX); // value
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax)
        self.ret();
    }

    /// `ferra_drop_string(ptr in %rdi)`: free(ptr - 8). A null
    /// pointer is a no-op.
    fn emit_drop_string(&mut self) {
        self.sym("ferra_drop_string");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JE, "ds_done");
        self.imm8_reg(5, RDI, 8); // sub $8, %rdi (base = ptr - 8)
        self.call_sym("ferra_free");
        self.local("ds_done");
        self.ret();
    }

    /// `ferra_drop_box` / `ferra_drop_vec` / `ferra_drop_slice`
    /// (ptr in %rdi): free(ptr). A null pointer is a no-op. The
    /// slice helper frees only the `[ptr, len]` box, never the
    /// data it views.
    fn emit_drop(&mut self, sym: &'static str, done: &'static str) {
        self.sym(sym);
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JE, done);
        self.call_sym("ferra_free");
        self.local(done);
        self.ret();
    }

    /// v4.0: `ferra_dyn_vtables_init()` — fill every vtable's
    /// slots with the function addresses (docs/design/V4.0.md
    /// §8.2). The vtables live in rodata as zeroed regions (see
    /// `build_rodata`); this runs once from the entry shim before
    /// `main`, so a `VTableAddr` always reads initialised slots.
    /// Slot 0 is the receiver kind (0/1, §8.2); the drop function
    /// goes in slot 1 and the methods in slots 2+. One `lea` per
    /// function address, stored at `8 * (slot)` from the vtable
    /// base.
    fn emit_dyn_vtables_init(&mut self, prog: &IrProgram) {
        self.sym("ferra_dyn_vtables_init");
        for (tr, concrete, kind, fns) in &prog.dyn_vtables {
            let label = format!(
                "__vtable_{tr}_{}",
                crate::ast::type_mangle(concrete)
            );
            self.lea_rip(RCX, &label);
            self.mov_imm32_reg(RAX, *kind as u32);
            self.mem_base(&[0x89], RAX, RCX, 0);
            for (i, fname) in fns.iter().enumerate() {
                self.lea_code_rip(RAX, fname);
                self.mem_base(&[0x89], RAX, RCX, ((i + 1) * 8) as i32);
            }
        }
        self.ret();
    }

    /// v4.0: `ferra_dyn_drop(box in %rdi)` — drop a `dyn Trait`
    /// object (§8.2): a null box is a no-op; otherwise call the
    /// drop function in the vtable's slot 1 with the data
    /// pointer (`box + 8`), then free the `[vtable, data]` box.
    /// The box is saved on the stack across the indirect call
    /// (the drop function takes the data in %rdi).
    fn emit_dyn_drop(&mut self) {
        self.sym("ferra_dyn_drop");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JE, "dd_done");
        self.push_reg(RDI); // save the box
        self.mem_base(&[0x8B], RAX, RDI, 0); // mov (%rdi), %rax (vtable)
        self.mem_base(&[0x8B], RAX, RAX, 8); // mov 8(%rax), %rax (drop fn)
        self.mem_base(&[0x8B], RDI, RDI, 8); // mov 8(%rdi), %rdi (data)
        self.bytes(&[0xFF, 0xD0]); // call *%rax
        self.pop_reg(RDI); // restore the box
        self.call_sym("ferra_free");
        self.local("dd_done");
        self.ret();
    }

    /// v4.11: `ferra_closure_drop(env in %rdi)` — drop a
    /// closure value: a null environment is a no-op;
    /// otherwise tail-call the drop function in slot 1 with
    /// the environment (it drops the move captures and frees
    /// the box — docs/design/V4.11.md §5).
    fn emit_closure_drop(&mut self) {
        self.sym("ferra_closure_drop");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JE, "cd_done");
        self.mem_base(&[0x8B], RAX, RDI, 8); // mov 8(%rdi), %rax (drop fn)
        self.bytes(&[0xFF, 0xE0]); // jmp *%rax
        self.local("cd_done");
        self.ret();
    }

    /// v4.0: `ferra_condvar_new() -> %rax` — allocate the
    /// condition-variable box (§8.4): `[seq:8]` on Linux (the
    /// futex generation counter, zeroed), the 8-byte
    /// `CONDITION_VARIABLE` on Windows (zero-initialised), the
    /// 48-byte `pthread_cond_t` on macOS (via
    /// `pthread_cond_init`).
    fn emit_condvar_new(&mut self) {
        self.sym("ferra_condvar_new");
        if self.is_macos() {
            self.mov_imm32_reg(RDI, 48);
            self.call_sym("ferra_alloc");
            self.rr(&[0x85], RAX, RAX); // test %rax, %rax
            self.jcc_code(CC_JE, "ferra_panic_oom");
            // `push %rax` saves the box AND aligns the stack
            // (entry rsp%16==8) for the `pthread_cond_init` call.
            self.push_reg(RAX);
            self.rr(&[0x89], RAX, RDI); // cond = box
            self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (attr = NULL)
            self.mac_call("pthread_cond_init");
            self.rr(&[0x85], RAX, RAX); // non-zero = failure
            self.jcc_code(CC_JNE, "ferra_panic_oom");
            self.pop_reg(RAX); // restore the box
            self.ret();
            return;
        }
        self.mov_imm32_reg(RDI, 8);
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0xC7], 0, RAX, 0); // movq $0, (%rax) (seq / CONDITION_VARIABLE)
        self.u32(0);
        self.ret();
    }

    /// v4.0: `ferra_condvar_wait(cv in %rdi, mutex in %rsi) ->
    /// %rax` — atomically release the mutex and wait, then
    /// re-acquire it and return the mutex box (§8.4, Mesa
    /// semantics — the caller re-checks its condition in a
    /// loop). Linux: read the generation counter, unlock the
    /// mutex, `FUTEX_WAIT` on the counter (the kernel's atomic
    /// check against the saved value prevents a lost wakeup),
    /// then re-lock with the poison check. Windows:
    /// `SleepConditionVariableSRW`. macOS: `pthread_cond_wait`
    /// on the `pthread_mutex_t` the mutex box's lock word points
    /// to.
    fn emit_condvar_wait(&mut self) {
        self.sym("ferra_condvar_wait");
        if self.is_windows() {
            // RCX = cv, RDX = mutex (the SRWLock is the mutex
            // box itself, offset 0). RBX saves the mutex across
            // the API call (callee-saved on Win64, and the
            // prologue does not touch it).
            self.rr(&[0x89], RSI, RBX); // mov %rsi, %rbx (mutex)
            self.rr(&[0x89], RDI, RCX); // mov %rdi, %rcx (cv)
            self.rr(&[0x89], RSI, RDX); // mov %rsi, %rdx (mutex)
            self.mov_imm32_reg(R8, 0xFFFF_FFFF); // dwMilliseconds = INFINITE
            self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d (Flags = 0)
            self.win_prologue(0);
            self.win_call("SleepConditionVariableSRW");
            self.rr(&[0x89], RBX, RAX); // return the mutex box
            self.ret();
            return;
        }
        if self.is_macos() {
            // `push %rsi` saves the mutex box AND aligns the
            // stack (entry rsp%16==8) for the `pthread_cond_wait`
            // call; the lock word holds the `pthread_mutex_t`
            // pointer.
            self.push_reg(RSI);
            self.mem_base(&[0x8B], RSI, RSI, 0); // mov (%rsi), %rsi (mutex ptr)
            self.mac_call("pthread_cond_wait");
            self.pop_reg(RAX); // return the mutex box
            self.ret();
            return;
        }
        // Linux: three pushes (RBX, R12, R13) keep rsp%16==0
        // for the calls below (entry rsp%16==8).
        self.push_reg(RBX);
        self.push_reg(R12);
        self.push_reg(R13);
        self.rr(&[0x89], RDI, R13); // cv
        self.rr(&[0x89], RSI, R12); // mutex
        self.mem_base(&[0x8B], RBX, R13, 0); // seq = *cv
        self.rr(&[0x89], R12, RDI); // mutex
        self.call_sym("ferra_mutex_unlock");
        self.rr(&[0x89], R13, RDI); // cv
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (offset 0)
        self.rr(&[0x89], RBX, RDX); // expected = seq
        self.call_sym("ferra_futex_wait");
        self.rr(&[0x89], R12, RDI); // mutex
        self.call_sym("ferra_mutex_lock_poisoned");
        self.rr(&[0x89], R12, RAX); // return the mutex box
        self.pop_reg(R13);
        self.pop_reg(R12);
        self.pop_reg(RBX);
        self.ret();
    }

    /// v4.0: `ferra_condvar_notify_one(cv in %rdi)` — bump the
    /// generation counter (an atomic `lock incq`, so a concurrent
    /// `FUTEX_WAIT` check cannot miss it) and wake one waiter
    /// (§8.4). Windows: `WakeConditionVariable`. macOS:
    /// `pthread_cond_signal`.
    fn emit_condvar_notify_one(&mut self) {
        self.sym("ferra_condvar_notify_one");
        if self.is_windows() {
            self.rr(&[0x89], RDI, RCX); // mov %rdi, %rcx (cv)
            self.win_prologue(0);
            self.win_call("WakeConditionVariable");
            self.ret();
            return;
        }
        if self.is_macos() {
            self.push_reg(RAX); // align: rsp%16==8 at entry
            self.mac_call("pthread_cond_signal");
            self.pop_reg(RAX);
            self.ret();
            return;
        }
        self.bytes(&[0xF0, 0x48, 0xFF, 0x07]); // lock incq (%rdi)
        // %rdi still holds the cv (the increment did not change it).
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (offset 0)
        self.mov_imm32_reg(RDX, 1); // wake 1 waiter
        self.call_sym("ferra_futex_wake");
        self.ret();
    }

    /// v4.0: `ferra_condvar_notify_all(cv in %rdi)` — bump the
    /// generation counter and wake all waiters (§8.4). Windows:
    /// `WakeAllConditionVariable`. macOS: `pthread_cond_broadcast`.
    fn emit_condvar_notify_all(&mut self) {
        self.sym("ferra_condvar_notify_all");
        if self.is_windows() {
            self.rr(&[0x89], RDI, RCX); // mov %rdi, %rcx (cv)
            self.win_prologue(0);
            self.win_call("WakeAllConditionVariable");
            self.ret();
            return;
        }
        if self.is_macos() {
            self.push_reg(RAX); // align: rsp%16==8 at entry
            self.mac_call("pthread_cond_broadcast");
            self.pop_reg(RAX);
            self.ret();
            return;
        }
        self.bytes(&[0xF0, 0x48, 0xFF, 0x07]); // lock incq (%rdi)
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (offset 0)
        self.mov_imm32_reg(RDX, 0x7FFF_FFFF); // wake all waiters
        self.call_sym("ferra_futex_wake");
        self.ret();
    }

    /// `ferra_vec_new()`: allocate a 16-byte header, len = cap = 0.
    fn emit_vec_new(&mut self) {
        self.sym("ferra_vec_new");
        self.mov_imm32_reg(RDI, 16);
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0xC7], 0, RAX, 0); // movq $0, (%rax)
        self.u32(0);
        self.mem_base(&[0xC7], 0, RAX, 8); // movq $0, 8(%rax)
        self.u32(0);
        self.ret();
    }

    /// `ferra_vec_push(vec in %rdi, elem in %rsi)`: append `elem`,
    /// growing with `ferra_realloc` (doubling capacity, first
    /// growth to 4) when full. Returns the (possibly moved) Vec.
    fn emit_vec_push(&mut self) {
        self.sym("ferra_vec_push");
        self.mem_base(&[0x8B], RAX, RDI, 0); // mov (%rdi), %rax (len)
        self.mem_base(&[0x8B], RCX, RDI, 8); // mov 8(%rdi), %rcx (cap)
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax
        self.jcc_local(CC_JB, "vp_store"); // len < cap: no growth
        self.rr(&[0x85], RCX, RCX); // test %rcx, %rcx
        self.jcc_local(CC_JNE, "vp_double");
        self.mov_imm32_reg(RCX, 4); // first growth: cap 4
        self.jmp_local("vp_gotcap");
        self.local("vp_double");
        self.rr(&[0x01], RCX, RCX); // add %rcx, %rcx (cap *= 2)
        self.local("vp_gotcap");
        self.push_reg(RSI); // save elem
        self.push_reg(RCX); // save new cap
        self.push_reg(RDI); // save vec
        self.rr(&[0x89], RCX, RAX); // mov %rcx, %rax
        self.shift_imm8(4, RAX, 3); // shl $3, %rax (new_cap * 8)
        self.imm8_reg(0, RAX, 16); // add $16, %rax (+ header)
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (realloc size)
        self.call_sym("ferra_realloc");
        self.pop_reg(RDI); // old vec (discard)
        self.pop_reg(RCX); // new cap
        self.pop_reg(RSI); // elem
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0x89], RCX, RAX, 8); // mov %rcx, 8(%rax) (cap)
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (vec = new header)
        self.local("vp_store");
        self.mem_base(&[0x8B], RAX, RDI, 0); // mov (%rdi), %rax (len)
        // mov %rsi, 16(%rdi,%rax,8): data[len] = elem
        self.bytes(&[0x48, 0x89, 0xB4, 0xC7, 0x10, 0x00, 0x00, 0x00]);
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_base(&[0x89], RAX, RDI, 0); // mov %rax, (%rdi) (len += 1)
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax (return vec)
        self.ret();
    }

    /// `ferra_slice_new(data in %rdi, len in %rsi, start in %rdx,
    /// end in %rcx)`: allocate a 16-byte box `[data + start*8,
    /// end - start]` and return it. Panics (exit 101) unless
    /// `start <= end <= len`.
    fn emit_slice_new(&mut self) {
        self.sym("ferra_slice_new");
        self.rr(&[0x39], RSI, RCX); // cmp %rsi, %rcx (end > len?)
        self.jcc_code(CC_JA, "ferra_panic_index");
        self.rr(&[0x39], RCX, RDX); // cmp %rcx, %rdx (start > end?)
        self.jcc_code(CC_JA, "ferra_panic_index");
        self.push_reg(RDI); // save data
        self.push_reg(RSI); // save len
        self.push_reg(RDX); // save start
        self.push_reg(RCX); // save end
        self.mov_imm32_reg(RDI, 16);
        self.call_sym("ferra_alloc");
        self.pop_reg(RCX); // end
        self.pop_reg(RDX); // start
        self.pop_reg(RSI); // len
        self.pop_reg(RDI); // data
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.rr(&[0x89], RDX, R8); // mov %rdx, %r8
        self.shift_imm8(4, R8, 3); // shl $3, %r8 (start * 8)
        self.rr(&[0x01], RDI, R8); // add %rdi, %r8 (data + start*8)
        self.mem_base(&[0x89], R8, RAX, 0); // mov %r8, (%rax) (box[0])
        self.rr(&[0x29], RDX, RCX); // sub %rdx, %rcx (end - start)
        self.mem_base(&[0x89], RCX, RAX, 8); // mov %rcx, 8(%rax) (box[1])
        self.ret();
    }

    /// `ferra_slice_of_array(data in %rdi, len in %rsi, start in
    /// %rdx, end in %rcx)`: copy elements `[start, end)` of a stack
    /// array into a heap box `[data_ptr:8][len:8][elems...]` and
    /// return it. A stack array's elements live in temps *below*
    /// the base slot, so element `i` is at `data - i*8` and is
    /// copied in ascending order. Panics (exit 101) unless
    /// `start <= end <= len`.
    fn emit_slice_of_array(&mut self) {
        self.sym("ferra_slice_of_array");
        self.rr(&[0x39], RSI, RCX); // cmp %rsi, %rcx (end > len?)
        self.jcc_code(CC_JA, "ferra_panic_index");
        self.rr(&[0x39], RCX, RDX); // cmp %rcx, %rdx (start > end?)
        self.jcc_code(CC_JA, "ferra_panic_index");
        self.rr(&[0x89], RCX, RAX); // mov %rcx, %rax
        self.rr(&[0x29], RDX, RAX); // sub %rdx, %rax (count = end - start)
        self.push_reg(RDI); // save data
        self.push_reg(RDX); // save start
        self.push_reg(RAX); // save count
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.shift_imm8(4, RDI, 3); // shl $3, %rdi (count * 8)
        self.imm8_reg(0, RDI, 16); // add $16, %rdi (+ header)
        self.call_sym("ferra_alloc");
        self.pop_reg(RCX); // count
        self.pop_reg(RDX); // start
        self.pop_reg(RSI); // data
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0x8D], R8, RAX, 16); // lea 16(%rax), %r8
        self.mem_base(&[0x89], R8, RAX, 0); // mov %r8, (%rax) (box[0])
        self.mem_base(&[0x89], RCX, RAX, 8); // mov %rcx, 8(%rax) (box[1])
        self.rr(&[0x89], RDX, R9); // mov %rdx, %r9
        self.shift_imm8(4, R9, 3); // shl $3, %r9 (start * 8)
        self.rr(&[0x29], R9, RSI); // sub %r9, %rsi (src = &elem[start])
        self.mem_base(&[0x8D], RDI, RAX, 16); // lea 16(%rax), %rdi (dst)
        self.rr(&[0x85], RCX, RCX); // test %rcx, %rcx
        self.jcc_local(CC_JE, "soa_done");
        self.local("soa_loop");
        self.mem_base(&[0x8B], R10, RSI, 0); // mov (%rsi), %r10
        self.mem_base(&[0x89], R10, RDI, 0); // mov %r10, (%rdi)
        self.imm8_reg(5, RSI, 8); // sub $8, %rsi (next stack slot down)
        self.imm8_reg(0, RDI, 8); // add $8, %rdi (next heap slot up)
        self.reg_op(&[0xFF], 1, RCX); // dec %rcx
        self.jcc_local(CC_JNE, "soa_loop");
        self.local("soa_done");
        self.ret();
    }

    /// `ferra_enum_new(tag in %rdi, payload in %rsi) -> %rax`:
    /// allocate a 16-byte box `[tag:8][payload:8]` (Phase 7).
    fn emit_enum_new(&mut self) {
        self.sym("ferra_enum_new");
        self.push_reg(RDI); // save tag
        self.push_reg(RSI); // save payload
        self.mov_imm32_reg(RDI, 16);
        self.call_sym("ferra_alloc");
        self.pop_reg(RSI); // payload
        self.pop_reg(RCX); // tag
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) (tag)
        self.mem_base(&[0x89], RSI, RAX, 8); // mov %rsi, 8(%rax) (payload)
        self.ret();
    }

    /// `ferra_drop_vec_string(vec in %rdi)`: drop every element
    /// `String`, then free the Vec header (tail-jump). A null
    /// pointer is a no-op (Phase 7).
    fn emit_drop_vec_string(&mut self) {
        self.sym("ferra_drop_vec_string");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JE, "dvs_done");
        self.push_reg(RDI); // save vec
        self.mem_base(&[0x8B], RCX, RDI, 0); // mov (%rdi), %rcx (len)
        self.mem_base(&[0x8D], RSI, RDI, 16); // lea 16(%rdi), %rsi (data)
        self.rr(&[0x85], RCX, RCX); // test %rcx, %rcx
        self.jcc_local(CC_JE, "dvs_free");
        self.local("dvs_loop");
        self.mem_base(&[0x8B], RDI, RSI, 0); // mov (%rsi), %rdi (elem)
        self.push_reg(RCX); // save counter
        self.push_reg(RSI); // save data ptr
        self.call_sym("ferra_drop_string");
        self.pop_reg(RSI);
        self.pop_reg(RCX);
        self.imm8_reg(0, RSI, 8); // add $8, %rsi (next element)
        self.reg_op(&[0xFF], 1, RCX); // dec %rcx
        self.jcc_local(CC_JNE, "dvs_loop");
        self.local("dvs_free");
        self.pop_reg(RDI); // vec
        self.jmp_code("ferra_drop_vec"); // free the header
        self.local("dvs_done");
        self.ret();
    }

    /// `ferra_string_from_cstr(ptr in %rdi) -> %rax`: like
    /// `ferra_string_from`, but the source is a NUL-terminated C
    /// string: measure it first (`cmpb $0, (%rdi,%rax)`), then
    /// allocate len + 8 and copy (Phase 7).
    fn emit_string_from_cstr(&mut self) {
        self.sym("ferra_string_from_cstr");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (len = 0)
        self.local("fsc_loop");
        self.bytes(&[0x80, 0x3C, 0x07, 0x00]); // cmpb $0, (%rdi,%rax)
        self.jcc_local(CC_JE, "fsc_got");
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.jmp_local("fsc_loop");
        self.local("fsc_got");
        self.push_reg(RDI); // save src
        self.push_reg(RAX); // save len
        self.mem_base(&[0x8D], RDI, RAX, 8); // lea 8(%rax), %rdi
        self.call_sym("ferra_alloc");
        self.pop_reg(RCX); // len
        self.pop_reg(RSI); // src
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) (length)
        self.mem_base(&[0x8D], RDI, RAX, 8); // lea 8(%rax), %rdi (dst)
        self.bytes(&[0xF3, 0xA4]); // rep movsb
        self.mem_base(&[0x8D], RAX, RAX, 8); // lea 8(%rax), %rax
        self.ret();
    }

    /// B0b string-building helpers (mirroring `codegen.rs`).
    ///
    /// `ferra_string_from_bytes(src ptr in %rdi, len in %rsi) ->
    /// %rax`: heap-allocate a length-prefixed copy of `len` bytes
    /// at `src` and return the data pointer. The shared primitive
    /// behind `ferra_int_to_string`, `ferra_bool_to_string` and
    /// `ferra_string_from_char`.
    fn emit_string_from_bytes(&mut self) {
        self.sym("ferra_string_from_bytes");
        self.push_reg(RDI); // save src
        self.push_reg(RSI); // save len
        self.rr(&[0x89], RSI, RAX); // mov %rsi, %rax (len)
        self.mem_base(&[0x8D], RDI, RAX, 8); // lea 8(%rax), %rdi (alloc len+8)
        self.call_sym("ferra_alloc");
        self.pop_reg(RCX); // len
        self.pop_reg(RSI); // src
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) (length prefix)
        self.mem_base(&[0x8D], RDI, RAX, 8); // lea 8(%rax), %rdi (dst)
        self.bytes(&[0xF3, 0xA4]); // rep movsb (copy len bytes)
        self.mem_base(&[0x8D], RAX, RAX, 8); // lea 8(%rax), %rax (data pointer)
        self.ret();
    }

    /// `ferra_str_concat(a in %rdi, b in %rsi) -> %rax`: a fresh
    /// `String` holding `a` followed by `b`. Neither input is
    /// freed (both are only borrowed).
    fn emit_str_concat(&mut self) {
        self.sym("ferra_str_concat");
        self.mem_base(&[0x8B], RAX, RDI, -8); // mov -8(%rdi), %rax (len_a)
        self.mem_base(&[0x03], RAX, RSI, -8); // add -8(%rsi), %rax (total)
        self.push_reg(RDI); // save a
        self.push_reg(RSI); // save b
        self.push_reg(RAX); // save total
        self.mem_base(&[0x8D], RDI, RAX, 8); // lea 8(%rax), %rdi (alloc total+8)
        self.call_sym("ferra_alloc");
        self.pop_reg(RCX); // total
        self.pop_reg(RSI); // b
        self.pop_reg(RDI); // a
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) (length prefix)
        self.mem_base(&[0x8B], R8, RDI, -8); // len_a
        self.mem_base(&[0x8B], R9, RSI, -8); // len_b
        self.rr(&[0x89], RSI, R10); // save b
        self.rr(&[0x89], RDI, RSI); // mov %rdi, %rsi (src = a)
        self.mem_base(&[0x8D], RDI, RAX, 8); // lea 8(%rax), %rdi (dst)
        self.rr(&[0x89], R8, RCX); // len_a
        self.bytes(&[0xF3, 0xA4]); // rep movsb (copy a)
        self.rr(&[0x89], R10, RSI); // src = b
        self.rr(&[0x89], R9, RCX); // len_b
        self.bytes(&[0xF3, 0xA4]); // rep movsb (copy b)
        self.mem_base(&[0x8D], RAX, RAX, 8); // lea 8(%rax), %rax
        self.ret();
    }

    /// `ferra_str_slice(s in %rdi, start in %rsi, end in %rdx) ->
    /// %rax`: a fresh `String` holding `s[start..end]`. The caller
    /// guarantees `start <= end <= len(s)`.
    fn emit_str_slice(&mut self) {
        self.sym("ferra_str_slice");
        self.rr(&[0x89], RDX, RAX); // mov %rdx, %rax
        self.rr(&[0x29], RSI, RAX); // sub %rsi, %rax (n = end - start)
        self.push_reg(RDI); // save s
        self.push_reg(RSI); // save start
        self.push_reg(RAX); // save n
        self.mem_base(&[0x8D], RDI, RAX, 8); // lea 8(%rax), %rdi (alloc n+8)
        self.call_sym("ferra_alloc");
        self.pop_reg(RCX); // n
        self.pop_reg(RSI); // start
        self.pop_reg(RDI); // s
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) (length prefix)
        self.rr(&[0x01], RDI, RSI); // add %rdi, %rsi (src = s + start)
        self.mem_base(&[0x8D], RDI, RAX, 8); // lea 8(%rax), %rdi (dst)
        self.bytes(&[0xF3, 0xA4]); // rep movsb (copy n bytes)
        self.mem_base(&[0x8D], RAX, RAX, 8); // lea 8(%rax), %rax
        self.ret();
    }


    /// v4.10 stdlib batch (docs/design/V4.10.md): String
    /// capacity + amortized append, Vec mutation ops, checked
    /// string slicing. A heap `String`'s capacity is derived
    /// from the allocator block size stored at `[data - 16]`
    /// (usable bytes = stored - 16) — no layout change.
    fn emit_stdlib_batch(&mut self) {
        // ferra_str_capacity(s in %rdi) -> %rax
        self.sym("ferra_str_capacity");
        self.mem_base(&[0x8B], RAX, RDI, -16); // mov -16(%rdi), %rax (stored)
        self.imm8_reg(5, RAX, 16); // sub $16, %rax
        self.ret();

        // ferra_string_with_capacity(n in %rdi) -> %rax: len 0,
        // capacity at least n. Negative n panics.
        self.sym("ferra_string_with_capacity");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_code(CC_JS, "ferra_panic_index");
        self.push_reg(RDI); // save n (alignment)
        self.mem_base(&[0x8D], RDI, RDI, 8); // lea 8(%rdi), %rdi
        self.call_sym("ferra_alloc");
        self.pop_reg(RCX); // discard n
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0xC7], 0, RAX, 0); // movq $0, (%rax) (len)
        self.u32(0);
        self.mem_base(&[0x8D], RAX, RAX, 8); // lea 8(%rax), %rax
        self.ret();

        // ferra_str_reserve(s in %rdi, additional in %rsi) -> %rax:
        // ensure capacity >= len + additional, growing
        // geometrically; frees the old buffer when it moves.
        self.sym("ferra_str_reserve");
        self.rr(&[0x85], RSI, RSI); // test %rsi, %rsi
        self.jcc_code(CC_JS, "ferra_panic_index");
        self.mem_base(&[0x8B], RAX, RDI, -8); // len
        self.rr(&[0x89], RAX, RCX); // mov %rax, %rcx
        self.rr(&[0x01], RSI, RCX); // add %rsi, %rcx (need)
        self.mem_base(&[0x8B], RDX, RDI, -16); // stored
        self.imm8_reg(5, RDX, 16); // cap = stored - 16
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JBE, "sres_done"); // need <= cap
        self.rr(&[0x89], RAX, R8); // save len
        self.rr(&[0x01], RAX, RAX); // 2*len
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax
        self.jcc_local(CC_JAE, "sres_got");
        self.rr(&[0x89], RCX, RAX); // newcap = need
        self.local("sres_got");
        self.imm8_reg(7, RAX, 16); // cmp $16, %rax
        self.jcc_local(CC_JAE, "sres_got2");
        self.mov_imm32_reg(RAX, 16);
        self.local("sres_got2");
        self.push_reg(RDI); // save s
        self.push_reg(R8); // save len
        self.mem_base(&[0x8D], RDI, RAX, 8); // lea 8(%rax), %rdi
        self.call_sym("ferra_alloc");
        self.pop_reg(RCX); // len
        self.pop_reg(RSI); // s
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0x89], RCX, RAX, 0); // len prefix
        self.rr(&[0x89], RSI, R9); // save s
        self.mem_base(&[0x8D], R8, RAX, 8); // new data ptr
        self.rr(&[0x89], R8, RDI); // dst
        self.bytes(&[0xF3, 0xA4]); // rep movsb (copy len bytes)
        self.push_reg(R8); // save new ptr (alignment)
        self.rr(&[0x89], R9, RDI); // old s
        self.call_sym("ferra_drop_string");
        self.pop_reg(RAX); // new ptr
        self.ret();
        self.local("sres_done");
        self.rr(&[0x89], RDI, RAX); // return s
        self.ret();

        // ferra_str_append(s in %rdi, x in %rsi) -> %rax: append
        // x's bytes to s (amortized). x may alias s.
        self.sym("ferra_str_append");
        self.mem_base(&[0x8B], RAX, RDI, -8); // len
        self.mem_base(&[0x8B], RCX, RSI, -8); // addlen
        self.rr(&[0x89], RAX, RDX);
        self.rr(&[0x01], RCX, RDX); // need
        self.mem_base(&[0x8B], R8, RDI, -16);
        self.imm8_reg(5, R8, 16); // cap
        self.rr(&[0x39], R8, RDX); // cmp %r8, %rdx
        self.jcc_local(CC_JBE, "sapp_inplace");
        self.push_reg(RSI); // save x (alignment)
        self.rr(&[0x89], RCX, RSI); // additional = addlen
        self.call_sym("ferra_str_reserve");
        self.pop_reg(RSI); // x
        self.rr(&[0x89], RAX, RDI); // s = reserved
        self.local("sapp_inplace");
        self.mem_base(&[0x8B], RAX, RDI, -8); // len
        self.mem_base(&[0x8B], RCX, RSI, -8); // addlen
        self.rr(&[0x89], RDI, R8);
        self.rr(&[0x01], RAX, R8); // dst = s + len
        self.rr(&[0x01], RCX, RAX); // new len
        self.mem_base(&[0x89], RAX, RDI, -8); // store len
        self.push_reg(RDI); // save s (alignment)
        self.rr(&[0x89], R8, RDI); // dst
        self.bytes(&[0xF3, 0xA4]); // rep movsb
        self.pop_reg(RAX); // s
        self.ret();

        // ferra_str_append_byte(s in %rdi, b in %rsi) -> %rax
        self.sym("ferra_str_append_byte");
        self.mem_base(&[0x8B], RAX, RDI, -8); // len
        self.rr(&[0x89], RAX, RDX);
        self.reg_op(&[0xFF], 0, RDX); // need = len + 1
        self.mem_base(&[0x8B], R8, RDI, -16);
        self.imm8_reg(5, R8, 16); // cap
        self.rr(&[0x39], R8, RDX);
        self.jcc_local(CC_JBE, "sab_inplace");
        self.push_reg(RSI); // save b (alignment)
        self.mov_imm32_reg(RSI, 1);
        self.call_sym("ferra_str_reserve");
        self.pop_reg(RSI); // b
        self.rr(&[0x89], RAX, RDI);
        self.local("sab_inplace");
        self.mem_base(&[0x8B], RAX, RDI, -8); // len
        self.bytes(&[0x40, 0x88, 0x34, 0x07]); // movb %sil, (%rdi,%rax)
        self.reg_op(&[0xFF], 0, RAX); // len += 1
        self.mem_base(&[0x89], RAX, RDI, -8);
        self.rr(&[0x89], RDI, RAX);
        self.ret();

        // ferra_str_slice_checked(s, a, b): panic unless
        // 0 <= a <= b <= len (unsigned compares catch negatives).
        self.sym("ferra_str_slice_checked");
        self.mem_base(&[0x8B], RAX, RDI, -8); // len
        self.rr(&[0x39], RAX, RDX); // cmp %rax, %rdx (b > len?)
        self.jcc_code(CC_JA, "ferra_panic_index");
        self.rr(&[0x39], RDX, RSI); // cmp %rdx, %rsi (a > b?)
        self.jcc_code(CC_JA, "ferra_panic_index");
        self.jmp_code("ferra_str_slice");

        // ferra_vec_pop(vec in %rdi) -> %rax: Option box.
        self.sym("ferra_vec_pop");
        self.mem_base(&[0x8B], RAX, RDI, 0); // len
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JE, "vpop_none");
        self.reg_op(&[0xFF], 1, RAX); // len -= 1
        self.mem_base(&[0x89], RAX, RDI, 0);
        // mov 16(%rdi,%rax,8), %rsi (payload = data[len])
        self.bytes(&[0x48, 0x8B, 0x74, 0xC7, 0x10]);
        self.mov_imm32_reg(RDI, 1); // tag Some
        self.jmp_code("ferra_enum_new");
        self.local("vpop_none");
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi
        self.jmp_code("ferra_enum_new");

        // ferra_vec_insert(vec, idx, elem) -> %rax vec
        self.sym("ferra_vec_insert");
        self.mem_base(&[0x8B], RAX, RDI, 0); // len
        self.rr(&[0x39], RAX, RSI); // cmp %rax, %rsi (idx > len?)
        self.jcc_code(CC_JA, "ferra_panic_index");
        self.mem_base(&[0x8B], RCX, RDI, 8); // cap
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax (len < cap?)
        self.jcc_local(CC_JB, "vins_shift");
        self.rr(&[0x85], RCX, RCX);
        self.jcc_local(CC_JNE, "vins_double");
        self.mov_imm32_reg(RCX, 4);
        self.jmp_local("vins_gotcap");
        self.local("vins_double");
        self.rr(&[0x01], RCX, RCX); // cap *= 2
        self.local("vins_gotcap");
        self.push_reg(RSI); // idx
        self.push_reg(RDX); // elem
        self.push_reg(RCX); // new cap
        self.rr(&[0x89], RCX, RAX);
        self.shift_imm8(4, RAX, 3); // new_cap * 8
        self.imm8_reg(0, RAX, 16);
        self.rr(&[0x89], RAX, RSI); // realloc size
        self.call_sym("ferra_realloc");
        self.pop_reg(RCX); // new cap
        self.pop_reg(RDX); // elem
        self.pop_reg(RSI); // idx
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0x89], RCX, RAX, 8); // cap
        self.rr(&[0x89], RAX, RDI); // vec
        self.local("vins_shift");
        self.mem_base(&[0x8B], RAX, RDI, 0); // i = len
        self.local("vins_loop");
        self.rr(&[0x39], RSI, RAX); // cmp %rsi, %rax (i <= idx?)
        self.jcc_local(CC_JBE, "vins_done");
        // mov 8(%rdi,%rax,8), %rcx (data[i-1])
        self.bytes(&[0x48, 0x8B, 0x4C, 0xC7, 0x08]);
        // mov %rcx, 16(%rdi,%rax,8) (data[i])
        self.bytes(&[0x48, 0x89, 0x4C, 0xC7, 0x10]);
        self.reg_op(&[0xFF], 1, RAX); // i -= 1
        self.jmp_local("vins_loop");
        self.local("vins_done");
        // mov %rdx, 16(%rdi,%rsi,8) (data[idx] = elem)
        self.bytes(&[0x48, 0x89, 0x54, 0xF7, 0x10]);
        self.mem_base(&[0x8B], RAX, RDI, 0);
        self.reg_op(&[0xFF], 0, RAX); // len += 1
        self.mem_base(&[0x89], RAX, RDI, 0);
        self.rr(&[0x89], RDI, RAX);
        self.ret();

        // ferra_vec_remove(vec, idx) -> %rax elem
        self.sym("ferra_vec_remove");
        self.mem_base(&[0x8B], RAX, RDI, 0); // len
        self.rr(&[0x39], RAX, RSI); // cmp %rax, %rsi (idx >= len?)
        self.jcc_code(CC_JAE, "ferra_panic_index");
        // mov 16(%rdi,%rsi,8), %rdx (elem)
        self.bytes(&[0x48, 0x8B, 0x54, 0xF7, 0x10]);
        self.rr(&[0x89], RSI, RCX); // i = idx
        self.local("vrem_loop");
        self.rr(&[0x89], RCX, R8);
        self.reg_op(&[0xFF], 0, R8); // i + 1
        self.rr(&[0x39], RAX, R8); // cmp %rax, %r8 (i+1 >= len?)
        self.jcc_local(CC_JAE, "vrem_done");
        // mov 24(%rdi,%rcx,8), %r9 (data[i+1])
        self.bytes(&[0x4C, 0x8B, 0x4C, 0xCF, 0x18]);
        // mov %r9, 16(%rdi,%rcx,8) (data[i])
        self.bytes(&[0x4C, 0x89, 0x4C, 0xCF, 0x10]);
        self.reg_op(&[0xFF], 0, RCX); // i += 1
        self.jmp_local("vrem_loop");
        self.local("vrem_done");
        self.reg_op(&[0xFF], 1, RAX); // len -= 1
        self.mem_base(&[0x89], RAX, RDI, 0);
        self.rr(&[0x89], RDX, RAX); // elem
        self.ret();

        // ferra_vec_swap_remove(vec, idx) -> %rax elem
        self.sym("ferra_vec_swap_remove");
        self.mem_base(&[0x8B], RAX, RDI, 0); // len
        self.rr(&[0x39], RAX, RSI);
        self.jcc_code(CC_JAE, "ferra_panic_index");
        // mov 16(%rdi,%rsi,8), %rdx (elem)
        self.bytes(&[0x48, 0x8B, 0x54, 0xF7, 0x10]);
        self.reg_op(&[0xFF], 1, RAX); // len -= 1
        self.mem_base(&[0x89], RAX, RDI, 0);
        // mov 16(%rdi,%rax,8), %rcx (last)
        self.bytes(&[0x48, 0x8B, 0x4C, 0xC7, 0x10]);
        // mov %rcx, 16(%rdi,%rsi,8) (data[idx] = last)
        self.bytes(&[0x48, 0x89, 0x4C, 0xF7, 0x10]);
        self.rr(&[0x89], RDX, RAX);
        self.ret();

        // ferra_vec_truncate(vec, n, drop_kind): drop_kind 1
        // frees truncated String elements.
        self.sym("ferra_vec_truncate");
        self.rr(&[0x85], RSI, RSI); // test %rsi, %rsi
        self.jcc_code(CC_JS, "ferra_panic_index");
        self.mem_base(&[0x8B], RAX, RDI, 0); // len
        self.rr(&[0x39], RAX, RSI); // cmp %rax, %rsi (n >= len?)
        self.jcc_local(CC_JAE, "vtr_done");
        self.rr(&[0x85], RDX, RDX);
        self.jcc_local(CC_JE, "vtr_setlen");
        self.push_reg(RDI); // vec   [rsp+24]
        self.push_reg(RSI); // n     [rsp+16]
        self.push_reg(RAX); // len   [rsp+8]
        self.push_reg(RSI); // i = n [rsp]
        self.local("vtr_loop");
        self.bytes(&[0x48, 0x8B, 0x0C, 0x24]); // mov (%rsp), %rcx (i)
        self.bytes(&[0x48, 0x3B, 0x4C, 0x24, 0x08]); // cmp 8(%rsp), %rcx (i >= len?)
        self.jcc_local(CC_JAE, "vtr_dropdone");
        self.bytes(&[0x48, 0x8B, 0x7C, 0x24, 0x18]); // mov 24(%rsp), %rdi (vec)
        // mov 16(%rdi,%rcx,8), %rdi (elem)
        self.bytes(&[0x48, 0x8B, 0x7C, 0xCF, 0x10]);
        self.imm8_reg(5, RSP, 8); // align for call
        self.call_sym("ferra_drop_string");
        self.imm8_reg(0, RSP, 8);
        self.bytes(&[0x48, 0x8B, 0x0C, 0x24]); // mov (%rsp), %rcx
        self.reg_op(&[0xFF], 0, RCX); // i += 1
        self.bytes(&[0x48, 0x89, 0x0C, 0x24]); // mov %rcx, (%rsp)
        self.jmp_local("vtr_loop");
        self.local("vtr_dropdone");
        self.pop_reg(RAX); // i (discard)
        self.pop_reg(RAX); // len (discard)
        self.pop_reg(RSI); // n
        self.pop_reg(RDI); // vec
        self.local("vtr_setlen");
        self.mem_base(&[0x89], RSI, RDI, 0); // len = n
        self.local("vtr_done");
        self.ret();

        // ferra_vec_reserve(vec, additional) -> %rax vec
        self.sym("ferra_vec_reserve");
        self.rr(&[0x85], RSI, RSI);
        self.jcc_code(CC_JS, "ferra_panic_index");
        self.mem_base(&[0x8B], RAX, RDI, 0); // len
        self.rr(&[0x89], RAX, RCX);
        self.rr(&[0x01], RSI, RCX); // need
        self.mem_base(&[0x8B], RDX, RDI, 8); // cap
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx (need <= cap?)
        self.jcc_local(CC_JBE, "vres_done");
        self.rr(&[0x89], RDX, RAX);
        self.rr(&[0x01], RAX, RAX); // 2*cap
        self.rr(&[0x39], RCX, RAX);
        self.jcc_local(CC_JAE, "vres_got");
        self.rr(&[0x89], RCX, RAX); // newcap = need
        self.local("vres_got");
        self.imm8_reg(7, RAX, 4); // cmp $4, %rax
        self.jcc_local(CC_JAE, "vres_got2");
        self.mov_imm32_reg(RAX, 4);
        self.local("vres_got2");
        self.push_reg(RAX); // new cap (alignment)
        self.rr(&[0x89], RAX, RSI);
        self.shift_imm8(4, RSI, 3); // new_cap * 8
        self.imm8_reg(0, RSI, 16); // + header
        self.call_sym("ferra_realloc");
        self.pop_reg(RCX); // new cap
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0x89], RCX, RAX, 8); // cap
        self.ret();
        self.local("vres_done");
        self.rr(&[0x89], RDI, RAX);
        self.ret();
    }

    /// `ferra_string_from_char(c in %rdi) -> %rax`: a one-byte
    /// `String` holding the low byte of `c`.
    fn emit_string_from_char(&mut self) {
        self.sym("ferra_string_from_char");
        self.imm8_reg(5, RSP, 8); // sub $8, %rsp (1-byte buffer)
        // movb %dil, (%rsp).
        self.bytes(&[0x40, 0x88, 0x3C, 0x24]);
        self.rr(&[0x89], RSP, RDI); // mov %rsp, %rdi
        self.mov_imm32_reg(RSI, 1);
        self.call_sym("ferra_string_from_bytes");
        self.imm8_reg(0, RSP, 8); // add $8, %rsp
        self.ret();
    }

    /// `ferra_int_to_string(value in %rdi) -> %rax`: the signed
    /// decimal rendering of the value as a fresh `String` (same
    /// digits as `ferra_write_i64`, including INT64_MIN).
    fn emit_int_to_string(&mut self) {
        self.sym("ferra_int_to_string");
        self.imm8_reg(5, RSP, 40); // sub $40, %rsp (32-byte digit buffer)
        // REX is W+R (reg field r8 extended; SIB base rsp is not,
        // so no B bit — 0x49 here would turn the base into r12).
        self.bytes(&[0x4C, 0x8D, 0x44, 0x24, 0x20]); // lea 32(%rsp), %r8 (end)
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax
        self.rr(&[0x89], RAX, R10); // mov %rax, %r10 (original, for sign)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNS, "its_mag");
        self.reg_op(&[0xF7], 3, RAX); // neg %rax (unsigned magnitude)
        self.local("its_mag");
        self.mov_imm32_reg(RCX, 10); // mov $10, %rcx
        self.local("its_loop");
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.reg_op(&[0xF7], 6, RCX); // div %rcx (rax = quot, rdx = rem)
        self.bytes(&[0x80, 0xC2, 48]); // add $48, %dl ('0' + digit)
        self.reg_op(&[0xFF], 1, R8); // dec %r8
        self.bytes(&[0x41, 0x88, 0x10]); // mov %dl, (%r8)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "its_loop");
        self.rr(&[0x85], R10, R10); // test %r10, %r10
        self.jcc_local(CC_JNS, "its_write");
        self.reg_op(&[0xFF], 1, R8); // dec %r8
        self.bytes(&[0x41, 0xC6, 0x00, 45]); // movb $45, (%r8) ('-')
        self.local("its_write");
        self.rr(&[0x89], R8, RDI); // mov %r8, %rdi (ptr)
        self.bytes(&[0x48, 0x8D, 0x54, 0x24, 0x20]); // lea 32(%rsp), %rdx (end)
        self.rr(&[0x29], R8, RDX); // sub %r8, %rdx (len)
        self.rr(&[0x89], RDX, RSI); // mov %rdx, %rsi (len)
        self.call_sym("ferra_string_from_bytes");
        self.imm8_reg(0, RSP, 40); // add $40, %rsp
        self.ret();
    }

    /// `ferra_bool_to_string(value in %rdi) -> %rax`: `"true"` /
    /// `"false"` as a fresh `String` (tail-jumps to
    /// `ferra_string_from_bytes`).
    fn emit_bool_to_string(&mut self) {
        self.sym("ferra_bool_to_string");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JE, "bts_false");
        self.lea_rip(RDI, ".Lferra_true");
        self.mov_imm32_reg(RSI, 4);
        self.jmp_code("ferra_string_from_bytes");
        self.local("bts_false");
        self.lea_rip(RDI, ".Lferra_false");
        self.mov_imm32_reg(RSI, 5);
        self.jmp_code("ferra_string_from_bytes");
    }

    /// `ferra_str_contains(s in %rdi, needle in %rsi) -> %rax`: 1
    /// if `needle` occurs in `s`, else 0. An empty needle is
    /// contained everywhere. Naive scan. `%r12` (callee-saved)
    /// holds the scan limit, so it is pushed/popped here.
    fn emit_str_contains(&mut self) {
        self.sym("ferra_str_contains");
        self.push_reg(R12); // save limit register
        self.mem_base(&[0x8B], RAX, RDI, -8); // mov -8(%rdi), %rax (s_len)
        self.mem_base(&[0x8B], RCX, RSI, -8); // mov -8(%rsi), %rcx (n_len)
        self.rr(&[0x85], RCX, RCX); // test %rcx, %rcx
        self.jcc_local(CC_JE, "sc_true"); // empty needle
        self.rr(&[0x39], RAX, RCX); // cmp %rax, %rcx
        self.jcc_local(CC_JA, "sc_false"); // needle longer than s
        self.rr(&[0x89], RAX, R12); // mov %rax, %r12 (s_len)
        self.rr(&[0x29], RCX, R12); // sub %rcx, %r12 (limit)
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx (i = 0)
        self.local("sc_outer");
        self.rr(&[0x39], R12, RDX); // cmp %r12, %rdx
        self.jcc_local(CC_JA, "sc_false"); // i > limit
        self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d (j = 0)
        self.local("sc_inner");
        self.rr(&[0x39], RCX, R9); // cmp %rcx, %r9
        self.jcc_local(CC_JE, "sc_true"); // j == n_len: found
        self.rr(&[0x89], RDX, RAX); // mov %rdx, %rax (i)
        self.rr(&[0x01], R9, RAX); // add %r9, %rax (i + j)
        self.movzbq_indexed(R10, RDI); // movzbq (%rdi,%rax), %r10 (s byte)
        self.rr(&[0x89], RSI, RAX); // mov %rsi, %rax (needle)
        self.rr(&[0x01], R9, RAX); // add %r9, %rax (needle + j)
        self.movzbq_base(R8, RAX); // movzbq (%rax), %r8 (needle byte)
        self.rr(&[0x39], R8, R10); // cmp %r8, %r10
        self.jcc_local(CC_JNE, "sc_next");
        self.reg_op(&[0xFF], 0, R9); // inc %r9
        self.jmp_local("sc_inner");
        self.local("sc_next");
        self.reg_op(&[0xFF], 0, RDX); // inc %rdx (i += 1)
        self.jmp_local("sc_outer");
        self.local("sc_true");
        self.bytes(&[0xB8, 0x01, 0x00, 0x00, 0x00]); // mov $1, %eax
        self.pop_reg(R12);
        self.ret();
        self.local("sc_false");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax
        self.pop_reg(R12);
        self.ret();
    }

    /// `ferra_str_find(s in %rdi, needle in %rsi) -> %rax`: the
    /// byte index of the first occurrence of `needle` in `s`, or
    /// -1. An empty needle is found at 0. Same naive scan as
    /// `ferra_str_contains`.
    fn emit_str_find(&mut self) {
        self.sym("ferra_str_find");
        self.push_reg(R12); // save limit register
        self.mem_base(&[0x8B], RAX, RDI, -8); // mov -8(%rdi), %rax (s_len)
        self.mem_base(&[0x8B], RCX, RSI, -8); // mov -8(%rsi), %rcx (n_len)
        self.rr(&[0x85], RCX, RCX); // test %rcx, %rcx
        self.jcc_local(CC_JE, "sf_zero"); // empty needle: 0
        self.rr(&[0x39], RAX, RCX); // cmp %rax, %rcx
        self.jcc_local(CC_JA, "sf_neg"); // needle longer than s
        self.rr(&[0x89], RAX, R12); // mov %rax, %r12 (s_len)
        self.rr(&[0x29], RCX, R12); // sub %rcx, %r12 (limit)
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx (i = 0)
        self.local("sf_outer");
        self.rr(&[0x39], R12, RDX); // cmp %r12, %rdx
        self.jcc_local(CC_JA, "sf_neg"); // i > limit
        self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d (j = 0)
        self.local("sf_inner");
        self.rr(&[0x39], RCX, R9); // cmp %rcx, %r9
        self.jcc_local(CC_JE, "sf_found"); // j == n_len: found
        self.rr(&[0x89], RDX, RAX); // mov %rdx, %rax (i)
        self.rr(&[0x01], R9, RAX); // add %r9, %rax (i + j)
        self.movzbq_indexed(R10, RDI); // movzbq (%rdi,%rax), %r10 (s byte)
        self.rr(&[0x89], RSI, RAX); // mov %rsi, %rax (needle)
        self.rr(&[0x01], R9, RAX); // add %r9, %rax (needle + j)
        self.movzbq_base(R8, RAX); // movzbq (%rax), %r8 (needle byte)
        self.rr(&[0x39], R8, R10); // cmp %r8, %r10
        self.jcc_local(CC_JNE, "sf_next");
        self.reg_op(&[0xFF], 0, R9); // inc %r9
        self.jmp_local("sf_inner");
        self.local("sf_next");
        self.reg_op(&[0xFF], 0, RDX); // inc %rdx (i += 1)
        self.jmp_local("sf_outer");
        self.local("sf_found");
        self.rr(&[0x89], RDX, RAX); // mov %rdx, %rax (index)
        self.pop_reg(R12);
        self.ret();
        self.local("sf_zero");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax
        self.pop_reg(R12);
        self.ret();
        self.local("sf_neg");
        self.mov_imm64_reg(RAX, u64::MAX); // mov $-1, %rax
        self.pop_reg(R12);
        self.ret();
    }

    /// Windows: `CreateFileA(path in %rcx, access in %rdx, share,
    /// security=NULL, disposition, FILE_ATTRIBUTE_NORMAL, NULL) ->
    /// %rax (HANDLE)`. The path and access must already be in
    /// rcx/rdx. 3 stack args (disposition, attributes, template).
    /// `share` is 0 for the `std::fs` helpers (they close the
    /// handle before returning) and FILE_SHARE_READ|WRITE (3)
    /// for `ferra_io_open`, whose handle stays open in a
    /// `BufReader`/`BufWriter` while the program may open the
    /// same path again (v4.11).
    fn win_create_file(&mut self, disposition: u32, share: u32) {
        self.mov_imm32_reg(R8, share); // dwShareMode
        self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d (lpSecurityAttributes = NULL)
        self.win_prologue(3);
        self.mov_imm32_rsp(32, disposition); // dwCreationDisposition
        self.mov_imm32_rsp(40, 0x80); // dwFlagsAndAttributes = FILE_ATTRIBUTE_NORMAL
        self.mov_imm32_rsp(48, 0); // hTemplateFile = NULL
        self.win_call("CreateFileA");
    }

    /// Windows: after a `CreateFileA` (HANDLE in %rax), jump to
    /// `err_label` when the handle is INVALID_HANDLE_VALUE (-1).
    /// Clobbers rcx.
    fn win_check_handle(&mut self, err_label: &'static str) {
        self.mov_imm32_reg(RCX, 0xFFFF_FFFF); // mov $-1, %rcx
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax
        self.jcc_local(CC_JE, err_label);
    }

    /// Windows: `CloseHandle(handle in %rdi)`.
    fn win_close_handle(&mut self) {
        self.rr(&[0x89], RDI, RCX); // mov %rdi, %rcx
        self.win_prologue(0);
        self.win_call("CloseHandle");
    }

    /// Windows: `ferra_write_to_string(path in %rdi, content in
    /// %rsi) -> %rax` — same contract as the Linux version
    /// (create/truncate, write the whole content, `Result<(),
    /// String>` box), via `CreateFileA` / `WriteFile` /
    /// `CloseHandle`. Frame slots (from %rbp): -8 handle, -16
    /// pathbuf, -24 content, -32 len, -40 written, -48 written_count.
    fn emit_write_to_string_windows(&mut self, append: bool) {
        // v4.6: `append` emits `ferra_append_to_string` instead
        // (FILE_APPEND_DATA + OPEN_ALWAYS; labels was_*).
        let (l_loop, l_done, l_open, l_write) = if append {
            ("was_loop", "was_done", "was_open_err", "was_write_err")
        } else {
            ("wws_loop", "wws_done", "wws_open_err", "wws_write_err")
        };
        self.sym(if append {
            "ferra_append_to_string"
        } else {
            "ferra_write_to_string"
        });
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 48); // sub $48, %rsp
        self.mem_rbp(&[0x89], RSI, -24); // mov %rsi, -24(%rbp) (content)
        self.mem_base(&[0x8B], RAX, RSI, -8); // mov -8(%rsi), %rax (len)
        self.mem_rbp(&[0x89], RAX, -32); // mov %rax, -32(%rbp)
        self.call_sym("ferra_path_to_cstr");
        self.mem_rbp(&[0x89], RAX, -16); // pathbuf
        self.mem_rbp(&[0x8B], RCX, -16); // lpFileName
        if append {
            self.mov_imm32_reg(RDX, 0x0000_0004); // FILE_APPEND_DATA
            self.win_create_file(4, 0); // OPEN_ALWAYS
        } else {
            self.mov_imm32_reg(RDX, 0x4000_0000); // GENERIC_WRITE
            self.win_create_file(2, 0); // CREATE_ALWAYS
        }
        self.win_check_handle(l_open);
        self.mem_rbp(&[0x89], RAX, -8); // handle
        self.mem_rbp(&[0xC7], 0, -40);
        self.u32(0); // movq $0, -40(%rbp) (written)
        self.local(l_loop);
        self.mem_rbp(&[0x8B], RAX, -40); // written
        self.mem_rbp(&[0x3B], RAX, -32); // cmp -32(%rbp), %rax
        self.jcc_local(CC_JAE, l_done); // written >= len
        self.mem_rbp(&[0x8B], RCX, -8); // hFile
        self.mem_rbp(&[0x8B], RDX, -24); // content
        self.mem_rbp(&[0x03], RDX, -40); // add -40(%rbp), %rdx (content + written)
        self.mem_rbp(&[0x8B], R8, -32); // len
        self.mem_rbp(&[0x2B], R8, -40); // sub -40(%rbp), %r8 (len - written)
        self.mem_rbp(&[0x8D], R9, -48); // lea -48(%rbp), %r9 (&written_count)
        self.win_prologue(1); // 1 stack arg: lpOverlapped
        self.mov_imm32_rsp(32, 0); // lpOverlapped = NULL
        self.win_call("WriteFile");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (BOOL)
        self.jcc_local(CC_JE, l_write);
        self.mem_rbp(&[0x8B], RAX, -48); // bytes written (a DWORD:
        self.zext_eax(); // zero-extend it — see `zext_eax`)
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JE, l_write); // 0 bytes: no progress
        self.mem_rbp(&[0x01], RAX, -40); // add %rax, -40(%rbp) (written += n)
        self.jmp_local(l_loop);
        self.local(l_done);
        self.mem_rbp(&[0x8B], RDI, -8); // CloseHandle(handle)
        self.win_close_handle();
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (payload unused)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local(l_open);
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_open_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local(l_write);
        self.mem_rbp(&[0x8B], RDI, -8); // CloseHandle(handle)
        self.win_close_handle();
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_write_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
    }

    /// Windows: `ferra_write_bytes(path in %rdi, data in %rsi,
    /// len in %rdx) -> %rax` — same contract as Linux (one byte
    /// per `WriteFile` call, from the low byte of each 8-byte
    /// slot — the slot address itself is the buffer). Frame slots:
    /// -8 handle, -16 pathbuf, -24 data, -32 len, -40 i, -48 count.
    fn emit_write_bytes_windows(&mut self, append: bool) {
        let (l_loop, l_done, l_open, l_write) = if append {
            ("wab_loop", "wab_done", "wab_open_err", "wab_write_err")
        } else {
            ("wwb_loop", "wwb_done", "wwb_open_err", "wwb_write_err")
        };
        self.sym(if append {
            "ferra_append_bytes"
        } else {
            "ferra_write_bytes"
        });
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 48); // sub $48, %rsp
        self.mem_rbp(&[0x89], RSI, -24); // mov %rsi, -24(%rbp) (data)
        self.mem_rbp(&[0x89], RDX, -32); // mov %rdx, -32(%rbp) (len)
        self.call_sym("ferra_path_to_cstr");
        self.mem_rbp(&[0x89], RAX, -16); // pathbuf
        self.mem_rbp(&[0x8B], RCX, -16); // lpFileName
        if append {
            self.mov_imm32_reg(RDX, 0x0000_0004); // FILE_APPEND_DATA
            self.win_create_file(4, 0); // OPEN_ALWAYS
        } else {
            self.mov_imm32_reg(RDX, 0x4000_0000); // GENERIC_WRITE
            self.win_create_file(2, 0); // CREATE_ALWAYS
        }
        self.win_check_handle(l_open);
        self.mem_rbp(&[0x89], RAX, -8); // handle
        self.mem_rbp(&[0xC7], 0, -40);
        self.u32(0); // movq $0, -40(%rbp) (i)
        self.local(l_loop);
        self.mem_rbp(&[0x8B], RAX, -40); // i
        self.mem_rbp(&[0x3B], RAX, -32); // cmp -32(%rbp), %rax
        self.jcc_local(CC_JAE, l_done); // i >= len
        self.mem_rbp(&[0x8B], RCX, -8); // hFile
        self.mem_rbp(&[0x8B], RDX, -24); // data
        self.mem_rbp(&[0x8B], RAX, -40); // i
        self.shift_imm8(4, RAX, 3); // shl $3, %rax (i * 8)
        self.rr(&[0x01], RAX, RDX); // add %rax, %rdx (data + i*8)
        self.mov_imm32_reg(R8, 1); // nNumberOfBytesToWrite = 1
        self.mem_rbp(&[0x8D], R9, -48); // lea -48(%rbp), %r9 (&count)
        self.win_prologue(1);
        self.mov_imm32_rsp(32, 0); // lpOverlapped = NULL
        self.win_call("WriteFile");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JE, l_write);
        self.mem_rbp(&[0x8B], RAX, -48); // count (a DWORD:
        self.zext_eax(); // zero-extend it — see `zext_eax`)
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JE, l_write);
        self.mem_rbp(&[0xFF], 0, -40); // incq -40(%rbp) (i += 1)
        self.jmp_local(l_loop);
        self.local(l_done);
        self.mem_rbp(&[0x8B], RDI, -8); // CloseHandle(handle)
        self.win_close_handle();
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (payload unused)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local(l_open);
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_open_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local(l_write);
        self.mem_rbp(&[0x8B], RDI, -8); // CloseHandle(handle)
        self.win_close_handle();
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_write_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
    }

    /// Windows: `ferra_read_to_string(path: &str in %rdi) -> %rax`:
    /// read a whole file into a `Result<String, String>` box — `Ok`
    /// (tag 0) with the contents, `Err` (tag 1) with "cannot open
    /// file" / "cannot read file". Same frame layout as the Linux
    /// version (-8 handle, -16 buf, -24 cap, -32 len, -40 path_len,
    /// -48 pathbuf, -56 path), plus -64 read_count.
    fn emit_read_to_string_windows(&mut self) {
        self.sym("ferra_read_to_string");
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 64); // sub $64, %rsp
        self.mem_rbp(&[0x89], RDI, -56); // mov %rdi, -56(%rbp) (path)
        self.mem_base(&[0x8B], RAX, RDI, -8); // mov -8(%rdi), %rax (len)
        self.mem_rbp(&[0x89], RAX, -40); // mov %rax, -40(%rbp) (path_len)
        self.mem_base(&[0x8D], RDI, RAX, 1); // lea 1(%rax), %rdi (len+1)
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -48); // pathbuf
        self.mem_rbp(&[0x8B], RSI, -56); // src = path
        self.rr(&[0x89], RAX, RDI); // dst = pathbuf
        self.mem_rbp(&[0x8B], RCX, -40); // len
        self.bytes(&[0xF3, 0xA4]); // rep movsb
        self.bytes(&[0xC6, 0x07, 0x00]); // movb $0, (%rdi) (NUL)
        self.mem_rbp(&[0x8B], RCX, -48); // lpFileName
        self.mov_imm32_reg_zext(RDX, 0x8000_0000); // GENERIC_READ
        self.win_create_file(3, 0); // OPEN_EXISTING
        self.win_check_handle("wrs_open_err");
        self.mem_rbp(&[0x89], RAX, -8); // handle
        self.mov_imm32_reg(RDI, 4104); // alloc(4096 + 8)
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -16); // buf
        self.mem_rbp(&[0xC7], 0, -24);
        self.u32(4096); // movq $4096, -24(%rbp) (cap)
        self.mem_rbp(&[0xC7], 0, -32);
        self.u32(0); // movq $0, -32(%rbp) (len)
        self.local("wrs_loop");
        self.mem_rbp(&[0x8B], RAX, -32); // len
        self.mem_rbp(&[0x3B], RAX, -24); // cmp -24(%rbp), %rax
        self.jcc_local(CC_JNE, "wrs_read");
        self.mem_rbp(&[0x8B], RDI, -16); // buf
        self.mem_rbp(&[0x8B], RAX, -24); // cap
        self.rr(&[0x01], RAX, RAX); // add %rax, %rax (cap *= 2)
        self.mem_rbp(&[0x89], RAX, -24); // cap = cap*2
        self.mem_base(&[0x8D], RSI, RAX, 8); // lea 8(%rax), %rsi (size)
        self.call_sym("ferra_realloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -16); // buf
        self.local("wrs_read");
        self.mem_rbp(&[0x8B], RCX, -8); // hFile
        self.mem_rbp(&[0x8B], RDX, -16); // buf
        self.imm8_reg(0, RDX, 8); // add $8, %rdx
        self.mem_rbp(&[0x03], RDX, -32); // add -32(%rbp), %rdx (buf+8+len)
        self.mem_rbp(&[0x8B], R8, -24); // cap
        self.mem_rbp(&[0x2B], R8, -32); // sub -32(%rbp), %r8 (cap-len)
        self.mem_rbp(&[0x8D], R9, -64); // lea -64(%rbp), %r9 (&read_count)
        self.win_prologue(1);
        self.mov_imm32_rsp(32, 0); // lpOverlapped = NULL
        self.win_call("ReadFile");
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (BOOL)
        self.jcc_local(CC_JE, "wrs_read_err");
        self.mem_rbp(&[0x8B], RAX, -64); // bytes read (a DWORD:
        self.zext_eax(); // zero-extend it — the upper 32 bits
        // of the slot are stale garbage, see `zext_eax`)
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JE, "wrs_done"); // 0 bytes: EOF
        self.mem_rbp(&[0x01], RAX, -32); // add %rax, -32(%rbp) (len += n)
        self.jmp_local("wrs_loop");
        self.local("wrs_done");
        self.mem_rbp(&[0x8B], RDI, -8); // CloseHandle(handle)
        self.win_close_handle();
        self.mem_rbp(&[0x8B], RDI, -48); // free(pathbuf)
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RAX, -16); // buf
        self.mem_rbp(&[0x8B], RCX, -32); // len
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) ([buf] = len)
        self.mem_base(&[0x8D], RSI, RAX, 8); // lea 8(%rax), %rsi (payload)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("wrs_open_err");
        self.mem_rbp(&[0x8B], RDI, -48); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_open_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("wrs_read_err");
        self.mem_rbp(&[0x8B], RDI, -8); // CloseHandle(handle)
        self.win_close_handle();
        self.mem_rbp(&[0x8B], RDI, -16); // free(buf)
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RDI, -48); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_read_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
    }

    /// B0b file-writing helpers (mirroring `codegen.rs`). All
    /// three return a `Result<(), String>` box: `Ok` is tag 0 with
    /// an unused payload, `Err` is tag 1 with a message `String`.
    ///
    /// `ferra_path_to_cstr(path in %rdi) -> %rax`: an internal
    /// helper — an allocated NUL-terminated copy of a `&str` /
    /// `String`, which the caller frees with `ferra_free`.
    fn emit_path_to_cstr(&mut self) {
        self.sym("ferra_path_to_cstr");
        self.mem_base(&[0x8B], RAX, RDI, -8); // mov -8(%rdi), %rax (len)
        self.push_reg(RDI); // save path
        self.push_reg(RAX); // save len
        self.mem_base(&[0x8D], RDI, RAX, 1); // lea 1(%rax), %rdi (alloc len+1)
        self.call_sym("ferra_alloc");
        self.pop_reg(RCX); // len
        self.pop_reg(RSI); // src
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (dst = base)
        self.bytes(&[0xF3, 0xA4]); // rep movsb (copy len bytes)
        self.bytes(&[0xC6, 0x07, 0x00]); // movb $0, (%rdi) (NUL terminator)
        self.ret();
    }

    /// `ferra_write_to_string(path in %rdi, content in %rsi) ->
    /// %rax`: create or truncate the file and write the whole
    /// content (looping over partial writes). Frame slots (from
    /// %rbp): -8 fd, -16 pathbuf, -24 content, -32 len,
    /// -40 written.
    fn emit_write_to_string(&mut self, append: bool) {
        if self.is_windows() {
            return self.emit_write_to_string_windows(append);
        }
        // v4.6: `append` emits `ferra_append_to_string`
        // (O_APPEND instead of O_TRUNC; labels fas_*).
        let (l_loop, l_done, l_open, l_write) = if append {
            ("fas_loop", "fas_done", "fas_open_err", "fas_write_err")
        } else {
            ("fws_loop", "fws_done", "fws_open_err", "fws_write_err")
        };
        self.sym(if append {
            "ferra_append_to_string"
        } else {
            "ferra_write_to_string"
        });
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 48); // sub $48, %rsp
        self.mem_rbp(&[0x89], RSI, -24); // mov %rsi, -24(%rbp) (content)
        self.mem_base(&[0x8B], RAX, RSI, -8); // mov -8(%rsi), %rax (len)
        self.mem_rbp(&[0x89], RAX, -32); // mov %rax, -32(%rbp)
        self.call_sym("ferra_path_to_cstr");
        self.mem_rbp(&[0x89], RAX, -16); // pathbuf
        self.mem_rbp(&[0x8B], RDI, -16); // open(pathbuf, O_WRONLY|O_CREAT|O_TRUNC, 0644)
        if self.is_macos() {
            // O_WRONLY|O_CREAT|O_TRUNC, or |O_APPEND (v4.6).
            self.mov_imm32_reg(RSI, if append { 0x209 } else { 0x601 });
            self.mov_imm32_reg(RDX, 420); // mode 0644
            self.mac_call("open");
            self.imm8_reg(7, RAX, 0xFF); // cmp $-1, %rax
            self.jcc_local(CC_JE, l_open);
        } else {
            self.mov_imm32_reg(RSI, if append { 1089 } else { 577 });
            self.mov_imm32_reg(RDX, 420);
            self.mov_imm32_reg(RAX, 2); // SYS_open
            self.syscall();
            self.rr(&[0x85], RAX, RAX);
            self.jcc_local(CC_JS, l_open);
        }
        self.mem_rbp(&[0x89], RAX, -8); // fd
        self.mem_rbp(&[0xC7], 0, -40);
        self.u32(0); // movq $0, -40(%rbp) (written)
        self.local(l_loop);
        self.mem_rbp(&[0x8B], RAX, -40); // written
        self.mem_rbp(&[0x3B], RAX, -32); // cmp -32(%rbp), %rax
        self.jcc_local(CC_JAE, l_done); // written >= len
        self.mem_rbp(&[0x8B], RDI, -8); // fd
        self.mem_rbp(&[0x8B], RSI, -24); // content
        self.mem_rbp(&[0x03], RSI, -40); // add -40(%rbp), %rsi (content + written)
        self.mem_rbp(&[0x8B], RDX, -32); // len
        self.mem_rbp(&[0x2B], RDX, -40); // sub -40(%rbp), %rdx (len - written)
        if self.is_macos() {
            self.mac_call("write");
        } else {
            self.mov_imm32_reg(RAX, 1); // SYS_write
            self.syscall();
        }
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JLE, l_write);
        self.mem_rbp(&[0x01], RAX, -40); // add %rax, -40(%rbp) (written += n)
        self.jmp_local(l_loop);
        self.local(l_done);
        self.mem_rbp(&[0x8B], RDI, -8); // close(fd)
        if self.is_macos() {
            self.mac_call("close");
        } else {
            self.mov_imm32_reg(RAX, 3); // SYS_close
            self.syscall();
        }
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (payload unused)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local(l_open);
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_open_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local(l_write);
        self.mem_rbp(&[0x8B], RDI, -8); // close(fd)
        if self.is_macos() {
            self.mac_call("close");
        } else {
            self.mov_imm32_reg(RAX, 3); // SYS_close
            self.syscall();
        }
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_write_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
    }

    /// `ferra_write_bytes(path in %rdi, data in %rsi, len in %rdx)
    /// -> %rax`: like `ferra_write_to_string`, but `data` points
    /// at `len` 8-byte slots (a `Vec<u8>`'s elements, or a `&[u8]`
    /// slice's data) and the low byte of each slot is written, one
    /// byte per `write` syscall. Frame slots (from %rbp): -8 fd,
    /// -16 pathbuf, -24 data, -32 len, -40 i.
    fn emit_write_bytes(&mut self, append: bool) {
        if self.is_windows() {
            return self.emit_write_bytes_windows(append);
        }
        let (l_loop, l_done, l_open, l_write) = if append {
            ("fab_loop", "fab_done", "fab_open_err", "fab_write_err")
        } else {
            ("fwb_loop", "fwb_done", "fwb_open_err", "fwb_write_err")
        };
        self.sym(if append {
            "ferra_append_bytes"
        } else {
            "ferra_write_bytes"
        });
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 48); // sub $48, %rsp
        self.mem_rbp(&[0x89], RSI, -24); // mov %rsi, -24(%rbp) (data)
        self.mem_rbp(&[0x89], RDX, -32); // mov %rdx, -32(%rbp) (len)
        self.call_sym("ferra_path_to_cstr");
        self.mem_rbp(&[0x89], RAX, -16); // pathbuf
        self.mem_rbp(&[0x8B], RDI, -16); // open(pathbuf, O_WRONLY|O_CREAT|O_TRUNC, 0644)
        if self.is_macos() {
            self.mov_imm32_reg(RSI, if append { 0x209 } else { 0x601 });
            self.mov_imm32_reg(RDX, 420); // mode 0644
            self.mac_call("open");
            self.imm8_reg(7, RAX, 0xFF); // cmp $-1, %rax
            self.jcc_local(CC_JE, l_open);
        } else {
            self.mov_imm32_reg(RSI, if append { 1089 } else { 577 });
            self.mov_imm32_reg(RDX, 420);
            self.mov_imm32_reg(RAX, 2); // SYS_open
            self.syscall();
            self.rr(&[0x85], RAX, RAX);
            self.jcc_local(CC_JS, l_open);
        }
        self.mem_rbp(&[0x89], RAX, -8); // fd
        self.mem_rbp(&[0xC7], 0, -40);
        self.u32(0); // movq $0, -40(%rbp) (i)
        self.local(l_loop);
        self.mem_rbp(&[0x8B], RAX, -40); // i
        self.mem_rbp(&[0x3B], RAX, -32); // cmp -32(%rbp), %rax
        self.jcc_local(CC_JAE, l_done); // i >= len
        self.mem_rbp(&[0x8B], RDI, -8); // fd
        self.mem_rbp(&[0x8B], RSI, -24); // data
        self.mem_rbp(&[0x8B], RCX, -40); // i
        self.shift_imm8(4, RCX, 3); // shl $3, %rcx (i * 8)
        self.rr(&[0x01], RCX, RSI); // add %rcx, %rsi (data + i*8)
        self.mov_imm32_reg(RDX, 1); // count = 1
        if self.is_macos() {
            self.mac_call("write");
        } else {
            self.mov_imm32_reg(RAX, 1); // SYS_write
            self.syscall();
        }
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JLE, l_write);
        self.mem_rbp(&[0xFF], 0, -40); // incq -40(%rbp) (i += 1)
        self.jmp_local(l_loop);
        self.local(l_done);
        self.mem_rbp(&[0x8B], RDI, -8); // close(fd)
        if self.is_macos() {
            self.mac_call("close");
        } else {
            self.mov_imm32_reg(RAX, 3); // SYS_close
            self.syscall();
        }
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (payload unused)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local(l_open);
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_open_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local(l_write);
        self.mem_rbp(&[0x8B], RDI, -8); // close(fd)
        if self.is_macos() {
            self.mac_call("close");
        } else {
            self.mov_imm32_reg(RAX, 3); // SYS_close
            self.syscall();
        }
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_write_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
    }

    /// `ferra_set_executable(path in %rdi) -> %rax`: chmod the
    /// file to 0o755 (SYS_chmod = 90). Frame slots (from %rbp):
    /// -8 pathbuf, -16 chmod result.
    fn emit_set_executable(&mut self) {
        self.sym("ferra_set_executable");
        if self.is_windows() {
            // Windows has no executable bit: always Ok.
            self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
            self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (payload unused)
            self.call_sym("ferra_enum_new");
            self.ret();
            return;
        }
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 16); // sub $16, %rsp
        self.call_sym("ferra_path_to_cstr");
        self.mem_rbp(&[0x89], RAX, -8); // pathbuf
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.mov_imm32_reg(RSI, 493); // mode 0o755
        if self.is_macos() {
            self.mac_call("chmod");
        } else {
            self.mov_imm32_reg(RAX, 90); // SYS_chmod
            self.syscall();
        }
        self.mem_rbp(&[0x89], RAX, -16); // result
        self.mem_rbp(&[0x8B], RDI, -8); // free(pathbuf)
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RAX, -16); // result
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JS, "fse_err");
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (payload unused)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("fse_err");
        self.lea_rip(RDI, ".Lferra_chmod_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
    }


    /// v4.7: `ferra_io_read_fd(fd, n) -> Result<String,String>`
    /// box: one `read` of up to `n` bytes (`Ok("")` at EOF,
    /// short reads are returned as-is). Linux syscall /
    /// macOS libSystem / Windows `ReadFile` via
    /// `ferra_win_read` (v4.11; fd model in
    /// `emit_win_fd_handle`, handle cached at -40(%rbp)).
    fn emit_io_read_fd(&mut self) {
        self.sym("ferra_io_read_fd");
        self.b(0x55);
        self.rr(&[0x89], RSP, RBP);
        self.imm8_reg(5, RSP, 48);
        self.bytes(&[0x48, 0x63, 0xFF]); // movslq %edi, %rdi
        self.mem_rbp(&[0x89], RDI, -8); // fd
        self.bytes(&[0x48, 0x63, 0xF6]); // movslq %esi, %rsi
        self.mem_rbp(&[0x89], RSI, -16); // n
        self.rr(&[0x85], RSI, RSI);
        self.jcc_local(CC_JS, "fio_r_size_err");
        self.mem_rbp(&[0x8B], RAX, -16);
        self.imm8_reg(0, RAX, 8);
        self.rr(&[0x89], RAX, RDI);
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -24); // buf
        if self.is_windows() {
            self.mem_rbp(&[0x8B], RDI, -8); // fd
            self.call_sym("ferra_win_fd_handle");
            self.mem_rbp(&[0x89], RAX, -40); // handle
        }
        self.local("fio_r_loop");
        self.mem_rbp(&[0x8B], RDI, -8); // fd
        self.mem_rbp(&[0x8B], RSI, -24);
        self.imm8_reg(0, RSI, 8); // buf+8
        self.mem_rbp(&[0x8B], RDX, -16); // n
        if self.is_windows() {
            self.mem_rbp(&[0x8B], RDI, -40); // handle
            self.call_sym("ferra_win_read");
            self.rr(&[0x85], RAX, RAX);
            self.jcc_local(CC_JS, "fio_r_err");
        } else if self.is_macos() {
            self.mac_call("read");
            self.imm8_reg(7, RAX, 0xFF); // cmp $-1
            self.jcc_local(CC_JE, "fio_r_err");
        } else {
            self.bytes(&[0x31, 0xC0]); // SYS_read
            self.syscall();
            self.imm8_reg(7, RAX, 0xFC); // EINTR
            self.jcc_local(CC_JE, "fio_r_loop");
            self.rr(&[0x85], RAX, RAX);
            self.jcc_local(CC_JS, "fio_r_err");
        }
        self.mem_rbp(&[0x89], RAX, -32); // len
        self.mem_rbp(&[0x8B], RAX, -24); // buf
        self.mem_rbp(&[0x8B], RCX, -32);
        self.mem_base(&[0x89], RCX, RAX, 0);
        self.mem_base(&[0x8D], RSI, RAX, 8);
        self.bytes(&[0x31, 0xFF]);
        self.call_sym("ferra_enum_new");
        self.b(0xC9);
        self.ret();
        self.local("fio_r_err");
        self.mem_rbp(&[0x8B], RDI, -24);
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_io_read_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI);
        self.mov_imm32_reg(RDI, 1);
        self.call_sym("ferra_enum_new");
        self.b(0xC9);
        self.ret();
        self.local("fio_r_size_err");
        self.lea_rip(RDI, ".Lferra_stdin_size_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI);
        self.mov_imm32_reg(RDI, 1);
        self.call_sym("ferra_enum_new");
        self.b(0xC9);
        self.ret();
    }

    /// v4.7: `ferra_io_write_fd(fd, s) -> Result<(),String>`
    /// box: write all bytes, looping over short writes.
    /// Windows (v4.11): `WriteFile` on the resolved handle
    /// (-40(%rbp)), byte count at -48(%rbp).
    fn emit_io_write_fd(&mut self) {
        self.sym("ferra_io_write_fd");
        self.b(0x55);
        self.rr(&[0x89], RSP, RBP);
        self.imm8_reg(5, RSP, 48);
        self.bytes(&[0x48, 0x63, 0xFF]);
        self.mem_rbp(&[0x89], RDI, -8); // fd
        self.mem_rbp(&[0x89], RSI, -16); // ptr
        self.mem_base(&[0x8B], RAX, RSI, -8); // len
        self.mem_rbp(&[0x89], RAX, -24);
        self.mem_rbp(&[0xC7], 0, -32);
        self.u32(0); // written
        if self.is_windows() {
            self.mem_rbp(&[0x8B], RDI, -8); // fd
            self.call_sym("ferra_win_fd_handle");
            self.mem_rbp(&[0x89], RAX, -40); // handle
        }
        self.local("fio_w_loop");
        self.mem_rbp(&[0x8B], RAX, -32);
        self.mem_rbp(&[0x3B], RAX, -24); // cmp len, written
        self.jcc_local(CC_JAE, "fio_w_ok");
        self.mem_rbp(&[0x8B], RDI, -8);
        self.mem_rbp(&[0x8B], RSI, -16);
        self.mem_rbp(&[0x03], RSI, -32); // ptr+written
        self.mem_rbp(&[0x8B], RDX, -24);
        self.mem_rbp(&[0x2B], RDX, -32); // len-written
        if self.is_windows() {
            // WriteFile(handle, ptr+written, len-written,
            // &count, NULL): reshuffle rdi/rsi/rdx (fd, ptr,
            // len) into rcx/rdx/r8.
            self.rr(&[0x89], RDX, R8); // len-written
            self.rr(&[0x89], RSI, RDX); // ptr+written
            self.mem_rbp(&[0x8B], RCX, -40); // handle
            self.mem_rbp(&[0x8D], R9, -48); // &count
            self.win_prologue(1);
            self.mov_imm32_rsp(32, 0); // lpOverlapped = NULL
            self.win_call("WriteFile");
            self.rr(&[0x85], RAX, RAX); // BOOL
            self.jcc_local(CC_JE, "fio_w_err");
            self.mem_rbp(&[0x8B], RAX, -48); // bytes written
            self.zext_eax();
        } else if self.is_macos() {
            self.mac_call("write");
        } else {
            self.mov_imm32_reg(RAX, 1); // SYS_write
            self.syscall();
            self.imm8_reg(7, RAX, 0xFC);
            self.jcc_local(CC_JE, "fio_w_loop");
        }
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JLE, "fio_w_err");
        self.mem_rbp(&[0x01], RAX, -32); // written += rax
        self.jmp_local("fio_w_loop");
        self.local("fio_w_ok");
        self.bytes(&[0x31, 0xFF]);
        self.bytes(&[0x31, 0xF6]);
        self.call_sym("ferra_enum_new");
        self.b(0xC9);
        self.ret();
        self.local("fio_w_err");
        self.lea_rip(RDI, ".Lferra_io_write_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI);
        self.mov_imm32_reg(RDI, 1);
        self.call_sym("ferra_enum_new");
        self.b(0xC9);
        self.ret();
    }

    /// v4.7: `ferra_io_close_fd(fd) -> Result<(),String>` box.
    /// Windows (v4.11): `CloseHandle` on the fd-as-handle;
    /// closing a standard fd (0/1/2) is `Ok` without closing
    /// the process's std handle (documented divergence: the
    /// handle stays usable, unlike Linux `close(1)`).
    fn emit_io_close_fd(&mut self) {
        self.sym("ferra_io_close_fd");
        if self.is_windows() {
            self.bytes(&[0x48, 0x63, 0xFF]); // movslq %edi, %rdi
            self.imm8_reg(7, RDI, 2); // cmp $2, %rdi
            self.jcc_local(CC_JBE, "fio_cw_ok"); // std fd: Ok
            self.call_sym("ferra_win_fd_handle"); // fd in %rdi
            self.rr(&[0x89], RAX, RCX); // hObject
            self.win_prologue(0);
            self.win_call("CloseHandle");
            self.rr(&[0x85], RAX, RAX); // BOOL
            self.jcc_local(CC_JE, "fio_cw_err");
            self.local("fio_cw_ok");
            self.bytes(&[0x31, 0xFF]); // tag 0 = Ok
            self.bytes(&[0x31, 0xF6]);
            self.call_sym("ferra_enum_new");
            self.ret();
            self.local("fio_cw_err");
            self.lea_rip(RDI, ".Lferra_io_close_err");
            self.call_sym("ferra_string_from");
            self.rr(&[0x89], RAX, RSI);
            self.mov_imm32_reg(RDI, 1);
            self.call_sym("ferra_enum_new");
            self.ret();
            return;
        }
        self.b(0x55);
        self.rr(&[0x89], RSP, RBP);
        self.imm8_reg(5, RSP, 16);
        self.bytes(&[0x48, 0x63, 0xFF]);
        if self.is_macos() {
            self.mac_call("close");
        } else {
            self.mov_imm32_reg(RAX, 3); // SYS_close
            self.syscall();
        }
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JNE, "fio_c_err");
        self.bytes(&[0x31, 0xFF]);
        self.bytes(&[0x31, 0xF6]);
        self.call_sym("ferra_enum_new");
        self.b(0xC9);
        self.ret();
        self.local("fio_c_err");
        self.lea_rip(RDI, ".Lferra_io_close_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI);
        self.mov_imm32_reg(RDI, 1);
        self.call_sym("ferra_enum_new");
        self.b(0xC9);
        self.ret();
    }

    /// v4.7 internal: `ferra_io_open(path, mode) -> fd or -1`
    /// (mode 0 read, 1 write/truncate, 2 append; 0644).
    /// Windows (v4.11): `CreateFileA` with
    /// FILE_SHARE_READ|WRITE; the return value is the HANDLE
    /// itself (see `emit_win_fd_handle` for the fd model).
    fn emit_io_open(&mut self) {
        self.sym("ferra_io_open");
        if self.is_windows() {
            self.b(0x55);
            self.rr(&[0x89], RSP, RBP);
            self.imm8_reg(5, RSP, 48);
            self.mem_rbp(&[0x89], RSI, -8); // mode
            self.call_sym("ferra_path_to_cstr"); // path in rdi
            self.mem_rbp(&[0x89], RAX, -16); // pathbuf
            self.mem_rbp(&[0x8B], RAX, -8); // mode
            self.imm8_reg(7, RAX, 1);
            self.jcc_local(CC_JE, "fio_ow_write");
            self.imm8_reg(7, RAX, 2);
            self.jcc_local(CC_JE, "fio_ow_append");
            self.mem_rbp(&[0x8B], RCX, -16); // lpFileName
            self.mov_imm32_reg_zext(RDX, 0x8000_0000); // GENERIC_READ
            self.win_create_file(3, 3); // OPEN_EXISTING, share RW
            self.jmp_local("fio_ow_done");
            self.local("fio_ow_write");
            self.mem_rbp(&[0x8B], RCX, -16);
            self.mov_imm32_reg(RDX, 0x4000_0000); // GENERIC_WRITE
            self.win_create_file(2, 3); // CREATE_ALWAYS, share RW
            self.jmp_local("fio_ow_done");
            self.local("fio_ow_append");
            self.mem_rbp(&[0x8B], RCX, -16);
            self.mov_imm32_reg(RDX, 0x0000_0004); // FILE_APPEND_DATA
            self.win_create_file(4, 3); // OPEN_ALWAYS, share RW
            self.local("fio_ow_done");
            self.mem_rbp(&[0x89], RAX, -24); // handle / -1
            self.mem_rbp(&[0x8B], RDI, -16);
            self.call_sym("ferra_free");
            self.mem_rbp(&[0x8B], RAX, -24);
            self.b(0xC9); // leave
            self.ret();
            return;
        }
        self.b(0x55);
        self.rr(&[0x89], RSP, RBP);
        self.imm8_reg(5, RSP, 48);
        self.mem_rbp(&[0x89], RSI, -8); // mode
        self.call_sym("ferra_path_to_cstr"); // path in rdi
        self.mem_rbp(&[0x89], RAX, -16); // pathbuf
        self.mem_rbp(&[0x8B], RAX, -8);
        self.imm8_reg(7, RAX, 1);
        self.jcc_local(CC_JE, "fio_o_write");
        self.imm8_reg(7, RAX, 2);
        self.jcc_local(CC_JE, "fio_o_append");
        self.bytes(&[0x31, 0xF6]); // O_RDONLY
        self.jmp_local("fio_o_do");
        self.local("fio_o_write");
        self.mov_imm32_reg(RSI, if self.is_macos() { 0x601 } else { 577 });
        self.jmp_local("fio_o_do");
        self.local("fio_o_append");
        self.mov_imm32_reg(RSI, if self.is_macos() { 0x209 } else { 1089 });
        self.local("fio_o_do");
        self.mem_rbp(&[0x8B], RDI, -16);
        self.mov_imm32_reg(RDX, 420);
        if self.is_macos() {
            self.mac_call("open");
        } else {
            self.mov_imm32_reg(RAX, 2); // SYS_open
            self.syscall();
        }
        self.mem_rbp(&[0x89], RAX, -24); // fd / error
        self.mem_rbp(&[0x8B], RDI, -16);
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RAX, -24);
        self.b(0xC9);
        self.ret();
    }

    /// v4.7: `ferra_process_spawn(path, arg, pipe) -> i64`:
    /// packed `(pid << 32) | (read_fd & 0xffffffff)`, read_fd
    /// -1 when `pipe == 0`; -1 on failure. Linux only (stub
    /// elsewhere; gated in main.rs). Child stdout goes to the
    /// pipe when requested; exec failure exits 127.
    fn emit_process_spawn(&mut self) {
        self.sym("ferra_process_spawn");
        if self.is_windows() || self.is_macos() {
            self.bytes(&[0x48, 0xC7, 0xC0, 0xFF, 0xFF, 0xFF, 0xFF]);
            self.ret();
            return;
        }
        self.b(0x55);
        self.rr(&[0x89], RSP, RBP);
        self.imm8_reg(5, RSP, 128);
        self.mem_rbp(&[0x89], RSI, -64); // arg src
        self.mem_rbp(&[0x89], RDX, -24); // pipe flag
        self.call_sym("ferra_path_to_cstr");
        self.mem_rbp(&[0x89], RAX, -8); // pathbuf
        self.mem_rbp(&[0x8B], RDI, -64);
        self.call_sym("ferra_path_to_cstr");
        self.mem_rbp(&[0x89], RAX, -16); // argbuf
        self.mem_rbp(&[0xC7], 0, -32);
        self.u32(0xFFFFFFFF); // read fd = -1
        self.mem_rbp(&[0xC7], 0, -40);
        self.u32(0xFFFFFFFF); // write fd = -1
        self.mem_rbp(&[0x8B], RAX, -24);
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JE, "fps_fork");
        self.mem_rbp(&[0x8D], RDI, -104); // pipe fds
        self.mov_imm32_reg(RAX, 22); // SYS_pipe
        self.syscall();
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JS, "fps_fail");
        self.bytes(&[0x8B, 0x45, 0x98]); // mov -104(%rbp), %eax
        self.bytes(&[0x48, 0x63, 0xC0]); // movslq %eax, %rax
        self.mem_rbp(&[0x89], RAX, -32);
        self.bytes(&[0x8B, 0x45, 0x9C]); // mov -100(%rbp), %eax
        self.bytes(&[0x48, 0x63, 0xC0]);
        self.mem_rbp(&[0x89], RAX, -40);
        self.local("fps_fork");
        self.mov_imm32_reg(RAX, 57); // SYS_fork
        self.syscall();
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JS, "fps_fail_close");
        self.jcc_local(CC_JE, "fps_child");
        self.mem_rbp(&[0x89], RAX, -48); // pid
        self.mem_rbp(&[0x8B], RAX, -24);
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JE, "fps_pack");
        self.mem_rbp(&[0x8B], RDI, -40); // close write end
        self.mov_imm32_reg(RAX, 3);
        self.syscall();
        self.local("fps_pack");
        self.mem_rbp(&[0x8B], RAX, -48); // pid
        self.shift_imm8(4, RAX, 32); // shl $32
        self.mem_rbp(&[0x8B], RCX, -32); // read fd
        self.bytes(&[0x89, 0xC9]); // mov %ecx, %ecx (zero-extend)
        self.rr(&[0x09], RCX, RAX); // or %rcx, %rax
        self.jmp_local("fps_done");
        self.local("fps_fail_close");
        self.mem_rbp(&[0x8B], RAX, -24);
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JE, "fps_fail");
        self.mem_rbp(&[0x8B], RDI, -32);
        self.mov_imm32_reg(RAX, 3);
        self.syscall();
        self.mem_rbp(&[0x8B], RDI, -40);
        self.mov_imm32_reg(RAX, 3);
        self.syscall();
        self.local("fps_fail");
        self.bytes(&[0x48, 0xC7, 0xC0, 0xFF, 0xFF, 0xFF, 0xFF]);
        self.local("fps_done");
        self.mem_rbp(&[0x89], RAX, -56); // result
        self.mem_rbp(&[0x8B], RDI, -8);
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RDI, -16);
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RAX, -56);
        self.b(0xC9);
        self.ret();
        self.local("fps_child");
        self.mem_rbp(&[0x8B], RAX, -24);
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JE, "fps_exec");
        self.mem_rbp(&[0x8B], RDI, -40);
        self.mov_imm32_reg(RSI, 1);
        self.mov_imm32_reg(RAX, 33); // dup2(write, 1)
        self.syscall();
        self.mem_rbp(&[0x8B], RDI, -32);
        self.mov_imm32_reg(RAX, 3);
        self.syscall();
        self.mem_rbp(&[0x8B], RAX, -40);
        self.imm8_reg(7, RAX, 2);
        self.jcc_local(CC_JBE, "fps_exec");
        self.rr(&[0x89], RAX, RDI);
        self.mov_imm32_reg(RAX, 3);
        self.syscall();
        self.local("fps_exec");
        self.mem_rbp(&[0x8B], RAX, -8);
        self.mem_rbp(&[0x89], RAX, -88); // argv[0]
        self.mem_rbp(&[0x8B], RAX, -16);
        self.mem_rbp(&[0x89], RAX, -80); // argv[1]
        self.mem_rbp(&[0xC7], 0, -72);
        self.u32(0); // argv[2] = NULL
        self.mem_rbp(&[0x8B], RDI, -8);
        self.mem_rbp(&[0x8D], RSI, -88);
        self.load_rip(RAX, "ferra_argc");
        self.shift_imm8(4, RAX, 3);
        self.load_rip(RDX, "ferra_argv");
        self.rr(&[0x01], RAX, RDX);
        self.imm8_reg(0, RDX, 8);
        self.mov_imm32_reg(RAX, 59); // execve
        self.syscall();
        self.mov_imm32_reg(RDI, 127);
        self.mov_imm32_reg(RAX, 231);
        self.syscall();
    }

    /// v4.7: `ferra_process_wait(pid) -> exit code / 128+signal
    /// / -1`. Linux only.
    fn emit_process_wait(&mut self) {
        self.sym("ferra_process_wait");
        if self.is_windows() || self.is_macos() {
            self.bytes(&[0x48, 0xC7, 0xC0, 0xFF, 0xFF, 0xFF, 0xFF]);
            self.ret();
            return;
        }
        self.b(0x55);
        self.rr(&[0x89], RSP, RBP);
        self.imm8_reg(5, RSP, 32);
        self.mem_rbp(&[0x89], RDI, -8); // pid
        self.local("fpw_loop");
        self.mem_rbp(&[0x8B], RDI, -8);
        self.mem_rbp(&[0x8D], RSI, -16); // &status
        self.mov_imm32_reg(RDX, 0);
        self.mov_imm32_reg(R10, 0);
        self.mov_imm32_reg(RAX, 61); // wait4
        self.syscall();
        self.imm8_reg(7, RAX, 0xFC);
        self.jcc_local(CC_JE, "fpw_loop");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JS, "fpw_fail");
        self.mem_rbp(&[0x8B], RAX, -16); // status
        self.rr(&[0x89], RAX, RCX);
        self.bytes(&[0x48, 0x81, 0xE1, 0x7F, 0x00, 0x00, 0x00]);
        self.jcc_local(CC_JNE, "fpw_signal");
        self.shift_imm8(5, RAX, 8);
        self.bytes(&[0x25, 0xFF, 0x00, 0x00, 0x00]);
        self.b(0xC9);
        self.ret();
        self.local("fpw_signal");
        self.rr(&[0x89], RCX, RAX);
        self.imm8_reg(0, RAX, 0x7F);
        self.reg_op(&[0xFF], 0, RAX);
        self.b(0xC9);
        self.ret();
        self.local("fpw_fail");
        self.bytes(&[0x48, 0xC7, 0xC0, 0xFF, 0xFF, 0xFF, 0xFF]);
        self.b(0xC9);
        self.ret();
    }

    /// v4.7: `ferra_process_id() -> pid`. Linux only.
    fn emit_process_id(&mut self) {
        self.sym("ferra_process_id");
        if self.is_windows() || self.is_macos() {
            self.bytes(&[0x48, 0xC7, 0xC0, 0xFF, 0xFF, 0xFF, 0xFF]);
            self.ret();
            return;
        }
        self.mov_imm32_reg(RAX, 39); // getpid
        self.syscall();
        self.ret();
    }

    /// v4.7: `ferra_process_exit(code)` — never returns.
    /// Linux only (stub returns; gated in main.rs).
    fn emit_process_exit(&mut self) {
        self.sym("ferra_process_exit");
        if self.is_windows() || self.is_macos() {
            self.ret();
            return;
        }
        self.bytes(&[0x48, 0x63, 0xFF]); // movslq %edi, %rdi
        self.mov_imm32_reg(RAX, 231); // exit_group
        self.syscall();
        self.ret();
    }

    /// v4.5 (docs/design/V4.5.md §7):
    /// `ferra_process_run_capture(path in %rdi, arg in %rsi,
    /// capture in %rdx) -> %rax`: fork+exec `path` with argv
    /// `[path, arg]` and the inherited environment, stdout and
    /// stderr merged into the capture file (created/truncated,
    /// 0644); wait and return the exit code, `128 + signal`,
    /// or -1 when the capture file cannot be opened or the
    /// fork/wait fails. Exec failure in the child exits 127.
    /// Linux x86-64 only — other targets get a `-1` stub.
    /// `build_program` rejects the builtin on Windows/macOS;
    /// on FerOS (Stage 3) it is allowed through to this stub
    /// so the compiler itself builds there (`ferra test`
    /// cannot execute test binaries on FerOS yet).
    /// Frame slots: -8 pathbuf, -16 argbuf, -24 capbuf, -32 fd,
    /// -40 pid, -48 status, -56 result, -64 arg src, -72 cap
    /// src, argv at -96/-88/-80.
    fn emit_process_run_capture(&mut self) {
        self.sym("ferra_process_run_capture");
        if self.is_windows() || self.is_macos() || self.is_feros() {
            self.bytes(&[0x48, 0xC7, 0xC0, 0xFF, 0xFF, 0xFF, 0xFF]); // mov $-1, %rax
            self.ret();
            return;
        }
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP);
        self.imm8_reg(5, RSP, 96); // sub $96, %rsp
        self.mem_rbp(&[0x89], RSI, -64); // arg src
        self.mem_rbp(&[0x89], RDX, -72); // capture src
        self.call_sym("ferra_path_to_cstr"); // path (already in %rdi)
        self.mem_rbp(&[0x89], RAX, -8); // pathbuf
        self.mem_rbp(&[0x8B], RDI, -64);
        self.call_sym("ferra_path_to_cstr");
        self.mem_rbp(&[0x89], RAX, -16); // argbuf
        self.mem_rbp(&[0x8B], RDI, -72);
        self.call_sym("ferra_path_to_cstr");
        self.mem_rbp(&[0x89], RAX, -24); // capbuf
        // open(capbuf, O_WRONLY|O_CREAT|O_TRUNC=577, 0644)
        self.mem_rbp(&[0x8B], RDI, -24);
        self.mov_imm32_reg(RSI, 577);
        self.mov_imm32_reg(RDX, 420);
        self.mov_imm32_reg(RAX, 2); // SYS_open
        self.syscall();
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JS, "fprc_fail");
        self.mem_rbp(&[0x89], RAX, -32); // fd
        self.mov_imm32_reg(RAX, 57); // SYS_fork
        self.syscall();
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JS, "fprc_fail_close");
        self.jcc_local(CC_JE, "fprc_child");
        // Parent: save pid, close the capture fd, wait.
        self.mem_rbp(&[0x89], RAX, -40); // pid
        self.mem_rbp(&[0x8B], RDI, -32);
        self.mov_imm32_reg(RAX, 3); // SYS_close
        self.syscall();
        self.local("fprc_wait");
        self.mem_rbp(&[0x8B], RDI, -40); // pid
        self.mem_rbp(&[0x8D], RSI, -48); // &status
        self.mov_imm32_reg(RDX, 0); // options
        self.mov_imm32_reg(R10, 0); // rusage = NULL
        self.mov_imm32_reg(RAX, 61); // SYS_wait4
        self.syscall();
        self.imm8_reg(7, RAX, 0xFC); // cmp $-4, %rax (EINTR)
        self.jcc_local(CC_JE, "fprc_wait");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JS, "fprc_fail");
        // Decode status: signalled -> 128+signal, else exit code.
        self.mem_rbp(&[0x8B], RAX, -48); // status
        self.rr(&[0x89], RAX, RCX);
        self.bytes(&[0x48, 0x81, 0xE1, 0x7F, 0x00, 0x00, 0x00]); // and $0x7f, %rcx
        self.jcc_local(CC_JNE, "fprc_signal");
        self.shift_imm8(5, RAX, 8); // shr $8, %rax
        self.bytes(&[0x25, 0xFF, 0x00, 0x00, 0x00]); // and $0xff, %eax
        self.jmp_local("fprc_done");
        self.local("fprc_signal");
        self.rr(&[0x89], RCX, RAX);
        self.imm8_reg(0, RAX, 0x7F); // add $127, %rax (imm8 max)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax -> 128 + signal
        self.jmp_local("fprc_done");
        self.local("fprc_fail_close");
        self.mem_rbp(&[0x8B], RDI, -32);
        self.mov_imm32_reg(RAX, 3); // SYS_close
        self.syscall();
        self.local("fprc_fail");
        self.bytes(&[0x48, 0xC7, 0xC0, 0xFF, 0xFF, 0xFF, 0xFF]); // mov $-1, %rax
        self.local("fprc_done");
        self.mem_rbp(&[0x89], RAX, -56); // result
        self.mem_rbp(&[0x8B], RDI, -8);
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RDI, -16);
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RDI, -24);
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RAX, -56); // result
        self.b(0xC9); // leave
        self.ret();
        // Child: dup2(fd, 1), dup2(fd, 2), execve.
        self.local("fprc_child");
        self.mem_rbp(&[0x8B], RDI, -32);
        self.mov_imm32_reg(RSI, 1);
        self.mov_imm32_reg(RAX, 33); // SYS_dup2
        self.syscall();
        self.mem_rbp(&[0x8B], RDI, -32);
        self.mov_imm32_reg(RSI, 2);
        self.mov_imm32_reg(RAX, 33); // SYS_dup2
        self.syscall();
        self.mem_rbp(&[0x8B], RAX, -32); // fd
        self.imm8_reg(7, RAX, 2); // cmp $2, %rax
        self.jcc_local(CC_JBE, "fprc_exec");
        self.rr(&[0x89], RAX, RDI);
        self.mov_imm32_reg(RAX, 3); // SYS_close
        self.syscall();
        self.local("fprc_exec");
        self.mem_rbp(&[0x8B], RAX, -8); // pathbuf
        self.mem_rbp(&[0x89], RAX, -96); // argv[0]
        self.mem_rbp(&[0x8B], RAX, -16); // argbuf
        self.mem_rbp(&[0x89], RAX, -88); // argv[1]
        self.mem_rbp(&[0xC7], 0, -80);
        self.u32(0); // argv[2] = NULL
        self.mem_rbp(&[0x8B], RDI, -8); // path
        self.mem_rbp(&[0x8D], RSI, -96); // argv
        // envp = argv + (argc + 1) * 8, from the saved globals.
        self.load_rip(RAX, "ferra_argc");
        self.shift_imm8(4, RAX, 3); // shl $3, %rax
        self.load_rip(RDX, "ferra_argv");
        self.rr(&[0x01], RAX, RDX); // add %rax, %rdx
        self.imm8_reg(0, RDX, 8); // add $8, %rdx
        self.mov_imm32_reg(RAX, 59); // SYS_execve
        self.syscall();
        // Exec failed: exit 127.
        self.mov_imm32_reg(RDI, 127);
        self.mov_imm32_reg(RAX, 231); // SYS_exit_group
        self.syscall();
    }

    /// `ferra_args() -> %rax`: build a `Vec<String>` from the
    /// argc/argv saved by `_start` (Phase 7). The loop state lives
    /// in callee-saved registers (vec in %rbx, argc in %r12, argv
    /// in %r13, counter in %r14) because the helpers clobber the
    /// caller-saved ones.
    fn emit_args(&mut self) {
        self.sym("ferra_args");
        self.push_reg(RBX);
        self.push_reg(R12);
        self.push_reg(R13);
        self.push_reg(R14);
        self.call_sym("ferra_vec_new");
        self.rr(&[0x89], RAX, RBX); // mov %rax, %rbx (vec)
        self.load_rip(R12, "ferra_argc");
        self.load_rip(R13, "ferra_argv");
        self.mov_imm32_reg(R14, 0); // i = 0
        self.local("fa_loop");
        self.rr(&[0x39], R12, R14); // cmp %r12, %r14
        self.jcc_local(CC_JAE, "fa_done");
        // argv[i]: rax = i * 8 + argv; rdi = [rax].
        self.rr(&[0x89], R14, RAX); // mov %r14, %rax
        self.shift_imm8(4, RAX, 3); // shl $3, %rax
        self.rr(&[0x01], R13, RAX); // add %r13, %rax
        self.mem_base(&[0x8B], RDI, RAX, 0); // mov (%rax), %rdi
        self.call_sym("ferra_string_from_cstr");
        self.rr(&[0x89], RAX, RSI); // elem = String
        self.rr(&[0x89], RBX, RDI); // vec
        self.call_sym("ferra_vec_push");
        self.rr(&[0x89], RAX, RBX); // vec (may have moved)
        self.reg_op(&[0xFF], 0, R14); // inc %r14
        self.jmp_local("fa_loop");
        self.local("fa_done");
        self.rr(&[0x89], RBX, RAX);
        self.pop_reg(R14);
        self.pop_reg(R13);
        self.pop_reg(R12);
        self.pop_reg(RBX);
        self.ret();
    }

    /// `ferra_read_to_string(path: &str in %rdi) -> %rax`: read a
    /// whole file into a `Result<String, String>` box — `Ok` (tag
    /// 0) with the contents, `Err` (tag 1) with "cannot open file"
    /// / "cannot read file" (Phase 7). Frame-based helper; slots
    /// (from %rbp): -8 fd, -16 buf, -24 cap, -32 len, -40 path_len,
    /// -48 pathbuf, -56 path. The path is copied to a
    /// NUL-terminated buffer first; the file buffer has an 8-byte
    /// length-prefix room at its front and grows by doubling from a
    /// 4096-byte capacity.
    fn emit_read_to_string(&mut self) {
        if self.is_windows() {
            return self.emit_read_to_string_windows();
        }
        self.sym("ferra_read_to_string");
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 64); // sub $64, %rsp
        self.mem_rbp(&[0x89], RDI, -56); // mov %rdi, -56(%rbp) (path)
        self.mem_base(&[0x8B], RAX, RDI, -8); // mov -8(%rdi), %rax (len)
        self.mem_rbp(&[0x89], RAX, -40); // mov %rax, -40(%rbp) (path_len)
        self.mem_base(&[0x8D], RDI, RAX, 1); // lea 1(%rax), %rdi (len+1)
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -48); // pathbuf
        self.mem_rbp(&[0x8B], RSI, -56); // src = path
        self.rr(&[0x89], RAX, RDI); // dst = pathbuf
        self.mem_rbp(&[0x8B], RCX, -40); // len
        self.bytes(&[0xF3, 0xA4]); // rep movsb
        self.bytes(&[0xC6, 0x07, 0x00]); // movb $0, (%rdi) (NUL)
        self.mem_rbp(&[0x8B], RDI, -48); // open(pathbuf, O_RDONLY)
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        if self.is_macos() {
            self.mac_call("open");
            self.imm8_reg(7, RAX, 0xFF); // cmp $-1, %rax
            self.jcc_local(CC_JE, "frs_open_err");
        } else {
            self.mov_imm32_reg(RAX, 2); // SYS_open
            self.syscall();
            self.rr(&[0x85], RAX, RAX);
            self.jcc_local(CC_JS, "frs_open_err");
        }
        self.mem_rbp(&[0x89], RAX, -8); // fd
        self.mov_imm32_reg(RDI, 4104); // alloc(4096 + 8)
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -16); // buf
        self.mem_rbp(&[0xC7], 0, -24);
        self.u32(4096); // movq $4096, -24(%rbp) (cap)
        self.mem_rbp(&[0xC7], 0, -32);
        self.u32(0); // movq $0, -32(%rbp) (len)
        self.local("frs_loop");
        self.mem_rbp(&[0x8B], RAX, -32); // len
        self.mem_rbp(&[0x3B], RAX, -24); // cmp -24(%rbp), %rax
        self.jcc_local(CC_JNE, "frs_read");
        self.mem_rbp(&[0x8B], RDI, -16); // buf
        self.mem_rbp(&[0x8B], RAX, -24); // cap
        self.rr(&[0x01], RAX, RAX); // add %rax, %rax (cap *= 2)
        self.mem_rbp(&[0x89], RAX, -24); // cap = cap*2
        self.mem_base(&[0x8D], RSI, RAX, 8); // lea 8(%rax), %rsi (size)
        self.call_sym("ferra_realloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -16); // buf
        self.local("frs_read");
        self.mem_rbp(&[0x8B], RDI, -8); // fd
        self.mem_rbp(&[0x8B], RSI, -16); // buf
        self.imm8_reg(0, RSI, 8); // add $8, %rsi
        self.mem_rbp(&[0x03], RSI, -32); // add -32(%rbp), %rsi (buf+8+len)
        self.mem_rbp(&[0x8B], RDX, -24); // cap
        self.mem_rbp(&[0x2B], RDX, -32); // sub -32(%rbp), %rdx (cap-len)
        if self.is_macos() {
            self.mac_call("read");
        } else {
            self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (SYS_read = 0)
            self.syscall();
        }
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JE, "frs_done"); // EOF
        self.jcc_local(CC_JS, "frs_read_err");
        self.mem_rbp(&[0x01], RAX, -32); // add %rax, -32(%rbp) (len += n)
        self.jmp_local("frs_loop");
        self.local("frs_done");
        self.mem_rbp(&[0x8B], RDI, -8); // close(fd)
        if self.is_macos() {
            self.mac_call("close");
        } else {
            self.mov_imm32_reg(RAX, 3); // SYS_close
            self.syscall();
        }
        self.mem_rbp(&[0x8B], RDI, -48); // free(pathbuf)
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RAX, -16); // buf
        self.mem_rbp(&[0x8B], RCX, -32); // len
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) ([buf] = len)
        self.mem_base(&[0x8D], RSI, RAX, 8); // lea 8(%rax), %rsi (payload)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("frs_open_err");
        self.mem_rbp(&[0x8B], RDI, -48); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_open_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("frs_read_err");
        self.mem_rbp(&[0x8B], RDI, -8); // close(fd)
        if self.is_macos() {
            self.mac_call("close");
        } else {
            self.mov_imm32_reg(RAX, 3); // SYS_close
            self.syscall();
        }
        self.mem_rbp(&[0x8B], RDI, -16); // free(buf)
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RDI, -48); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_read_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
    }

    /// v4.2: `ferra_read_bytes(path in %rdi) ->
    /// Result<Vec<u8>, String>` — binary-safe
    /// `std::fs::read_bytes`: a wrapper around
    /// `ferra_read_to_string` that repacks the String's bytes
    /// into a `Vec<u8>` (one 8-byte slot per byte) and drops
    /// the String. An Err from `read_to_string` is returned
    /// unchanged (same `"cannot open file"` / `"cannot read
    /// file"` messages), so the per-target file IO stays in
    /// one place. Frame (32 bytes): -8 str, -16 vec, -24 len.
    fn emit_read_bytes(&mut self) {
        self.sym("ferra_read_bytes");
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 32); // sub $32, %rsp
        self.call_sym("ferra_read_to_string");
        // %rax = Result box: [tag][payload].
        self.mem_base(&[0x8B], RCX, RAX, 0); // mov (%rax), %rcx (tag)
        self.rr(&[0x85], RCX, RCX); // test %rcx, %rcx
        self.jcc_local(CC_JNE, "frb_err"); // tag 1 = Err: return unchanged
        self.mem_base(&[0x8B], RAX, RAX, 8); // mov 8(%rax), %rax (String)
        self.mem_rbp(&[0x89], RAX, -8); // mov %rax, -8(%rbp) (str)
        // len = str[-8].
        self.mem_base(&[0x8B], RCX, RAX, -8); // mov -8(%rax), %rcx (len)
        self.mem_rbp(&[0x89], RCX, -24); // mov %rcx, -24(%rbp) (len)
        // vec = ferra_alloc(16 + len * 8); len at +0, cap at +8.
        self.rr(&[0x89], RCX, RAX); // mov %rcx, %rax (len)
        self.shift_imm8(4, RAX, 3); // shl $3, %rax (len * 8)
        self.imm8_reg(0, RAX, 16); // add $16, %rax
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (size)
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -16); // mov %rax, -16(%rbp) (vec)
        self.mem_rbp(&[0x8B], RCX, -24); // mov -24(%rbp), %rcx (len)
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) (len)
        self.mem_base(&[0x89], RCX, RAX, 8); // mov %rcx, 8(%rax) (cap)
        // Copy bytes forward: slot[i] = str[i] (movzbq, index %rax).
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (i = 0)
        self.local("frb_copy");
        self.mem_rbp(&[0x3B], RAX, -24); // cmp -24(%rbp), %rax (len vs i)
        self.jcc_local(CC_JAE, "frb_copy_done");
        self.mem_rbp(&[0x8B], RSI, -8); // mov -8(%rbp), %rsi (str)
        self.movzbq_indexed(R8, RSI); // movzbq (%rsi,%rax), %r8 (byte i)
        self.mem_rbp(&[0x8B], RSI, -16); // mov -16(%rbp), %rsi (vec)
        self.rr(&[0x89], RAX, RCX); // mov %rax, %rcx (i)
        self.shift_imm8(4, RCX, 3); // shl $3, %rcx (i * 8)
        self.rr(&[0x01], RSI, RCX); // add %rsi, %rcx (slot addr)
        self.imm8_reg(0, RCX, 16); // add $16, %rcx (data)
        self.mem_base(&[0x89], R8, RCX, 0); // mov %r8, (%rcx) (slot i)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (i++)
        self.jmp_local("frb_copy");
        self.local("frb_copy_done");
        // Drop the String, return Ok(vec).
        self.mem_rbp(&[0x8B], RDI, -8); // mov -8(%rbp), %rdi (str)
        self.call_sym("ferra_drop_string");
        self.mem_rbp(&[0x8B], RSI, -16); // mov -16(%rbp), %rsi (vec)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("frb_err");
        // %rax still holds the Err box from read_to_string.
        self.b(0xC9); // leave
        self.ret();
    }

    /// v4.2: `ferra_read_up_to(path in %rdi, n in %rsi) ->
    /// Result<Vec<u8>, String>` — `std::fs::read_up_to`:
    /// read at most `n` bytes of the file into a `Vec<u8>`
    /// (binary-safe), stopping at EOF or after `n` bytes, so
    /// it can read a prefix of an unbounded file such as
    /// `/dev/urandom` (unlike `read_bytes`, which reads to
    /// EOF). Errors are the same as `read_to_string`
    /// (`"cannot open file"` / `"cannot read file"`). `n <= 0`
    /// returns an empty `Vec`. Frame (64 bytes): -8 fd,
    /// -16 pathbuf, -24 buf, -32 len, -40 n, -48 vec,
    /// -56 path.
    fn emit_read_up_to(&mut self) {
        self.sym("ferra_read_up_to");
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 64); // sub $64, %rsp
        self.mem_rbp(&[0x89], RSI, -40); // mov %rsi, -40(%rbp) (n)
        self.mem_rbp(&[0x89], RDI, -56); // mov %rdi, -56(%rbp) (path)
        // n <= 0: return Ok(empty vec) without opening.
        self.mem_rbp(&[0x8B], RAX, -40); // mov -40(%rbp), %rax (n)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JLE, "fru_empty");
        // Copy the path to a NUL-terminated buffer (as in
        // `ferra_read_to_string`).
        self.mem_rbp(&[0x8B], RDI, -56); // path
        self.mem_base(&[0x8B], RAX, RDI, -8); // mov -8(%rdi), %rax (len)
        self.mem_base(&[0x8D], RDI, RAX, 1); // lea 1(%rax), %rdi (len+1)
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -16); // pathbuf
        self.mem_rbp(&[0x8B], RSI, -56); // src = path
        self.mem_rbp(&[0x8B], RDI, -56); // path
        self.mem_base(&[0x8B], RCX, RDI, -8); // mov -8(%rdi), %rcx (len)
        self.mem_rbp(&[0x8B], RDI, -16); // dst = pathbuf
        self.bytes(&[0xF3, 0xA4]); // rep movsb
        self.bytes(&[0xC6, 0x07, 0x00]); // movb $0, (%rdi) (NUL)
        if self.is_windows() {
            // ponytail: Windows has no /dev/urandom; exactly that path
            // fills the buffer from ProcessPrng (the CSPRNG Rust's std uses).
            self.mem_rbp(&[0x8B], RDI, -56); // path
            self.mem_base(&[0x8B], RAX, RDI, -8); // len
            self.imm8_reg(7, RAX, 12); // cmp $12, %rax
            self.jcc_local(CC_JNE, "fru_win_open");
            self.mem_rbp(&[0x8B], RDI, -16); // pathbuf (NUL at +12)
            self.mov_imm64_reg(RAX, u64::from_le_bytes(*b"/dev/ura"));
            self.mem_base(&[0x39], RAX, RDI, 0); // cmp %rax, (%rdi)
            self.jcc_local(CC_JNE, "fru_win_open");
            self.mov_imm64_reg(RAX, u64::from_le_bytes(*b"urandom\0"));
            self.mem_base(&[0x39], RAX, RDI, 5); // cmp %rax, 5(%rdi)
            self.jcc_local(CC_JNE, "fru_win_open");
            self.mem_rbp(&[0x8B], RDI, -40); // buf = ferra_alloc(n)
            self.call_sym("ferra_alloc");
            self.rr(&[0x85], RAX, RAX);
            self.jcc_code(CC_JE, "ferra_panic_oom");
            self.mem_rbp(&[0x89], RAX, -24); // buf
            self.rr(&[0x89], RAX, RCX); // pbData
            self.mem_rbp(&[0x8B], RDX, -40); // cbData = n
            self.win_prologue(0);
            self.win_call("ProcessPrng"); // documented to always succeed
            self.mem_rbp(&[0x8B], RAX, -40);
            self.mem_rbp(&[0x89], RAX, -32); // len = n
            self.jmp_local("fru_build");
            self.local("fru_win_open");
        }
        self.mem_rbp(&[0x8B], RDI, -16); // open(pathbuf, O_RDONLY)
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        if self.is_windows() {
            self.rr(&[0x89], RDI, RCX); // lpFileName
            self.mov_imm32_reg_zext(RDX, 0x8000_0000); // GENERIC_READ
            self.win_create_file(3, 0); // OPEN_EXISTING
            self.win_check_handle("fru_open_err");
        } else if self.is_macos() {
            self.mac_call("open");
            self.imm8_reg(7, RAX, 0xFF); // cmp $-1, %rax
            self.jcc_local(CC_JE, "fru_open_err");
        } else {
            self.mov_imm32_reg(RAX, 2); // SYS_open
            self.syscall();
            self.rr(&[0x85], RAX, RAX);
            self.jcc_local(CC_JS, "fru_open_err");
        }
        self.mem_rbp(&[0x89], RAX, -8); // fd
        // buf = ferra_alloc(n) (temp byte buffer).
        self.mem_rbp(&[0x8B], RDI, -40); // n
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -24); // buf
        self.mem_rbp(&[0xC7], 0, -32);
        self.u32(0); // movq $0, -32(%rbp) (len = 0)
        self.local("fru_loop");
        self.mem_rbp(&[0x8B], RAX, -32); // len
        self.mem_rbp(&[0x3B], RAX, -40); // cmp -40(%rbp), %rax (n vs len)
        self.jcc_local(CC_JAE, "fru_done"); // len >= n: done
        self.mem_rbp(&[0x8B], RDI, -8); // fd
        self.mem_rbp(&[0x8B], RSI, -24); // buf
        self.mem_rbp(&[0x03], RSI, -32); // add -32(%rbp), %rsi (buf+len)
        self.mem_rbp(&[0x8B], RDX, -40); // n
        self.mem_rbp(&[0x2B], RDX, -32); // sub -32(%rbp), %rdx (n-len)
        if self.is_windows() {
            self.call_sym("ferra_win_read"); // -1 on failure, 0 at EOF
            self.rr(&[0x85], RAX, RAX);
            self.jcc_local(CC_JS, "fru_read_err");
        } else if self.is_macos() {
            self.mac_call("read");
            self.imm8_reg(7, RAX, 0xFF); // cmp $-1, %rax
            self.jcc_local(CC_JE, "fru_read_err");
        } else {
            self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (SYS_read = 0)
            self.syscall();
            self.rr(&[0x85], RAX, RAX);
            self.jcc_local(CC_JS, "fru_read_err");
        }
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "fru_done"); // EOF (0 bytes)
        self.mem_rbp(&[0x01], RAX, -32); // add %rax, -32(%rbp) (len += n)
        self.jmp_local("fru_loop");
        self.local("fru_done");
        self.mem_rbp(&[0x8B], RDI, -8); // close(fd)
        if self.is_windows() {
            self.win_close_handle();
        } else if self.is_macos() {
            self.mac_call("close");
        } else {
            self.mov_imm32_reg(RAX, 3); // SYS_close
            self.syscall();
        }
        if self.is_windows() {
            self.local("fru_build");
        }
        // vec = ferra_alloc(16 + len * 8); len at +0, cap at +8.
        self.mem_rbp(&[0x8B], RAX, -32); // len
        self.shift_imm8(4, RAX, 3); // shl $3, %rax (len * 8)
        self.imm8_reg(0, RAX, 16); // add $16, %rax
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (size)
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -48); // vec
        self.mem_rbp(&[0x8B], RCX, -32); // len
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) (len)
        self.mem_base(&[0x89], RCX, RAX, 8); // mov %rcx, 8(%rax) (cap)
        // Copy bytes forward: slot[i] = buf[i] (movzbq).
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (i = 0)
        self.local("fru_copy");
        self.mem_rbp(&[0x3B], RAX, -32); // cmp -32(%rbp), %rax (len vs i)
        self.jcc_local(CC_JAE, "fru_copy_done");
        self.mem_rbp(&[0x8B], RSI, -24); // buf
        self.movzbq_indexed(R8, RSI); // movzbq (%rsi,%rax), %r8 (byte i)
        self.mem_rbp(&[0x8B], RSI, -48); // vec
        self.rr(&[0x89], RAX, RCX); // mov %rax, %rcx (i)
        self.shift_imm8(4, RCX, 3); // shl $3, %rcx (i * 8)
        self.rr(&[0x01], RSI, RCX); // add %rsi, %rcx (slot addr)
        self.imm8_reg(0, RCX, 16); // add $16, %rcx (data)
        self.mem_base(&[0x89], R8, RCX, 0); // mov %r8, (%rcx) (slot i)
        self.reg_op(&[0xFF], 0, RAX); // inc %rax (i++)
        self.jmp_local("fru_copy");
        self.local("fru_copy_done");
        self.mem_rbp(&[0x8B], RDI, -24); // free(buf)
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RSI, -48); // vec
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("fru_empty");
        // n <= 0: Ok(empty vec) — allocate a 16-byte vec.
        self.mov_imm32_reg(RDI, 16);
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_base(&[0xC7], 0, RAX, 0);
        self.u32(0); // movq $0, (%rax) (len = 0)
        self.mem_base(&[0xC7], 0, RAX, 8);
        self.u32(0); // movq $0, 8(%rax) (cap = 0)
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (vec)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("fru_open_err");
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_open_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("fru_read_err");
        self.mem_rbp(&[0x8B], RDI, -8); // close(fd)
        if self.is_windows() {
            self.win_close_handle();
        } else if self.is_macos() {
            self.mac_call("close");
        } else {
            self.mov_imm32_reg(RAX, 3); // SYS_close
            self.syscall();
        }
        self.mem_rbp(&[0x8B], RDI, -24); // free(buf)
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_read_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
    }

    /// v4.2: `ferra_unix_now() -> i64` — `std::time::unix_now`:
    /// seconds since the Unix epoch. Linux: `clock_gettime`
    /// (syscall 228, CLOCK_REALTIME=0) with a 16-byte
    /// timespec in the frame; 0 on failure. macOS x86-64:
    /// `clock_gettime` via libSystem. Windows (v4.11):
    /// `GetSystemTimeAsFileTime` (100 ns ticks since 1601)
    /// minus the 116444736000000000-tick epoch offset, divided
    /// by 10^7. (macOS ARM64 has its own emitter;
    /// freestanding is a compile error.) Frame (32 bytes):
    /// the timespec / FILETIME lives at -16(%rbp).
    fn emit_unix_now(&mut self) {
        self.sym("ferra_unix_now");
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 32); // sub $32, %rsp
        if self.is_windows() {
            self.mem_rbp(&[0x8D], RCX, -16); // &FILETIME
            self.win_prologue(0);
            self.win_call("GetSystemTimeAsFileTime");
            self.mem_rbp(&[0x8B], RAX, -16); // ticks since 1601
            self.mov_imm64_reg(RCX, 116_444_736_000_000_000);
            self.rr(&[0x29], RCX, RAX); // sub %rcx, %rax (epoch ticks)
            self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
            self.mov_imm32_reg(RCX, 10_000_000); // ticks per second
            self.reg_op(&[0xF7], 6, RCX); // div %rcx (rax = sec)
            self.b(0xC9); // leave
            self.ret();
            return;
        }
        self.mem_rbp(&[0x8D], RSI, -16); // lea -16(%rbp), %rsi (timespec)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (CLOCK_REALTIME)
        if self.is_macos() {
            self.mac_call("clock_gettime");
        } else {
            self.mov_imm32_reg(RAX, 228); // clock_gettime
            self.syscall();
        }
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "un_zero");
        self.mem_rbp(&[0x8B], RAX, -16); // mov -16(%rbp), %rax (sec)
        self.b(0xC9); // leave
        self.ret();
        self.local("un_zero");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax
        self.b(0xC9); // leave
        self.ret();
    }

    /// v4.6: `ferra_clock_nanos(kind in %rdi) -> i64` — total
    /// nanoseconds from one `clock_gettime` read: kind 0 =
    /// wall clock (`CLOCK_REALTIME`), kind 1 = monotonic
    /// (`CLOCK_MONOTONIC` = 1 on Linux, 6 on Darwin). Returns
    /// `sec * 1000000000 + nsec`, or 0 on failure (the
    /// `ferra_unix_now` convention). Windows (v4.11): kind 0
    /// is `GetSystemTimeAsFileTime` epoch ticks x 100 (100 ns
    /// resolution); kind 1 is `QueryPerformanceCounter` /
    /// `QueryPerformanceFrequency` scaled to nanoseconds as
    /// `(counter/freq)*10^9 + (counter%freq)*10^9/freq`, so
    /// no intermediate overflows for any realistic frequency
    /// (the remainder product stays below freq*10^9).
    /// Frame (48 bytes): timespec / FILETIME / counter at
    /// -16(%rbp), frequency at -24, whole seconds at -32.
    fn emit_clock_nanos(&mut self) {
        self.sym("ferra_clock_nanos");
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        // Windows needs the extra frequency/seconds slots.
        self.imm8_reg(5, RSP, if self.is_windows() { 48 } else { 32 });
        if self.is_windows() {
            self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi (kind)
            self.jcc_local(CC_JNE, "clk_win_mono");
            self.mem_rbp(&[0x8D], RCX, -16); // &FILETIME
            self.win_prologue(0);
            self.win_call("GetSystemTimeAsFileTime");
            self.mem_rbp(&[0x8B], RAX, -16); // ticks since 1601
            self.mov_imm64_reg(RCX, 116_444_736_000_000_000);
            self.rr(&[0x29], RCX, RAX); // epoch ticks
            self.bytes(&[0x48, 0x69, 0xC0]); // imul $100, %rax, %rax
            self.u32(100); // 100 ns ticks -> nanoseconds
            self.b(0xC9); // leave
            self.ret();
            self.local("clk_win_mono");
            self.mem_rbp(&[0x8D], RCX, -24); // &frequency
            self.win_prologue(0);
            self.win_call("QueryPerformanceFrequency");
            self.rr(&[0x85], RAX, RAX); // BOOL
            self.jcc_local(CC_JE, "clk_win_zero");
            self.mem_rbp(&[0x8D], RCX, -16); // &counter
            self.win_prologue(0);
            self.win_call("QueryPerformanceCounter");
            self.rr(&[0x85], RAX, RAX); // BOOL
            self.jcc_local(CC_JE, "clk_win_zero");
            self.mem_rbp(&[0x8B], RAX, -16); // counter
            self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
            self.mem_rbp(&[0x8B], RCX, -24); // frequency
            self.reg_op(&[0xF7], 6, RCX); // div: rax=sec, rdx=rem
            self.mem_rbp(&[0x89], RAX, -32); // whole seconds
            self.rr(&[0x89], RDX, RAX); // mov %rdx, %rax (rem)
            self.bytes(&[0x48, 0x69, 0xC0]); // imul $1000000000
            self.u32(1_000_000_000);
            self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
            self.mem_rbp(&[0x8B], RCX, -24); // frequency
            self.reg_op(&[0xF7], 6, RCX); // div: rax = rem nanos
            self.mem_rbp(&[0x8B], RCX, -32); // whole seconds
            self.bytes(&[0x48, 0x69, 0xC9]); // imul $1000000000, %rcx
            self.u32(1_000_000_000);
            self.rr(&[0x01], RCX, RAX); // add %rcx, %rax
            self.b(0xC9); // leave
            self.ret();
            self.local("clk_win_zero");
            self.bytes(&[0x31, 0xC0]); // xor %eax, %eax
            self.b(0xC9); // leave
            self.ret();
            return;
        }
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi (kind)
        self.jcc_local(CC_JE, "clk_have_clock"); // kind 0: %edi = 0
        if self.is_macos() {
            self.mov_imm32_reg(RDI, 6); // Darwin CLOCK_MONOTONIC
        } else {
            self.mov_imm32_reg(RDI, 1); // Linux CLOCK_MONOTONIC
        }
        self.local("clk_have_clock");
        self.mem_rbp(&[0x8D], RSI, -16); // lea -16(%rbp), %rsi
        if self.is_macos() {
            self.mac_call("clock_gettime");
        } else {
            self.mov_imm32_reg(RAX, 228); // clock_gettime
            self.syscall();
        }
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNE, "clk_zero");
        self.mem_rbp(&[0x8B], RAX, -16); // sec
        self.bytes(&[0x48, 0x69, 0xC0]); // imul $1000000000, %rax, %rax
        self.u32(1_000_000_000);
        self.mem_rbp(&[0x03], RAX, -8); // add nsec
        self.b(0xC9); // leave
        self.ret();
        self.local("clk_zero");
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax
        self.b(0xC9); // leave
        self.ret();
    }

    /// v2.0 port (P0): `ferra_create_dir_all(path in %rdi) ->
    /// %rax`: mkdir -p — create the directory and every missing
    /// parent (mode 0o755, SYS_mkdir = 83), returning a
    /// `Result<(), String>` box. An already-existing directory
    /// (EEXIST, -17) is Ok. The loop scans the NUL-terminated
    /// path byte by byte, mkdir-ing each `/`-terminated prefix
    /// (skipping the leading `/`), then the full path. Frame
    /// slots (from %rbp): -8 pathbuf, -16 i. Windows/macOS:
    /// returns `Err` (no Win32 directory API is imported; the
    /// Ferra-written compiler has no Windows target — and on
    /// macOS the `mkdir`/`stat` libSystem calls are not in the
    /// v1 import list, see docs/design/WINDOWS-MACOS.md §4.5.1).
    fn emit_create_dir_all(&mut self) {
        self.sym("ferra_create_dir_all");
        if self.is_windows() || self.is_macos() {
            self.lea_rip(RDI, ".Lferra_mkdir_err");
            self.call_sym("ferra_string_from");
            self.rr(&[0x89], RAX, RSI); // Err payload
            self.mov_imm32_reg(RDI, 1); // tag 1 = Err
            self.call_sym("ferra_enum_new");
            self.ret();
            return;
        }
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 32); // sub $32, %rsp
        self.call_sym("ferra_path_to_cstr");
        self.mem_rbp(&[0x89], RAX, -8); // pathbuf
        self.mem_rbp(&[0xC7], 0, -16);
        self.u32(0); // movq $0, -16(%rbp) (i = 0)
        self.local("fcda_loop");
        self.mem_rbp(&[0x8B], RAX, -16); // i
        self.mem_rbp(&[0x8B], RSI, -8); // pathbuf
        // movzbq (%rsi,%rax), %rcx (c = pathbuf[i])
        self.bytes(&[0x48, 0x0F, 0xB6, 0x0C, 0x06]);
        self.rr(&[0x85], RCX, RCX); // test %rcx, %rcx
        self.jcc_local(CC_JE, "fcda_final"); // c == 0: end of string
        self.bytes(&[0x83, 0xF9, 0x2F]); // cmp $0x2f, %ecx ('/')
        self.jcc_local(CC_JNE, "fcda_next"); // c != '/'
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax (i == 0?)
        self.jcc_local(CC_JE, "fcda_next"); // leading '/': no mkdir
        // movb $0, (%rsi,%rax) (NUL-terminate the prefix)
        self.bytes(&[0xC6, 0x04, 0x06, 0x00]);
        self.mem_rbp(&[0x8B], RDI, -8); // mkdir(pathbuf, 0o755)
        self.mov_imm32_reg(RSI, 493);
        self.mov_imm32_reg(RAX, 83); // SYS_mkdir
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JNS, "fcda_mkdir_ok"); // >= 0: created
        self.bytes(&[0x48, 0x83, 0xF8, 0xEF]); // cmp $-17, %rax
        self.jcc_local(CC_JE, "fcda_mkdir_ok"); // EEXIST: already there
        self.jmp_local("fcda_err");
        self.local("fcda_mkdir_ok");
        self.mem_rbp(&[0x8B], RAX, -16); // restore the '/'
        self.mem_rbp(&[0x8B], RSI, -8);
        // movb $0x2f, (%rsi,%rax)
        self.bytes(&[0xC6, 0x04, 0x06, 0x2F]);
        self.local("fcda_next");
        self.mem_rbp(&[0x8B], RAX, -16); // i += 1
        self.reg_op(&[0xFF], 0, RAX); // inc %rax
        self.mem_rbp(&[0x89], RAX, -16);
        self.jmp_local("fcda_loop");
        self.local("fcda_final");
        self.mem_rbp(&[0x8B], RDI, -8); // mkdir(pathbuf, 0o755)
        self.mov_imm32_reg(RSI, 493);
        self.mov_imm32_reg(RAX, 83); // SYS_mkdir
        self.syscall();
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JNS, "fcda_done");
        self.bytes(&[0x48, 0x83, 0xF8, 0xEF]); // cmp $-17, %rax
        self.jcc_local(CC_JNE, "fcda_err"); // not EEXIST: a real error
        // EEXIST: the path exists — Ok only if it is a directory
        // (Rust `fs::create_dir_all` semantics; an existing file
        // is an error). SYS_newfstatat (262) with AT_FDCWD (-100);
        // `st_mode` is the u32 at offset 24 of `struct stat`,
        // S_ISDIR is (mode & 0xF000) == 0x4000. Frame slot -24
        // holds the stat buffer.
        self.mov_imm32_reg(RDI, 144);
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -24); // statbuf
        self.mov_imm32_reg(RDI, (-100i32) as u32); // AT_FDCWD
        self.mem_rbp(&[0x8B], RSI, -8); // pathbuf
        self.mem_rbp(&[0x8B], RDX, -24); // statbuf
        self.bytes(&[0x45, 0x31, 0xD2]); // xor %r10d, %r10d (flags)
        self.mov_imm32_reg(RAX, 262); // SYS_newfstatat
        self.syscall();
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JS, "fcda_stat_err"); // stat failed
        self.mem_rbp(&[0x8B], RDX, -24); // mode = statbuf->st_mode
        self.bytes(&[0x8B, 0x42, 0x18]); // mov 24(%rdx), %eax
        self.bytes(&[0x25, 0x00, 0xF0, 0x00, 0x00]); // and $0xF000, %eax
        self.bytes(&[0x3D, 0x00, 0x40, 0x00, 0x00]); // cmp $0x4000, %eax
        self.jcc_local(CC_JE, "fcda_isdir"); // S_IFDIR: Ok
        self.jmp_local("fcda_stat_err");
        self.local("fcda_isdir");
        self.mem_rbp(&[0x8B], RDI, -24); // free(statbuf)
        self.call_sym("ferra_free");
        self.jmp_local("fcda_done");
        self.local("fcda_stat_err");
        self.mem_rbp(&[0x8B], RDI, -24); // free(statbuf)
        self.call_sym("ferra_free");
        self.jmp_local("fcda_err");
        self.local("fcda_done");
        self.mem_rbp(&[0x8B], RDI, -8); // free(pathbuf)
        self.call_sym("ferra_free");
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (payload unused)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("fcda_err");
        self.mem_rbp(&[0x8B], RDI, -8); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_mkdir_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
    }

    /// v2.0 port (P0): `ferra_read_dir(path in %rdi) -> %rax`:
    /// list a directory's entry names (not full paths, `.` and
    /// `..` excluded, filesystem order) into a `Vec<String>`,
    /// via SYS_getdents64 (217) — returning a
    /// `Result<Vec<String>, String>` box. A `linux_dirent64`
    /// entry is `{d_ino:8, d_off:8, d_reclen:u16 @ 16,
    /// d_type:u8 @ 18, d_name @ 19}`. Frame slots (from %rbp):
    /// -8 fd, -16 dentbuf, -24 pathbuf, -32 n, -40 pos,
    /// -48 entry, -56 reclen. The Vec lives in callee-saved
    /// %rbx (like `ferra_args`). FerOS: SYS_LIST variant
    /// below (Stage 3). Windows/macOS: returns `Err`
    /// (on macOS the `opendir`/`readdir` libSystem calls are
    /// not in the v1 import list, see docs/design/WINDOWS-MACOS.md §4.5.1).
    fn emit_read_dir(&mut self) {
        self.sym("ferra_read_dir");
        if self.is_windows() || self.is_macos() {
            self.lea_rip(RDI, ".Lferra_readdir_err");
            self.call_sym("ferra_string_from");
            self.rr(&[0x89], RAX, RSI); // Err payload
            self.mov_imm32_reg(RDI, 1); // tag 1 = Err
            self.call_sym("ferra_enum_new");
            self.ret();
            return;
        }
        if self.is_feros() {
            // Stage 3: FerOS has no getdents64 and opening a
            // directory is -EISDIR; SYS_LIST (11) writes the
            // entry names one per line into a buffer. List
            // into 64 KiB (FerFS caps a volume at 120 inodes,
            // so this cannot truncate in practice; if it
            // ever did, the last partial line is still
            // returned as a name), split on '\n', and build
            // the same Vec<String>. Frame slots mirror the
            // Linux path: -16 buf, -24 pathbuf, -32 n,
            // -40 pos; the Vec lives in %rbx.
            self.b(0x55); // push %rbp
            self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
            self.imm8_reg(5, RSP, 64); // sub $64, %rsp
            self.push_reg(RBX); // save the Vec holder
            self.call_sym("ferra_path_to_cstr");
            self.mem_rbp(&[0x89], RAX, -24); // pathbuf
            self.mov_imm32_reg(RDI, 65544); // 64 KiB + terminator slack
            self.call_sym("ferra_alloc");
            self.rr(&[0x85], RAX, RAX);
            self.jcc_code(CC_JE, "ferra_panic_oom");
            self.mem_rbp(&[0x89], RAX, -16); // buf
            self.call_sym("ferra_vec_new");
            self.rr(&[0x89], RAX, RBX); // vec
            self.local("frdl_list");
            self.mem_rbp(&[0x8B], RDI, -24); // pathbuf
            self.mem_rbp(&[0x8B], RSI, -16); // buf
            self.mov_imm32_reg(RDX, 65536);
            self.mov_imm32_reg(RAX, 11); // SYS_LIST
            self.int80();
            self.imm8_reg(7, RAX, (-11i8) as u8); // EAGAIN: VFS busy
            self.jcc_local(CC_JE, "frdl_retry");
            self.rr(&[0x85], RAX, RAX);
            self.jcc_local(CC_JS, "frdl_err");
            self.mem_rbp(&[0x89], RAX, -32); // n
            self.mem_rbp(&[0xC7], 0, -40);
            self.u32(0); // pos = 0
            self.local("frdl_line");
            self.mem_rbp(&[0x8B], RAX, -40); // pos
            self.mem_rbp(&[0x3B], RAX, -32); // cmp n, %rax
            self.jcc_local(CC_JAE, "frdl_done"); // pos >= n
            self.mem_rbp(&[0x8B], RSI, -16); // buf
            self.rr(&[0x01], RAX, RSI); // line start = buf + pos
            self.rr(&[0x89], RAX, RCX); // scan index = pos
            self.local("frdl_scan");
            self.mem_rbp(&[0x3B], RCX, -32); // cmp n, %rcx
            self.jcc_local(CC_JAE, "frdl_line_end");
            self.mem_rbp(&[0x8B], RDX, -16); // buf
            self.bytes(&[0x80, 0x3C, 0x0A, 0x0A]); // cmpb $10, (%rdx,%rcx)
            self.jcc_local(CC_JE, "frdl_line_end");
            self.bytes(&[0x48, 0xFF, 0xC1]); // inc %rcx
            self.jmp_local("frdl_scan");
            self.local("frdl_line_end");
            // NUL-terminate the line in place (the '\n', or
            // the slack byte when the listing filled the
            // buffer exactly), then push it as a String.
            // %rsi (line start) survives: no calls since.
            self.mem_rbp(&[0x8B], RDX, -16); // buf
            self.bytes(&[0xC6, 0x04, 0x0A, 0x00]); // movb $0, (%rdx,%rcx)
            self.push_reg(RCX); // save scan index across calls
            self.rr(&[0x89], RSI, RDI); // name
            self.call_sym("ferra_string_from_cstr");
            self.rr(&[0x89], RAX, RSI); // elem
            self.rr(&[0x89], RBX, RDI); // vec
            self.call_sym("ferra_vec_push");
            self.rr(&[0x89], RAX, RBX); // vec (may have moved)
            self.pop_reg(RCX);
            self.bytes(&[0x48, 0x8D, 0x41, 0x01]); // lea 1(%rcx), %rax
            self.mem_rbp(&[0x89], RAX, -40); // pos = index + 1
            self.jmp_local("frdl_line");
            self.local("frdl_retry");
            self.mov_imm32_reg(RDI, 10);
            self.mov_imm32_reg(RAX, 5); // SYS_SLEEP 10 ms
            self.int80();
            self.jmp_local("frdl_list");
            self.local("frdl_done");
            self.mem_rbp(&[0x8B], RDI, -16); // free(buf)
            self.call_sym("ferra_free");
            self.mem_rbp(&[0x8B], RDI, -24); // free(pathbuf)
            self.call_sym("ferra_free");
            self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
            self.rr(&[0x89], RBX, RSI); // payload = vec
            self.call_sym("ferra_enum_new");
            self.pop_reg(RBX);
            self.b(0xC9); // leave
            self.ret();
            self.local("frdl_err");
            self.mem_rbp(&[0x8B], RDI, -16); // free(buf)
            self.call_sym("ferra_free");
            self.mem_rbp(&[0x8B], RDI, -24); // free(pathbuf)
            self.call_sym("ferra_free");
            self.lea_rip(RDI, ".Lferra_readdir_err");
            self.call_sym("ferra_string_from");
            self.rr(&[0x89], RAX, RSI); // Err payload
            self.mov_imm32_reg(RDI, 1); // tag 1 = Err
            self.call_sym("ferra_enum_new");
            self.pop_reg(RBX);
            self.b(0xC9); // leave
            self.ret();
            return;
        }
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 64); // sub $64, %rsp
        self.push_reg(RBX); // save the Vec holder
        self.call_sym("ferra_path_to_cstr");
        self.mem_rbp(&[0x89], RAX, -24); // pathbuf
        self.mem_rbp(&[0x8B], RDI, -24); // open(pathbuf, O_RDONLY|O_DIRECTORY)
        self.mov_imm32_reg(RSI, 65536); // O_DIRECTORY
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.mov_imm32_reg(RAX, 2); // SYS_open
        self.syscall();
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JS, "frd_open_err");
        self.mem_rbp(&[0x89], RAX, -8); // fd
        self.mov_imm32_reg(RDI, 4096);
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -16); // dentbuf
        self.call_sym("ferra_vec_new");
        self.rr(&[0x89], RAX, RBX); // vec
        self.local("frd_read_loop");
        self.mem_rbp(&[0x8B], RDI, -8); // fd
        self.mem_rbp(&[0x8B], RSI, -16); // dentbuf
        self.mov_imm32_reg(RDX, 4096);
        self.mov_imm32_reg(RAX, 217); // SYS_getdents64
        self.syscall();
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JS, "frd_read_err");
        self.jcc_local(CC_JE, "frd_done"); // n == 0: end of directory
        self.mem_rbp(&[0x89], RAX, -32); // n
        self.mem_rbp(&[0xC7], 0, -40);
        self.u32(0); // movq $0, -40(%rbp) (pos = 0)
        self.local("frd_parse_loop");
        self.mem_rbp(&[0x8B], RAX, -40); // pos
        self.mem_rbp(&[0x3B], RAX, -32); // cmp -32(%rbp), %rax
        self.jcc_local(CC_JAE, "frd_read_loop"); // pos >= n: next batch
        self.mem_rbp(&[0x8B], RSI, -16); // entry = dentbuf + pos
        self.rr(&[0x01], RAX, RSI); // add %rax, %rsi
        // movzwq 16(%rsi), %rax (d_reclen)
        self.bytes(&[0x48, 0x0F, 0xB7, 0x46, 0x10]);
        self.mem_rbp(&[0x89], RSI, -48); // entry
        self.mem_rbp(&[0x89], RAX, -56); // reclen
        self.mem_base(&[0x8D], RDI, RSI, 19); // lea 19(%rsi), %rdi (d_name)
        // Skip "." and "..": name[0] == '.' (0x2e) and
        // (name[1] == 0 or (name[1] == '.' and name[2] == 0)).
        self.bytes(&[0x80, 0x3F, 0x2E]); // cmpb $0x2e, (%rdi)
        self.jcc_local(CC_JNE, "frd_push");
        self.bytes(&[0x80, 0x7F, 0x01, 0x00]); // cmpb $0, 1(%rdi)
        self.jcc_local(CC_JE, "frd_skip");
        self.bytes(&[0x80, 0x7F, 0x01, 0x2E]); // cmpb $0x2e, 1(%rdi)
        self.jcc_local(CC_JNE, "frd_push");
        self.bytes(&[0x80, 0x7F, 0x02, 0x00]); // cmpb $0, 2(%rdi)
        self.jcc_local(CC_JE, "frd_skip");
        self.local("frd_push");
        self.call_sym("ferra_string_from_cstr"); // rdi = name
        self.rr(&[0x89], RAX, RSI); // elem
        self.rr(&[0x89], RBX, RDI); // vec
        self.call_sym("ferra_vec_push");
        self.rr(&[0x89], RAX, RBX); // vec (may have moved)
        self.local("frd_skip");
        self.mem_rbp(&[0x8B], RAX, -40); // pos += reclen
        self.mem_rbp(&[0x03], RAX, -56);
        self.mem_rbp(&[0x89], RAX, -40);
        self.jmp_local("frd_parse_loop");
        self.local("frd_done");
        self.mem_rbp(&[0x8B], RDI, -8); // close(fd)
        if self.is_macos() {
            self.mac_call("close");
        } else {
            self.mov_imm32_reg(RAX, 3); // SYS_close
            self.syscall();
        }
        self.mem_rbp(&[0x8B], RDI, -16); // free(dentbuf)
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RDI, -24); // free(pathbuf)
        self.call_sym("ferra_free");
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.rr(&[0x89], RBX, RSI); // payload = vec
        self.call_sym("ferra_enum_new");
        self.pop_reg(RBX);
        self.b(0xC9); // leave
        self.ret();
        self.local("frd_open_err");
        self.mem_rbp(&[0x8B], RDI, -24); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_readdir_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.pop_reg(RBX);
        self.b(0xC9); // leave
        self.ret();
        self.local("frd_read_err");
        self.mem_rbp(&[0x8B], RDI, -8); // close(fd)
        if self.is_macos() {
            self.mac_call("close");
        } else {
            self.mov_imm32_reg(RAX, 3); // SYS_close
            self.syscall();
        }
        self.mem_rbp(&[0x8B], RDI, -16); // free(dentbuf)
        self.call_sym("ferra_free");
        self.mem_rbp(&[0x8B], RDI, -24); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_readdir_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.pop_reg(RBX);
        self.b(0xC9); // leave
        self.ret();
    }

    /// v2.0 port (P0): `ferra_current_dir() -> %rax`: the
    /// process working directory via SYS_getcwd (79) into a
    /// 4096-byte buffer, returning a `Result<String, String>`
    /// box. Frame slots (from %rbp): -8 buf. Windows/macOS:
    /// returns `Err` (on macOS the `getcwd` libSystem call is
    /// not in the v1 import list, see docs/design/WINDOWS-MACOS.md §4.5.1).
    fn emit_current_dir(&mut self) {
        self.sym("ferra_current_dir");
        if self.is_windows() || self.is_macos() {
            self.lea_rip(RDI, ".Lferra_getcwd_err");
            self.call_sym("ferra_string_from");
            self.rr(&[0x89], RAX, RSI); // Err payload
            self.mov_imm32_reg(RDI, 1); // tag 1 = Err
            self.call_sym("ferra_enum_new");
            self.ret();
            return;
        }
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 16); // sub $16, %rsp
        self.mov_imm32_reg(RDI, 4096);
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -8); // buf
        self.rr(&[0x89], RAX, RDI); // getcwd(buf, 4096)
        self.mov_imm32_reg(RSI, 4096);
        self.mov_imm32_reg(RAX, 79); // SYS_getcwd
        self.syscall();
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JS, "fcd_err"); // NULL on failure
        self.mem_rbp(&[0x8B], RDI, -8); // string_from_cstr(buf)
        self.call_sym("ferra_string_from_cstr");
        self.push_reg(RAX); // save the String
        self.mem_rbp(&[0x8B], RDI, -8); // free(buf)
        self.call_sym("ferra_free");
        self.pop_reg(RSI); // payload = String
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("fcd_err");
        self.mem_rbp(&[0x8B], RDI, -8); // free(buf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_getcwd_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
    }

    /// v3.4 (docs/design/V3.4.md §7): `ferra_remove_file(path in
    /// %rdi) -> %rax`: unlink one file (SYS_unlinkat = 263,
    /// AT_FDCWD), returning a `Result<(), String>` box. ENOENT
    /// (-2) is `Err("file not found")`; any other failure is
    /// `Err("cannot remove file")`. Frame slot (from %rbp): -8
    /// pathbuf. Windows/macOS: returns `Err` (P0 precedent — no
    /// Win32 / libSystem unlink is imported).
    fn emit_remove_file(&mut self) {
        self.sym("ferra_remove_file");
        if self.is_windows() || self.is_macos() {
            self.lea_rip(RDI, ".Lferra_remove_err");
            self.call_sym("ferra_string_from");
            self.rr(&[0x89], RAX, RSI); // Err payload
            self.mov_imm32_reg(RDI, 1); // tag 1 = Err
            self.call_sym("ferra_enum_new");
            self.ret();
            return;
        }
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 16); // sub $16, %rsp
        self.call_sym("ferra_path_to_cstr");
        self.mem_rbp(&[0x89], RAX, -8); // pathbuf
        self.mov_imm32_reg(RDI, (-100i32) as u32); // AT_FDCWD
        self.mem_rbp(&[0x8B], RSI, -8); // pathbuf
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx (flags 0)
        self.mov_imm32_reg(RAX, 263); // SYS_unlinkat
        self.syscall();
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JNS, "frm_done"); // >= 0: removed
        self.bytes(&[0x48, 0x83, 0xF8, 0xFE]); // cmp $-2, %rax
        self.jcc_local(CC_JE, "frm_notfound"); // ENOENT
        self.jmp_local("frm_err");
        self.local("frm_done");
        self.mem_rbp(&[0x8B], RDI, -8); // free(pathbuf)
        self.call_sym("ferra_free");
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (payload unused)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("frm_notfound");
        self.mem_rbp(&[0x8B], RDI, -8); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_notfound_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("frm_err");
        self.mem_rbp(&[0x8B], RDI, -8); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_remove_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
    }

    /// v3.4 (docs/design/V3.4.md §7): `ferra_remove_dir(path in
    /// %rdi) -> %rax`: remove one empty directory (SYS_rmdir =
    /// 84), returning a `Result<(), String>` box. ENOENT (-2)
    /// is `Err("file not found")`; any other failure (not
    /// empty, not a directory) is `Err("cannot remove
    /// directory")`. Frame slot (from %rbp): -8 pathbuf.
    /// Windows/macOS: returns `Err` (P0 precedent).
    fn emit_remove_dir(&mut self) {
        self.sym("ferra_remove_dir");
        if self.is_windows() || self.is_macos() {
            self.lea_rip(RDI, ".Lferra_rmdir_err");
            self.call_sym("ferra_string_from");
            self.rr(&[0x89], RAX, RSI); // Err payload
            self.mov_imm32_reg(RDI, 1); // tag 1 = Err
            self.call_sym("ferra_enum_new");
            self.ret();
            return;
        }
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 16); // sub $16, %rsp
        self.call_sym("ferra_path_to_cstr");
        self.mem_rbp(&[0x89], RAX, -8); // pathbuf
        self.mem_rbp(&[0x8B], RDI, -8); // rmdir(pathbuf)
        self.mov_imm32_reg(RAX, 84); // SYS_rmdir
        self.syscall();
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JNS, "frmd_done"); // >= 0: removed
        self.bytes(&[0x48, 0x83, 0xF8, 0xFE]); // cmp $-2, %rax
        self.jcc_local(CC_JE, "frmd_notfound"); // ENOENT
        self.jmp_local("frmd_err");
        self.local("frmd_done");
        self.mem_rbp(&[0x8B], RDI, -8); // free(pathbuf)
        self.call_sym("ferra_free");
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (payload unused)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("frmd_notfound");
        self.mem_rbp(&[0x8B], RDI, -8); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_notfound_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("frmd_err");
        self.mem_rbp(&[0x8B], RDI, -8); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_rmdir_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
    }

    /// LSP port (P0): `ferra_read_stdin_line() -> %rax`: read
    /// one line from stdin (fd 0), one byte per `read` syscall
    /// (headers are short; correctness over throughput),
    /// returning a `Result<String, String>` box. The line is
    /// returned without its trailing `\n` (and without a
    /// trailing `\r`, since LSP headers end `\r\n`); a final
    /// line with no trailing newline is also `Ok`. EOF before
    /// any byte is `Err("eof")`; a read failure is
    /// `Err("cannot read stdin")`. Frame slots (from %rbp):
    /// -16 buf, -24 cap, -32 len, -40 Windows stdin handle.
    /// Windows (v4.11): one `ReadFile` byte at a time via
    /// `ferra_win_read` (console input is line-buffered by
    /// the OS and ends `\r\n`, which the strip below already
    /// handles); macOS x86-64: libSystem `_read` (also
    /// v4.11 — this was an `Err` stub there before).
    fn emit_read_stdin_line(&mut self) {
        self.sym("ferra_read_stdin_line");
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 64); // sub $64, %rsp
        self.mov_imm32_reg(RDI, 4104); // alloc(4096 + 8)
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -16); // buf
        self.mem_rbp(&[0xC7], 0, -24);
        self.u32(4096); // movq $4096, -24(%rbp) (cap)
        self.mem_rbp(&[0xC7], 0, -32);
        self.u32(0); // movq $0, -32(%rbp) (len)
        if self.is_windows() {
            self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (fd 0)
            self.call_sym("ferra_win_fd_handle");
            self.mem_rbp(&[0x89], RAX, -40); // stdin handle
        }
        self.local("frsl_loop");
        self.mem_rbp(&[0x8B], RAX, -32); // len
        self.mem_rbp(&[0x3B], RAX, -24); // cmp -24(%rbp), %rax
        self.jcc_local(CC_JNE, "frsl_read");
        // Grow: cap *= 2, realloc(buf, cap+8).
        self.mem_rbp(&[0x8B], RDI, -16); // buf
        self.mem_rbp(&[0x8B], RAX, -24); // cap
        self.rr(&[0x01], RAX, RAX); // add %rax, %rax (cap *= 2)
        self.mem_rbp(&[0x89], RAX, -24); // cap = cap*2
        self.mem_base(&[0x8D], RSI, RAX, 8); // lea 8(%rax), %rsi (size)
        self.call_sym("ferra_realloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -16); // buf
        self.local("frsl_read");
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (fd 0)
        self.mem_rbp(&[0x8B], RSI, -16); // buf
        self.imm8_reg(0, RSI, 8); // add $8, %rsi
        self.mem_rbp(&[0x03], RSI, -32); // add -32(%rbp), %rsi (buf+8+len)
        self.mov_imm32_reg(RDX, 1); // one byte
        if self.is_windows() {
            self.mem_rbp(&[0x8B], RDI, -40); // stdin handle
            self.call_sym("ferra_win_read");
            // %rsi is caller-saved across the call: recompute
            // buf+8+len for the byte load below.
            self.mem_rbp(&[0x8B], RSI, -16);
            self.imm8_reg(0, RSI, 8);
            self.mem_rbp(&[0x03], RSI, -32);
        } else if self.is_macos() {
            self.mac_call("read");
            self.mem_rbp(&[0x8B], RSI, -16);
            self.imm8_reg(0, RSI, 8);
            self.mem_rbp(&[0x03], RSI, -32);
        } else {
            self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (SYS_read = 0)
            self.syscall();
        }
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JE, "frsl_eof");
        self.jcc_local(CC_JS, "frsl_read_err");
        self.mem_rbp(&[0x01], RAX, -32); // add %rax, -32(%rbp) (len += 1)
        self.bytes(&[0x48, 0x0F, 0xB6, 0x06]); // movzbq (%rsi), %rax (byte just read)
        self.bytes(&[0x3C, 0x0A]); // cmp $10, %al ('\n')
        self.jcc_local(CC_JE, "frsl_done");
        self.jmp_local("frsl_loop");
        self.local("frsl_eof");
        self.mem_rbp(&[0x8B], RAX, -32); // len
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JNE, "frsl_ok"); // partial line is Ok, unstripped
        // EOF with no bytes: Err("eof").
        self.mem_rbp(&[0x8B], RDI, -16); // free(buf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_stdin_eof");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("frsl_done");
        // Drop the '\n' first (it is counted in len), then
        // strip a trailing '\r' (LSP headers end "\r\n").
        self.bytes(&[0x48, 0x83, 0x6D, 0xE0, 0x01]); // subq $1, -32(%rbp) (len -= 1)
        self.mem_rbp(&[0x8B], RAX, -32); // len
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JE, "frsl_ok");
        self.mem_rbp(&[0x8B], RSI, -16); // buf
        self.imm8_reg(0, RSI, 8); // add $8, %rsi
        self.mem_rbp(&[0x03], RSI, -32); // add -32(%rbp), %rsi
        self.imm8_reg(5, RSI, 1); // sub $1, %rsi (buf+8+len-1)
        self.bytes(&[0x48, 0x0F, 0xB6, 0x06]); // movzbq (%rsi), %rax
        self.bytes(&[0x3C, 0x0D]); // cmp $13, %al ('\r')
        self.jcc_local(CC_JNE, "frsl_ok");
        self.bytes(&[0x48, 0x83, 0x6D, 0xE0, 0x01]); // subq $1, -32(%rbp) (len -= 1)
        self.local("frsl_ok");
        self.mem_rbp(&[0x8B], RAX, -16); // buf
        self.mem_rbp(&[0x8B], RCX, -32); // len
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) ([buf] = len)
        self.mem_base(&[0x8D], RSI, RAX, 8); // lea 8(%rax), %rsi (payload)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("frsl_read_err");
        self.mem_rbp(&[0x8B], RDI, -16); // free(buf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_stdin_read_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
    }

    /// LSP port (P0): `ferra_read_stdin_bytes(n: i32 in %rdi)
    /// -> %rax`: read exactly `n` bytes from stdin (fd 0),
    /// looping over short reads, returning a
    /// `Result<String, String>` box. EOF before `n` bytes is
    /// `Err("eof")`; a negative `n` is
    /// `Err("invalid read size")`; a read failure is
    /// `Err("cannot read stdin")`. Frame slots (from %rbp):
    /// -8 n, -16 buf, -24 len, -32 Windows stdin handle.
    /// Windows / macOS x86-64 as in `emit_read_stdin_line`
    /// (v4.11).
    fn emit_read_stdin_bytes(&mut self) {
        self.sym("ferra_read_stdin_bytes");
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        // Windows needs the extra handle slot.
        self.imm8_reg(5, RSP, if self.is_windows() { 48 } else { 32 });
        self.bytes(&[0x48, 0x63, 0xFF]); // movslq %edi, %rdi (sign-extend i32 n)
        self.mem_rbp(&[0x89], RDI, -8); // n
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JS, "frsb_size_err");
        self.mem_rbp(&[0x8B], RAX, -8); // n
        self.imm8_reg(0, RAX, 8); // add $8, %rax (n+8)
        self.rr(&[0x89], RAX, RDI); // alloc(n+8)
        self.call_sym("ferra_alloc");
        self.rr(&[0x85], RAX, RAX);
        self.jcc_code(CC_JE, "ferra_panic_oom");
        self.mem_rbp(&[0x89], RAX, -16); // buf
        self.mem_rbp(&[0xC7], 0, -24);
        self.u32(0); // movq $0, -24(%rbp) (len)
        if self.is_windows() {
            self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (fd 0)
            self.call_sym("ferra_win_fd_handle");
            self.mem_rbp(&[0x89], RAX, -32); // stdin handle
        }
        self.local("frsb_loop");
        self.mem_rbp(&[0x8B], RAX, -24); // len
        self.mem_rbp(&[0x3B], RAX, -8); // cmp -8(%rbp), %rax (n)
        self.jcc_local(CC_JE, "frsb_done");
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (fd 0)
        self.mem_rbp(&[0x8B], RSI, -16); // buf
        self.imm8_reg(0, RSI, 8); // add $8, %rsi
        self.mem_rbp(&[0x03], RSI, -24); // add -24(%rbp), %rsi (buf+8+len)
        self.mem_rbp(&[0x8B], RDX, -8); // n
        self.mem_rbp(&[0x2B], RDX, -24); // sub -24(%rbp), %rdx (n-len)
        if self.is_windows() {
            self.mem_rbp(&[0x8B], RDI, -32); // stdin handle
            self.call_sym("ferra_win_read");
        } else if self.is_macos() {
            self.mac_call("read");
        } else {
            self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (SYS_read = 0)
            self.syscall();
        }
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JE, "frsb_eof");
        self.jcc_local(CC_JS, "frsb_read_err");
        self.mem_rbp(&[0x01], RAX, -24); // add %rax, -24(%rbp) (len += n)
        self.jmp_local("frsb_loop");
        self.local("frsb_done");
        self.mem_rbp(&[0x8B], RAX, -16); // buf
        self.mem_rbp(&[0x8B], RCX, -24); // len
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax) ([buf] = len)
        self.mem_base(&[0x8D], RSI, RAX, 8); // lea 8(%rax), %rsi (payload)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("frsb_eof");
        self.mem_rbp(&[0x8B], RDI, -16); // free(buf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_stdin_eof");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("frsb_read_err");
        self.mem_rbp(&[0x8B], RDI, -16); // free(buf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_stdin_read_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("frsb_size_err");
        self.lea_rip(RDI, ".Lferra_stdin_size_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
    }
}

// ---------- v3.1.0 inline asm (docs/design/V3.1.md §5) ----------
//
// The direct emitter encodes `asm!` templates with a whitelist
// encoder (docs/design/V3.1.md §5.5). Templates are Intel syntax (the design's
// examples are `in al, dx` / `out dx, al`); `--emit-asm` passes the
// template through to GNU `as` instead (see `codegen.rs`).
//
// Spill rule (§5.4): locals always live in stack slots in this
// emitter — every IR instruction loads its operands from slots and
// stores its result back — so nothing live needs spilling around an
// `asm!` block; the rule is satisfied by construction.

// One parsed operand of an `asm!` template line.
#[derive(Debug, Clone, PartialEq)]
enum AsmOp {
    Reg { code: u8, width: u8 },
    Cr(u8),
    Imm(i64),
    Mem {
        base: Option<u8>,
        index: Option<u8>,
        scale: u8,
        disp: i64,
    },
    Label { num: u32, forward: bool },
}

#[derive(Debug, Clone)]
struct AsmLine {
    label_def: Option<u32>,
    mnemonic: String,
    ops: Vec<AsmOp>,
    lock: bool,
}

/// Parse a register name to `(code, width)`, or `None`.
fn asm_reg_name(name: &str) -> Option<(u8, u8)> {
    const R64: [&str; 8] =
        ["rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi"];
    const R32: [&str; 8] =
        ["eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi"];
    const R16: [&str; 8] =
        ["ax", "cx", "dx", "bx", "sp", "bp", "si", "di"];
    const R8: [&str; 8] =
        ["al", "cl", "dl", "bl", "spl", "bpl", "sil", "dil"];
    for (i, n) in R64.iter().enumerate() {
        if *n == name {
            return Some((i as u8, 64));
        }
    }
    for (i, n) in R32.iter().enumerate() {
        if *n == name {
            return Some((i as u8, 32));
        }
    }
    for (i, n) in R16.iter().enumerate() {
        if *n == name {
            return Some((i as u8, 16));
        }
    }
    for (i, n) in R8.iter().enumerate() {
        if *n == name {
            return Some((i as u8, 8));
        }
    }
    // r8..r15 with width suffixes.
    if let Some(rest) = name.strip_prefix('r') {
        let (num, width) = if let Some(n) = rest.strip_suffix('b') {
            (n, 8)
        } else if let Some(n) = rest.strip_suffix('w') {
            (n, 16)
        } else if let Some(n) = rest.strip_suffix('d') {
            (n, 32)
        } else {
            (rest, 64)
        };
        if let Ok(n) = num.parse::<u8>() {
            if (8..=15).contains(&n) {
                return Some((n, width));
            }
        }
    }
    None
}

/// The 64-bit name of a register code (for placeholder substitution).
fn asm_reg64_name(code: u8) -> &'static str {
    const NAMES: [&str; 16] = [
        "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8",
        "r9", "r10", "r11", "r12", "r13", "r14", "r15",
    ];
    NAMES[code as usize]
}

fn parse_asm_imm(s: &str) -> Option<i64> {
    let s = s.strip_prefix('$').unwrap_or(s);
    if let Some(hex) = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
    {
        i64::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<i64>().ok()
    }
}

/// Parse one operand string (after placeholder substitution).
fn parse_asm_op(s: &str) -> Result<AsmOp, String> {
    let s = s.trim();
    let lower = s.to_ascii_lowercase();
    // Local label reference: `1f` / `1b`.
    if lower.len() >= 2 {
        let (num, dir) = lower.split_at(lower.len() - 1);
        if (dir == "f" || dir == "b")
            && !num.is_empty()
            && num.bytes().all(|b| b.is_ascii_digit())
        {
            if let Ok(n) = num.parse::<u32>() {
                return Ok(AsmOp::Label {
                    num: n,
                    forward: dir == "f",
                });
            }
        }
    }
    // Control registers.
    if let Some(n) = lower.strip_prefix("cr") {
        if let Ok(v) = n.parse::<u8>() {
            if matches!(v, 0 | 2 | 3 | 4) {
                return Ok(AsmOp::Cr(v));
            }
        }
        return Err(format!("unsupported control register '{s}'"));
    }
    if let Some((code, width)) = asm_reg_name(&lower) {
        return Ok(AsmOp::Reg { code, width });
    }
    // AT&T memory operand: `(%rax)`, `8(%rbp)`, `(%rax,%rcx,8)`.
    if s.contains('(') {
        return parse_asm_mem_att(s);
    }
    // Intel memory operand: `[base]`, `[base+disp]`,
    // `[base+index*scale+disp]`, `[disp]`.
    if s.starts_with('[') && s.ends_with(']') {
        return parse_asm_mem_intel(&s[1..s.len() - 1]);
    }
    if let Some(v) = parse_asm_imm(s) {
        return Ok(AsmOp::Imm(v));
    }
    Err(format!("cannot parse asm! operand '{s}'"))
}

fn parse_asm_mem_intel(inner: &str) -> Result<AsmOp, String> {
    let inner = inner.replace(' ', "");
    let mut base: Option<u8> = None;
    let mut index: Option<u8> = None;
    let mut scale: u8 = 1;
    let mut disp: i64 = 0;
    // Split into signed terms.
    let mut terms: Vec<(i64, String)> = Vec::new();
    let mut cur = String::new();
    let mut sign: i64 = 1;
    for ch in inner.chars() {
        match ch {
            '+' => {
                if !cur.is_empty() {
                    terms.push((sign, std::mem::take(&mut cur)));
                }
                sign = 1;
            }
            '-' => {
                if !cur.is_empty() {
                    terms.push((sign, std::mem::take(&mut cur)));
                }
                sign = -1;
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        terms.push((sign, cur));
    }
    for (sign, term) in terms {
        if let Some((idx, sc)) = term.split_once('*') {
            let (code, _) = asm_reg_name(&idx.to_ascii_lowercase())
                .ok_or_else(|| {
                    format!("bad index register '{idx}' in asm! memory operand")
                })?;
            if index.is_some() {
                return Err(
                    "asm! memory operand has two index registers".to_string()
                );
            }
            index = Some(code);
            scale = sc.parse::<u8>().map_err(|_| {
                format!("bad scale '{sc}' in asm! memory operand")
            })?;
            if !matches!(scale, 1 | 2 | 4 | 8) {
                return Err(format!(
                    "asm! scale must be 1, 2, 4 or 8, not {scale}"
                ));
            }
        } else if let Some((code, _)) =
            asm_reg_name(&term.to_ascii_lowercase())
        {
            if base.is_none() {
                base = Some(code);
            } else if index.is_none() {
                index = Some(code);
                scale = 1;
            } else {
                return Err(
                    "asm! memory operand has too many registers".to_string()
                );
            }
        } else if let Some(v) = parse_asm_imm(&term) {
            disp += sign * v;
        } else {
            return Err(format!(
                "cannot parse asm! memory term '{term}'"
            ));
        }
    }
    Ok(AsmOp::Mem {
        base,
        index,
        scale,
        disp,
    })
}

fn parse_asm_mem_att(s: &str) -> Result<AsmOp, String> {
    // `disp(base)`, `disp(base,index,scale)`, `(base)`.
    let open = s.find('(').unwrap();
    let close = s.rfind(')').ok_or_else(|| {
        format!("unbalanced '(' in asm! operand '{s}'")
    })?;
    let disp_s = s[..open].trim();
    let disp = if disp_s.is_empty() {
        0
    } else {
        parse_asm_imm(disp_s)
            .ok_or_else(|| format!("bad displacement '{disp_s}'"))?
    };
    let inner = &s[open + 1..close];
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    let mut base: Option<u8> = None;
    let mut index: Option<u8> = None;
    let mut scale: u8 = 1;
    if !parts.is_empty() && !parts[0].is_empty() {
        let name = parts[0].trim_start_matches('%').to_ascii_lowercase();
        base = Some(
            asm_reg_name(&name)
                .ok_or_else(|| format!("bad register '{name}'"))?
                .0,
        );
    }
    if parts.len() > 1 && !parts[1].is_empty() {
        let name = parts[1].trim_start_matches('%').to_ascii_lowercase();
        index = Some(
            asm_reg_name(&name)
                .ok_or_else(|| format!("bad register '{name}'"))?
                .0,
        );
    }
    if parts.len() > 2 && !parts[2].is_empty() {
        scale = parts[2].parse::<u8>().map_err(|_| {
            format!("bad scale '{}'", parts[2])
        })?;
        if !matches!(scale, 1 | 2 | 4 | 8) {
            return Err(format!(
                "asm! scale must be 1, 2, 4 or 8, not {scale}"
            ));
        }
    }
    Ok(AsmOp::Mem {
        base,
        index,
        scale,
        disp,
    })
}

/// Split a template line's operand list on top-level commas
/// (commas inside `[...]` / `(...)` do not split).
fn split_asm_operands(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for ch in s.chars() {
        match ch {
            '[' | '(' => {
                depth += 1;
                cur.push(ch);
            }
            ']' | ')' => {
                depth -= 1;
                cur.push(ch);
            }
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// Parse one template line (after placeholder substitution).
fn parse_asm_line(line: &str) -> Result<Option<AsmLine>, String> {
    let mut line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return Ok(None);
    }
    // A `//` comment ends the line.
    if let Some(idx) = line.find("//") {
        line = line[..idx].trim();
        if line.is_empty() {
            return Ok(None);
        }
    }
    let mut label_def = None;
    // Local label definition: `1:`.
    if let Some(colon) = line.find(':') {
        let head = line[..colon].trim();
        if !head.is_empty()
            && head.bytes().all(|b| b.is_ascii_digit())
            && (colon + 1 == line.len()
                || line[colon + 1..].starts_with(|c: char| {
                    c.is_whitespace()
                }))
        {
            label_def = Some(head.parse::<u32>().map_err(|_| {
                format!("bad label '{head}' in asm! template")
            })?);
            line = line[colon + 1..].trim();
            if line.is_empty() {
                return Ok(Some(AsmLine {
                    label_def,
                    mnemonic: String::new(),
                    ops: Vec::new(),
                    lock: false,
                }));
            }
        }
    }
    let mut lock = false;
    if line.to_ascii_lowercase().starts_with("lock ")
        || line.to_ascii_lowercase().starts_with("lock\t")
    {
        lock = true;
        line = line[4..].trim_start();
    }
    let (mnemonic, rest) = match line.find(|c: char| {
        c.is_whitespace()
    }) {
        Some(i) => (&line[..i], line[i..].trim()),
        None => (line, ""),
    };
    let mnemonic = mnemonic.to_ascii_lowercase();
    let mut ops = Vec::new();
    if !rest.is_empty() {
        for part in split_asm_operands(rest) {
            ops.push(parse_asm_op(&part)?);
        }
    }
    Ok(Some(AsmLine {
        label_def,
        mnemonic,
        ops,
        lock,
    }))
}

/// Substitute `{n}` placeholders (already validated by the type
/// checker) with the operand register names / constant values;
/// `{{` / `}}` are literal braces.
fn substitute_asm_placeholders(
    template: &str,
    subst: &[String],
) -> Result<String, String> {
    let bytes = template.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                    out.push('{');
                    i += 2;
                    continue;
                }
                let mut j = i + 1;
                let mut num = String::new();
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    num.push(bytes[j] as char);
                    j += 1;
                }
                if num.is_empty()
                    || j >= bytes.len()
                    || bytes[j] != b'}'
                {
                    return Err(
                        "asm! placeholders must be numbered, e.g. {0}"
                            .to_string(),
                    );
                }
                let idx: usize = num.parse().unwrap_or(usize::MAX);
                let Some(rep) = subst.get(idx) else {
                    return Err(format!(
                        "asm! template refers to operand {{{idx}}} but there are only {} operand(s)",
                        subst.len()
                    ));
                };
                out.push_str(rep);
                i = j + 1;
            }
            b'}' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'}' {
                    out.push('}');
                    i += 2;
                    continue;
                }
                return Err(
                    "unmatched `}` in asm! template; write `}}` for a literal `}`"
                        .to_string(),
                );
            }
            c => {
                out.push(c as char);
                i += 1;
            }
        }
    }
    Ok(out)
}

// ---------- encoder ----------

/// One pending local-label fixup: the rel32 field at `pos` in the
/// block's bytes must point at label `label` (`forward` picks the
/// next definition after the jump, else the previous one).
struct AsmFixup {
    pos: usize,
    label: u32,
    forward: bool,
}

struct AsmEncoder {
    out: Vec<u8>,
    /// label number -> offsets of its definitions, in order.
    labels: HashMap<u32, Vec<usize>>,
    fixups: Vec<AsmFixup>,
}

fn asm_whitelist_err(mnemonic: &str) -> String {
    format!(
        "instruction '{mnemonic}' is not supported by the direct emitter in asm!; use --emit-asm or a whitelisted instruction (docs/design/V3.1.md §5.5)"
    )
}

impl AsmEncoder {
    fn new() -> Self {
        AsmEncoder {
            out: Vec::new(),
            labels: HashMap::new(),
            fixups: Vec::new(),
        }
    }

    fn b(&mut self, byte: u8) {
        self.out.push(byte);
    }

    fn bytes(&mut self, bs: &[u8]) {
        self.out.extend_from_slice(bs);
    }

    fn u32(&mut self, v: u32) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }

    /// REX byte: W + R (reg field) + X (SIB index) + B (rm/base).
    fn rex(&mut self, w: bool, r: bool, x: bool, b: bool) {
        self.b(
            0x40 | if w { 8 } else { 0 } | if r { 4 } else { 0 }
                | if x { 2 } else { 0 } | if b { 1 } else { 0 },
        );
    }

    /// `opcode /r` with two registers (reg field, rm field).
    fn rr(&mut self, opcode: &[u8], w: bool, p66: bool, reg: u8, rm: u8) {
        if p66 {
            self.b(0x66);
        }
        self.rex(w, reg >= 8, false, rm >= 8);
        self.bytes(opcode);
        self.b(modrm(3, reg, rm));
    }

    /// Register/memory form: `prefix? REX opcode modrm`.
    fn rm_op(&mut self, opcode: &[u8], w: bool, p66: bool, reg: u8, mem: &AsmOp) {
        if p66 {
            self.b(0x66);
        }
        // Emit REX + opcode, then the modrm bytes (modrm_mem
        // would emit REX first, so inline the modrm part here by
        // emitting REX/opcode and calling a modrm-only variant).
        let AsmOp::Mem {
            base,
            index,
            scale,
            disp,
        } = mem
        else {
            unreachable!()
        };
        let r = reg >= 8;
        let x = index.map(|c| c >= 8).unwrap_or(false);
        let b = base.map(|c| c >= 8).unwrap_or(false);
        self.rex(w, r, x, b);
        self.bytes(opcode);
        let need_sib =
            index.is_some() || matches!(base, Some(4) | Some(12));
        match (base, *disp) {
            (None, _) => {
                if need_sib {
                    self.b(modrm(0, reg, 4));
                    let sc = match scale {
                        1 => 0,
                        2 => 1,
                        4 => 2,
                        8 => 3,
                        _ => 0,
                    };
                    let idx = index.map(|c| c & 7).unwrap_or(4);
                    self.b((sc << 6) | (idx << 3) | 5);
                } else {
                    self.b(modrm(0, reg, 5));
                }
                self.u32(*disp as u32);
            }
            (Some(base), disp) => {
                let base7 = base & 7;
                if disp == 0 && base7 != 5 {
                    self.b(modrm(0, reg, if need_sib { 4 } else { base7 }));
                } else if (-128..128).contains(&disp) {
                    self.b(modrm(1, reg, if need_sib { 4 } else { base7 }));
                    self.b(disp as u8);
                } else {
                    self.b(modrm(2, reg, if need_sib { 4 } else { base7 }));
                    self.u32(disp as u32);
                }
                if need_sib {
                    let sc = match scale {
                        1 => 0,
                        2 => 1,
                        4 => 2,
                        8 => 3,
                        _ => 0,
                    };
                    let idx = index.map(|c| c & 7).unwrap_or(4);
                    self.b((sc << 6) | (idx << 3) | base7);
                }
            }
        }
    }

    /// `opcode /ext` with a register operand (group: F7/FF/F6/FE).
    fn group_reg(
        &mut self,
        opcode: &[u8],
        w: bool,
        p66: bool,
        ext: u8,
        reg: u8,
    ) {
        if p66 {
            self.b(0x66);
        }
        self.rex(w, false, false, reg >= 8);
        self.bytes(opcode);
        self.b(modrm(3, ext, reg));
    }

    /// `opcode /ext` with a memory operand.
    fn group_mem(
        &mut self,
        opcode: &[u8],
        w: bool,
        p66: bool,
        ext: u8,
        mem: &AsmOp,
    ) {
        if p66 {
            self.b(0x66);
        }
        let AsmOp::Mem {
            base,
            index,
            scale,
            disp,
        } = mem
        else {
            unreachable!()
        };
        let x = index.map(|c| c >= 8).unwrap_or(false);
        let b = base.map(|c| c >= 8).unwrap_or(false);
        self.rex(w, false, x, b);
        self.bytes(opcode);
        let need_sib =
            index.is_some() || matches!(base, Some(4) | Some(12));
        match (base, *disp) {
            (None, _) => {
                if need_sib {
                    self.b(modrm(0, ext, 4));
                    let sc = match scale {
                        1 => 0,
                        2 => 1,
                        4 => 2,
                        8 => 3,
                        _ => 0,
                    };
                    let idx = index.map(|c| c & 7).unwrap_or(4);
                    self.b((sc << 6) | (idx << 3) | 5);
                } else {
                    self.b(modrm(0, ext, 5));
                }
                self.u32(*disp as u32);
            }
            (Some(base), disp) => {
                let base7 = base & 7;
                if disp == 0 && base7 != 5 {
                    self.b(modrm(0, ext, if need_sib { 4 } else { base7 }));
                } else if (-128..128).contains(&disp) {
                    self.b(modrm(1, ext, if need_sib { 4 } else { base7 }));
                    self.b(disp as u8);
                } else {
                    self.b(modrm(2, ext, if need_sib { 4 } else { base7 }));
                    self.u32(disp as u32);
                }
                if need_sib {
                    let sc = match scale {
                        1 => 0,
                        2 => 1,
                        4 => 2,
                        8 => 3,
                        _ => 0,
                    };
                    let idx = index.map(|c| c & 7).unwrap_or(4);
                    self.b((sc << 6) | (idx << 3) | base7);
                }
            }
        }
    }

    /// Encode one parsed line. `lock` prefixes are only allowed on
    /// the ALU / inc / dec / xchg instructions.
    fn encode_line(&mut self, line: &AsmLine) -> Result<(), String> {
        if let Some(n) = line.label_def {
            self.labels.entry(n).or_default().push(self.out.len());
        }
        if line.mnemonic.is_empty() {
            return Ok(());
        }
        if line.lock {
            match line.mnemonic.as_str() {
                "add" | "sub" | "adc" | "sbb" | "and" | "or" | "xor"
                | "inc" | "dec" | "xchg" => self.b(0xF0),
                _ => {
                    return Err(format!(
                        "instruction '{}' does not accept a `lock` prefix in asm!",
                        line.mnemonic
                    ))
                }
            }
        }
        let m = line.mnemonic.as_str();
        let ops = &line.ops;
        match m {
            "nop" => {
                check_nops(ops, 0)?;
                self.b(0x90);
            }
            "ret" => {
                check_nops(ops, 0)?;
                self.b(0xC3);
            }
            "int3" => {
                check_nops(ops, 0)?;
                self.b(0xCC);
            }
            // `int imm8` (CD ib): the FerOS user-space prelude
            // issues every syscall as `int 128`, so a FerOS
            // package source must assemble in the direct
            // emitter for the on-device compiler (Stage 4).
            "int" => {
                check_nops(ops, 1)?;
                match &ops[0] {
                    AsmOp::Imm(v) if (0..=255).contains(v) => {
                        self.bytes(&[0xCD, *v as u8]);
                    }
                    _ => {
                        return Err(
                            "instruction 'int' needs an immediate operand between 0 and 255"
                                .to_string(),
                        )
                    }
                }
            }
            "hlt" => {
                check_nops(ops, 0)?;
                self.b(0xF4);
            }
            "cli" => {
                check_nops(ops, 0)?;
                self.b(0xFA);
            }
            "sti" => {
                check_nops(ops, 0)?;
                self.b(0xFB);
            }
            "cld" => {
                check_nops(ops, 0)?;
                self.b(0xFC);
            }
            "std" => {
                check_nops(ops, 0)?;
                self.b(0xFD);
            }
            "pause" => {
                check_nops(ops, 0)?;
                self.bytes(&[0xF3, 0x90]);
            }
            "ud2" => {
                check_nops(ops, 0)?;
                self.bytes(&[0x0F, 0x0B]);
            }
            "mfence" => {
                check_nops(ops, 0)?;
                self.bytes(&[0x0F, 0xAE, 0xF0]);
            }
            "lfence" => {
                check_nops(ops, 0)?;
                self.bytes(&[0x0F, 0xAE, 0xE8]);
            }
            "sfence" => {
                check_nops(ops, 0)?;
                self.bytes(&[0x0F, 0xAE, 0xF8]);
            }
            "rdtsc" => {
                check_nops(ops, 0)?;
                self.bytes(&[0x0F, 0x31]);
            }
            "rdmsr" => {
                check_nops(ops, 0)?;
                self.bytes(&[0x0F, 0x32]);
            }
            "wrmsr" => {
                check_nops(ops, 0)?;
                self.bytes(&[0x0F, 0x30]);
            }
            "syscall" => {
                check_nops(ops, 0)?;
                self.bytes(&[0x0F, 0x05]);
            }
            "sysret" => {
                check_nops(ops, 0)?;
                self.bytes(&[0x0F, 0x07]);
            }
            "iretq" => {
                check_nops(ops, 0)?;
                self.bytes(&[0x48, 0xCF]);
            }
            "mov" | "movzbq" | "movsbq" | "movzwq" | "movswq" | "lea"
            | "xchg" => self.encode_mov_family(line)?,
            "add" | "sub" | "adc" | "sbb" | "and" | "or" | "xor"
            | "cmp" | "test" => self.encode_alu(line)?,
            "inc" | "dec" | "neg" | "not" => self.encode_unary(line)?,
            "imul" | "mul" | "div" | "idiv" => self.encode_muldiv(line)?,
            "shl" | "shr" | "sar" | "rol" | "ror" => {
                self.encode_shift(line)?
            }
            "jmp" => self.encode_jmp(line, None)?,
            "je" | "jz" | "jne" | "jnz" | "ja" | "jae" | "jb" | "jbe"
            | "jg" | "jge" | "jl" | "jle" | "jo" | "jno" | "js"
            | "jns" => self.encode_jmp(line, Some(m))?,
            "call" => self.encode_call(line)?,
            "push" | "pop" => self.encode_push_pop(line)?,
            "in" | "out" => self.encode_in_out(line)?,
            "invlpg" => {
                check_nops(ops, 1)?;
                let mem = require_mem(&ops[0], m)?;
                self.group_mem(&[0x0F, 0x01], false, false, 7, mem);
            }
            "lgdt" => {
                check_nops(ops, 1)?;
                let mem = require_mem(&ops[0], m)?;
                self.group_mem(&[0x0F, 0x01], false, false, 2, mem);
            }
            "lidt" => {
                check_nops(ops, 1)?;
                let mem = require_mem(&ops[0], m)?;
                self.group_mem(&[0x0F, 0x01], false, false, 3, mem);
            }
            "ltr" => {
                check_nops(ops, 1)?;
                match &ops[0] {
                    AsmOp::Reg { code, width } => {
                        let w = *width == 64;
                        self.group_reg(
                            &[0x0F, 0x00], w, false, 3, *code,
                        );
                    }
                    AsmOp::Mem { .. } => {
                        self.group_mem(&[0x0F, 0x00], false, false, 3, &ops[0]);
                    }
                    _ => {
                        return Err(format!(
                            "instruction '{m}' needs a register or memory operand"
                        ))
                    }
                }
            }
            _ => return Err(asm_whitelist_err(m)),
        }
        Ok(())
    }

    fn encode_mov_family(&mut self, line: &AsmLine) -> Result<(), String> {
        let m = line.mnemonic.as_str();
        let ops = &line.ops;
        check_nops(ops, 2)?;
        let (dst, src) = (&ops[0], &ops[1]);
        match m {
            "movzbq" | "movsbq" | "movzwq" | "movswq" => {
                let (dcode, dwidth) = require_reg(dst, m)?;
                if dwidth != 64 {
                    return Err(format!(
                        "instruction '{m}' needs a 64-bit destination register"
                    ));
                }
                let opcode: &[u8] = match m {
                    "movzbq" => &[0x0F, 0xB6],
                    "movsbq" => &[0x0F, 0xBE],
                    "movzwq" => &[0x0F, 0xB7],
                    _ => &[0x0F, 0xBF],
                };
                match src {
                    AsmOp::Reg { code, width } => {
                        let want = if m.ends_with("bq") { 8 } else { 16 };
                        if *width != want {
                            return Err(format!(
                                "instruction '{m}' needs a {want}-bit source register"
                            ));
                        }
                        self.rr(opcode, true, false, dcode, *code);
                    }
                    AsmOp::Mem { .. } => {
                        self.rm_op(opcode, true, false, dcode, src);
                    }
                    _ => {
                        return Err(format!(
                            "instruction '{m}' needs a register or memory source"
                        ))
                    }
                }
                return Ok(());
            }
            "lea" => {
                let (dcode, dwidth) = require_reg(dst, m)?;
                let mem = require_mem(src, m)?;
                let w = dwidth == 64;
                let p66 = dwidth == 16;
                self.rm_op(&[0x8D], w, p66, dcode, mem);
                return Ok(());
            }
            "xchg" => {
                match (dst, src) {
                    (
                        AsmOp::Reg { code: d, width: dw },
                        AsmOp::Reg { code: s, width: _ },
                    ) => {
                        if *dw == 8 {
                            self.rr(&[0x86], false, false, *d, *s);
                        } else {
                            let w = *dw == 64;
                            let p66 = *dw == 16;
                            self.rr(&[0x87], w, p66, *d, *s);
                        }
                    }
                    (
                        AsmOp::Reg { code: d, width: dw },
                        AsmOp::Mem { .. },
                    ) => {
                        if *dw == 8 {
                            self.rm_op(&[0x86], false, false, *d, src);
                        } else {
                            let w = *dw == 64;
                            let p66 = *dw == 16;
                            self.rm_op(&[0x87], w, p66, *d, src);
                        }
                    }
                    (
                        AsmOp::Mem { .. },
                        AsmOp::Reg { code: s, width: sw },
                    ) => {
                        if *sw == 8 {
                            self.rm_op(&[0x86], false, false, *s, dst);
                        } else {
                            let w = *sw == 64;
                            let p66 = *sw == 16;
                            self.rm_op(&[0x87], w, p66, *s, dst);
                        }
                    }
                    _ => {
                        return Err(
                            "instruction 'xchg' needs register or memory operands"
                                .to_string(),
                        )
                    }
                }
                return Ok(());
            }
            _ => {}
        }
        // Plain `mov`.
        match (dst, src) {
            // mov reg, reg
            (
                AsmOp::Reg { code: d, width: dw },
                AsmOp::Reg { code: s, width: _ },
            ) => {
                if *dw == 8 {
                    self.rr(&[0x88], false, false, *s, *d);
                } else {
                    let w = *dw == 64;
                    let p66 = *dw == 16;
                    self.rr(&[0x89], w, p66, *s, *d);
                }
            }
            // mov reg, imm
            (AsmOp::Reg { code: d, width: dw }, AsmOp::Imm(v)) => {
                let v = *v;
                match *dw {
                    8 => {
                        self.rex(false, false, false, *d >= 8);
                        self.b(0xB0 + (d & 7));
                        self.b(v as u8);
                    }
                    16 => {
                        self.b(0x66);
                        self.rex(false, false, false, *d >= 8);
                        self.b(0xB8 + (d & 7));
                        self.b(v as u8);
                        self.b((v >> 8) as u8);
                    }
                    32 => {
                        self.rex(false, false, false, *d >= 8);
                        self.b(0xB8 + (d & 7));
                        self.u32(v as u32);
                    }
                    _ => {
                        if v >= i32::MIN as i64 && v <= i32::MAX as i64 {
                            // C7 /0 imm32 (sign-extended).
                            self.rex(true, false, false, *d >= 8);
                            self.b(0xC7);
                            self.b(modrm(3, 0, *d));
                            self.u32(v as u32);
                        } else {
                            self.rex(true, false, false, *d >= 8);
                            self.b(0xB8 + (d & 7));
                            self.u64(v as u64);
                        }
                    }
                }
            }
            // mov reg, mem
            (AsmOp::Reg { code: d, width: dw }, AsmOp::Mem { .. }) => {
                if *dw == 8 {
                    self.rm_op(&[0x8A], false, false, *d, src);
                } else {
                    let w = *dw == 64;
                    let p66 = *dw == 16;
                    self.rm_op(&[0x8B], w, p66, *d, src);
                }
            }
            // mov mem, reg
            (AsmOp::Mem { .. }, AsmOp::Reg { code: s, width: sw }) => {
                if *sw == 8 {
                    self.rm_op(&[0x88], false, false, *s, dst);
                } else {
                    let w = *sw == 64;
                    let p66 = *sw == 16;
                    self.rm_op(&[0x89], w, p66, *s, dst);
                }
            }
            // mov reg, cr / mov cr, reg
            (AsmOp::Reg { code: d, width: dw }, AsmOp::Cr(c)) => {
                if *dw != 64 {
                    return Err(
                        "mov to/from a control register needs a 64-bit register"
                            .to_string(),
                    );
                }
                self.rex(true, false, false, *d >= 8);
                self.bytes(&[0x0F, 0x20]);
                self.b(modrm(3, *c, *d));
            }
            (AsmOp::Cr(c), AsmOp::Reg { code: s, width: sw }) => {
                if *sw != 64 {
                    return Err(
                        "mov to/from a control register needs a 64-bit register"
                            .to_string(),
                    );
                }
                self.rex(true, false, false, *s >= 8);
                self.bytes(&[0x0F, 0x22]);
                self.b(modrm(3, *c, *s));
            }
            _ => {
                return Err(format!(
                    "unsupported operand form for instruction 'mov'"
                ))
            }
        }
        Ok(())
    }

    fn encode_alu(&mut self, line: &AsmLine) -> Result<(), String> {
        let m = line.mnemonic.as_str();
        let ops = &line.ops;
        check_nops(ops, 2)?;
        let (dst, src) = (&ops[0], &ops[1]);
        // (opcode32 reg/reg, opcode8, /ext, is_test)
        let (op32, op8, ext, is_test) = match m {
            "add" => (0x01u8, 0x00u8, 0u8, false),
            "sub" => (0x29, 0x28, 5, false),
            "adc" => (0x11, 0x10, 2, false),
            "sbb" => (0x19, 0x18, 3, false),
            "and" => (0x21, 0x20, 4, false),
            "or" => (0x09, 0x08, 1, false),
            "xor" => (0x31, 0x30, 6, false),
            "cmp" => (0x39, 0x38, 7, false),
            "test" => (0x85, 0x84, 0, true),
            _ => unreachable!(),
        };
        match (dst, src) {
            // reg, reg
            (
                AsmOp::Reg { code: d, width: dw },
                AsmOp::Reg { code: s, width: _ },
            ) => {
                if *dw == 8 {
                    self.rr(&[op8], false, false, *s, *d);
                } else {
                    let w = *dw == 64;
                    let p66 = *dw == 16;
                    self.rr(&[op32], w, p66, *s, *d);
                }
            }
            // reg, mem  (add rax, [mem] = 03 /r)
            (AsmOp::Reg { code: d, width: dw }, AsmOp::Mem { .. }) => {
                let load_op: u8 = match m {
                    "add" => 0x03,
                    "sub" => 0x2B,
                    "adc" => 0x13,
                    "sbb" => 0x1B,
                    "and" => 0x23,
                    "or" => 0x0B,
                    "xor" => 0x33,
                    "cmp" => 0x3B,
                    "test" => 0x85,
                    _ => unreachable!(),
                };
                if *dw == 8 {
                    let load_op8: u8 = match m {
                        "add" => 0x02,
                        "sub" => 0x2A,
                        "adc" => 0x12,
                        "sbb" => 0x1A,
                        "and" => 0x22,
                        "or" => 0x0A,
                        "xor" => 0x32,
                        "cmp" => 0x3A,
                        "test" => 0x84,
                        _ => unreachable!(),
                    };
                    self.rm_op(&[load_op8], false, false, *d, src);
                } else {
                    let w = *dw == 64;
                    let p66 = *dw == 16;
                    self.rm_op(&[load_op], w, p66, *d, src);
                }
            }
            // mem, reg
            (AsmOp::Mem { .. }, AsmOp::Reg { code: s, width: sw }) => {
                if *sw == 8 {
                    self.rm_op(&[op8], false, false, *s, dst);
                } else {
                    let w = *sw == 64;
                    let p66 = *sw == 16;
                    self.rm_op(&[op32], w, p66, *s, dst);
                }
            }
            // reg, imm
            (AsmOp::Reg { code: d, width: dw }, AsmOp::Imm(v)) => {
                let v = *v;
                if is_test {
                    if *dw == 8 {
                        self.group_reg(&[0xF6], false, false, 0, *d);
                        self.b(v as u8);
                    } else {
                        let w = *dw == 64;
                        let p66 = *dw == 16;
                        if *dw == 64 {
                            self.group_reg(&[0xF7], w, p66, 0, *d);
                            self.u32(v as u32);
                        } else if *dw == 32 {
                            self.group_reg(&[0xF7], false, false, 0, *d);
                            self.u32(v as u32);
                        } else {
                            self.group_reg(&[0xF7], false, true, 0, *d);
                            self.b(v as u8);
                            self.b((v >> 8) as u8);
                        }
                    }
                    return Ok(());
                }
                if *dw == 8 {
                    self.group_reg(&[0x80], false, false, ext, *d);
                    self.b(v as u8);
                } else if (-128..128).contains(&v) {
                    let w = *dw == 64;
                    let p66 = *dw == 16;
                    self.group_reg(&[0x83], w, p66, ext, *d);
                    self.b(v as u8);
                } else {
                    let w = *dw == 64;
                    let p66 = *dw == 16;
                    self.group_reg(&[0x81], w, p66, ext, *d);
                    if *dw == 16 {
                        self.b(v as u8);
                        self.b((v >> 8) as u8);
                    } else {
                        self.u32(v as u32);
                    }
                }
            }
            // mem, imm
            (AsmOp::Mem { .. }, AsmOp::Imm(v)) => {
                // The width is ambiguous for a bare memory
                // destination; default to 32-bit.
                let v = *v;
                if is_test {
                    self.group_mem(&[0xF7], false, false, 0, dst);
                    self.u32(v as u32);
                    return Ok(());
                }
                if (-128..128).contains(&v) {
                    self.group_mem(&[0x83], false, false, ext, dst);
                    self.b(v as u8);
                } else {
                    self.group_mem(&[0x81], false, false, ext, dst);
                    self.u32(v as u32);
                }
            }
            _ => {
                return Err(format!(
                    "unsupported operand form for instruction '{m}'"
                ))
            }
        }
        Ok(())
    }

    fn encode_unary(&mut self, line: &AsmLine) -> Result<(), String> {
        let m = line.mnemonic.as_str();
        let ops = &line.ops;
        check_nops(ops, 1)?;
        let ext = match m {
            "inc" => 0u8,
            "dec" => 1,
            "neg" => 3,
            "not" => 2,
            _ => unreachable!(),
        };
        let (opcode, opcode8): (&[u8], &[u8]) = match m {
            "inc" | "dec" => (&[0xFF], &[0xFE]),
            _ => (&[0xF7], &[0xF6]),
        };
        match &ops[0] {
            AsmOp::Reg { code, width } => {
                if *width == 8 {
                    self.group_reg(opcode8, false, false, ext, *code);
                } else {
                    let w = *width == 64;
                    let p66 = *width == 16;
                    self.group_reg(opcode, w, p66, ext, *code);
                }
            }
            AsmOp::Mem { .. } => {
                // Default to 64-bit for a bare memory operand.
                self.group_mem(opcode, true, false, ext, &ops[0]);
            }
            _ => {
                return Err(format!(
                    "instruction '{m}' needs a register or memory operand"
                ))
            }
        }
        Ok(())
    }

    fn encode_muldiv(&mut self, line: &AsmLine) -> Result<(), String> {
        let m = line.mnemonic.as_str();
        let ops = &line.ops;
        match m {
            "imul" => {
                match ops.len() {
                    2 => {
                        let (dst, src) = (&ops[0], &ops[1]);
                        // `imul reg, imm` is the 3-operand form
                        // with the destination as its own source.
                        if let (
                            AsmOp::Reg { code: d, width: dw },
                            AsmOp::Imm(v),
                        ) = (dst, src)
                        {
                            let w = *dw == 64;
                            let p66 = *dw == 16;
                            if (-128..128).contains(v) {
                                self.rr(&[0x6B], w, p66, *d, *d);
                                self.b(*v as u8);
                            } else {
                                self.rr(&[0x69], w, p66, *d, *d);
                                self.u32(*v as u32);
                            }
                            return Ok(());
                        }
                        match (dst, src) {
                            (
                                AsmOp::Reg { code: d, width: dw },
                                AsmOp::Reg { code: s, width: _ },
                            ) => {
                                let w = *dw == 64;
                                let p66 = *dw == 16;
                                self.rr(&[0x0F, 0xAF], w, p66, *d, *s);
                            }
                            (
                                AsmOp::Reg { code: d, width: dw },
                                AsmOp::Mem { .. },
                            ) => {
                                let w = *dw == 64;
                                let p66 = *dw == 16;
                                self.rm_op(
                                    &[0x0F, 0xAF], w, p66, *d, src,
                                );
                            }
                            _ => {
                                return Err(
                                    "instruction 'imul' needs two registers or a register and memory"
                                        .to_string(),
                                )
                            }
                        }
                    }
                    3 => {
                        let (dst, src, imm) = (&ops[0], &ops[1], &ops[2]);
                        let (dcode, dwidth) = require_reg(dst, m)?;
                        let AsmOp::Imm(v) = imm else {
                            return Err(
                                "the third operand of 'imul' must be an immediate"
                                    .to_string(),
                            );
                        };
                        let v = *v;
                        match src {
                            AsmOp::Reg { code: s, .. } => {
                                let w = dwidth == 64;
                                let p66 = dwidth == 16;
                                if (-128..128).contains(&v) {
                                    self.rr(
                                        &[0x6B], w, p66, dcode, *s,
                                    );
                                    self.b(v as u8);
                                } else {
                                    self.rr(
                                        &[0x69], w, p66, dcode, *s,
                                    );
                                    self.u32(v as u32);
                                }
                            }
                            AsmOp::Mem { .. } => {
                                let w = dwidth == 64;
                                let p66 = dwidth == 16;
                                if (-128..128).contains(&v) {
                                    self.rm_op(
                                        &[0x6B], w, p66, dcode, src,
                                    );
                                    self.b(v as u8);
                                } else {
                                    self.rm_op(
                                        &[0x69], w, p66, dcode, src,
                                    );
                                    self.u32(v as u32);
                                }
                            }
                            _ => {
                                return Err(
                                    "instruction 'imul' needs a register or memory second operand"
                                        .to_string(),
                                )
                            }
                        }
                    }
                    _ => {
                        return Err(
                            "instruction 'imul' takes 2 or 3 operands"
                                .to_string(),
                        )
                    }
                }
            }
            "mul" | "div" | "idiv" => {
                check_nops(ops, 1)?;
                let ext = match m {
                    "mul" => 4u8,
                    "div" => 6,
                    _ => 7,
                };
                match &ops[0] {
                    AsmOp::Reg { code, width } => {
                        if *width == 8 {
                            self.group_reg(&[0xF6], false, false, ext, *code);
                        } else {
                            let w = *width == 64;
                            let p66 = *width == 16;
                            self.group_reg(&[0xF7], w, p66, ext, *code);
                        }
                    }
                    AsmOp::Mem { .. } => {
                        self.group_mem(&[0xF7], true, false, ext, &ops[0]);
                    }
                    _ => {
                        return Err(format!(
                            "instruction '{m}' needs a register or memory operand"
                        ))
                    }
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn encode_shift(&mut self, line: &AsmLine) -> Result<(), String> {
        let m = line.mnemonic.as_str();
        let ops = &line.ops;
        check_nops(ops, 2)?;
        let ext = match m {
            "rol" => 0u8,
            "ror" => 1,
            "shl" => 4,
            "shr" => 5,
            "sar" => 7,
            _ => unreachable!(),
        };
        let (dst, cnt) = (&ops[0], &ops[1]);
        let by_cl = matches!(cnt, AsmOp::Reg { code: 1, width: 8 });
        match dst {
            AsmOp::Reg { code, width } => {
                if *width == 8 {
                    if by_cl {
                        self.group_reg(&[0xD2], false, false, ext, *code);
                    } else if let AsmOp::Imm(v) = cnt {
                        self.group_reg(&[0xC0], false, false, ext, *code);
                        self.b(*v as u8);
                    } else {
                        return Err(format!(
                            "instruction '{m}' takes an immediate or `cl` as its second operand"
                        ));
                    }
                } else {
                    let w = *width == 64;
                    let p66 = *width == 16;
                    if by_cl {
                        self.group_reg(&[0xD3], w, p66, ext, *code);
                    } else if let AsmOp::Imm(v) = cnt {
                        self.group_reg(&[0xC1], w, p66, ext, *code);
                        self.b(*v as u8);
                    } else {
                        return Err(format!(
                            "instruction '{m}' takes an immediate or `cl` as its second operand"
                        ));
                    }
                }
            }
            AsmOp::Mem { .. } => {
                if by_cl {
                    self.group_mem(&[0xD3], true, false, ext, dst);
                } else if let AsmOp::Imm(v) = cnt {
                    self.group_mem(&[0xC1], true, false, ext, dst);
                    self.b(*v as u8);
                } else {
                    return Err(format!(
                        "instruction '{m}' takes an immediate or `cl` as its second operand"
                    ));
                }
            }
            _ => {
                return Err(format!(
                    "instruction '{m}' needs a register or memory destination"
                ))
            }
        }
        Ok(())
    }

    fn encode_jmp(
        &mut self,
        line: &AsmLine,
        cc: Option<&str>,
    ) -> Result<(), String> {
        let ops = &line.ops;
        check_nops(ops, 1)?;
        match &ops[0] {
            AsmOp::Label { num, forward } => {
                let cc_byte = match cc {
                    None => None,
                    Some("je") | Some("jz") => Some(0x84u8),
                    Some("jne") | Some("jnz") => Some(0x85),
                    Some("ja") => Some(0x87),
                    Some("jae") => Some(0x83),
                    Some("jb") => Some(0x82),
                    Some("jbe") => Some(0x86),
                    Some("jg") => Some(0x8F),
                    Some("jge") => Some(0x8D),
                    Some("jl") => Some(0x8C),
                    Some("jle") => Some(0x8E),
                    Some("jo") => Some(0x80),
                    Some("jno") => Some(0x81),
                    Some("js") => Some(0x88),
                    Some("jns") => Some(0x89),
                    _ => unreachable!(),
                };
                match cc_byte {
                    None => {
                        self.b(0xE9);
                    }
                    Some(c) => {
                        self.bytes(&[0x0F, c]);
                    }
                }
                self.fixups.push(AsmFixup {
                    pos: self.out.len(),
                    label: *num,
                    forward: *forward,
                });
                self.u32(0);
            }
            AsmOp::Reg { code, .. } => {
                if cc.is_some() {
                    return Err(
                        "a conditional jump needs a label, not a register"
                            .to_string(),
                    );
                }
                // jmp reg: FF /4.
                self.group_reg(&[0xFF], false, false, 4, *code);
            }
            AsmOp::Mem { .. } => {
                if cc.is_some() {
                    return Err(
                        "a conditional jump needs a label, not a memory operand"
                            .to_string(),
                    );
                }
                self.group_mem(&[0xFF], false, false, 4, &ops[0]);
            }
            _ => {
                return Err(
                    "a jump needs a local label (`1f`/`1b`), a register or a memory operand"
                        .to_string(),
                )
            }
        }
        Ok(())
    }

    fn encode_call(&mut self, line: &AsmLine) -> Result<(), String> {
        let ops = &line.ops;
        check_nops(ops, 1)?;
        match &ops[0] {
            AsmOp::Label { num, forward } => {
                self.b(0xE8);
                self.fixups.push(AsmFixup {
                    pos: self.out.len(),
                    label: *num,
                    forward: *forward,
                });
                self.u32(0);
            }
            AsmOp::Reg { code, .. } => {
                self.group_reg(&[0xFF], false, false, 2, *code);
            }
            AsmOp::Mem { .. } => {
                self.group_mem(&[0xFF], false, false, 2, &ops[0]);
            }
            _ => {
                return Err(
                    "a call needs a local label (`1f`/`1b`), a register or a memory operand"
                        .to_string(),
                )
            }
        }
        Ok(())
    }

    fn encode_push_pop(&mut self, line: &AsmLine) -> Result<(), String> {
        let m = line.mnemonic.as_str();
        let ops = &line.ops;
        check_nops(ops, 1)?;
        let is_push = m == "push";
        match &ops[0] {
            AsmOp::Reg { code, width } => {
                if *width != 64 {
                    return Err(format!(
                        "instruction '{m}' needs a 64-bit register"
                    ));
                }
                if *code >= 8 {
                    self.b(0x41);
                }
                self.b(if is_push { 0x50 } else { 0x58 } + (code & 7));
            }
            AsmOp::Mem { .. } => {
                // push/pop mem: FF /6 /0 (64-bit operand).
                self.group_mem(
                    &[0xFF],
                    true,
                    false,
                    if is_push { 6 } else { 0 },
                    &ops[0],
                );
            }
            AsmOp::Imm(v) => {
                if !is_push {
                    return Err(
                        "instruction 'pop' does not take an immediate".to_string(),
                    );
                }
                if (-128..128).contains(v) {
                    self.b(0x6A);
                    self.b(*v as u8);
                } else {
                    self.b(0x68);
                    self.u32(*v as u32);
                }
            }
            _ => {
                return Err(format!(
                    "instruction '{m}' needs a register, memory or (push) immediate operand"
                ))
            }
        }
        Ok(())
    }

    fn encode_in_out(&mut self, line: &AsmLine) -> Result<(), String> {
        let m = line.mnemonic.as_str();
        let ops = &line.ops;
        check_nops(ops, 2)?;
        let (a, b) = (&ops[0], &ops[1]);
        // `in al, dx` / `in ax, dx` / `in eax, dx` and immediates;
        // `out dx, al` / `out dx, ax` / `out dx, eax` and immediates.
        let reg_is_dx = |op: &AsmOp| {
            matches!(op, AsmOp::Reg { code: 2, width: 16 })
        };
        if m == "in" {
            let width = match a {
                AsmOp::Reg { code: 0, width } => *width,
                _ => {
                    return Err(
                        "instruction 'in' needs `al`, `ax` or `eax` as its first operand"
                            .to_string(),
                    )
                }
            };
            if reg_is_dx(b) {
                match width {
                    8 => self.b(0xEC),
                    16 => {
                        self.bytes(&[0x66, 0xED]);
                    }
                    _ => self.b(0xED),
                }
            } else if let AsmOp::Imm(v) = b {
                if !(0..=255).contains(v) {
                    return Err(
                        "the port of 'in' must fit in 8 bits".to_string()
                    );
                }
                match width {
                    8 => {
                        self.b(0xE4);
                        self.b(*v as u8);
                    }
                    16 => {
                        self.bytes(&[0x66, 0xE5]);
                        self.b(*v as u8);
                    }
                    _ => {
                        self.b(0xE5);
                        self.b(*v as u8);
                    }
                }
            } else {
                return Err(
                    "instruction 'in' needs `dx` or an 8-bit port as its second operand"
                        .to_string(),
                );
            }
        } else {
            let width = match b {
                AsmOp::Reg { code: 0, width } => *width,
                _ => {
                    return Err(
                        "instruction 'out' needs `al`, `ax` or `eax` as its second operand"
                            .to_string(),
                    )
                }
            };
            if reg_is_dx(a) {
                match width {
                    8 => self.b(0xEE),
                    16 => {
                        self.bytes(&[0x66, 0xEF]);
                    }
                    _ => self.b(0xEF),
                }
            } else if let AsmOp::Imm(v) = a {
                if !(0..=255).contains(v) {
                    return Err(
                        "the port of 'out' must fit in 8 bits".to_string()
                    );
                }
                match width {
                    8 => {
                        self.b(0xE6);
                        self.b(*v as u8);
                    }
                    16 => {
                        self.bytes(&[0x66, 0xE7]);
                        self.b(*v as u8);
                    }
                    _ => {
                        self.b(0xE7);
                        self.b(*v as u8);
                    }
                }
            } else {
                return Err(
                    "instruction 'out' needs `dx` or an 8-bit port as its first operand"
                        .to_string(),
                );
            }
        }
        Ok(())
    }

    /// Encode a whole template (lines separated by `;` or newlines)
    /// and resolve its local labels. Returns the encoded bytes.
    fn encode_template(&mut self, template: &str) -> Result<Vec<u8>, String> {
        let text = template.replace('\n', ";");
        // A template may itself contain `;` inside a string? No —
        // templates are instruction lines only.
        for chunk in text.split(';') {
            let Some(line) = parse_asm_line(chunk)? else {
                continue;
            };
            self.encode_line(&line)?;
        }
        // Resolve local-label fixups.
        for fix in &self.fixups {
            let defs = self.labels.get(&fix.label).ok_or_else(|| {
                format!(
                    "asm! jumps to label {} which is never defined",
                    fix.label
                )
            })?;
            let target = if fix.forward {
                // The next definition after the fixup.
                defs.iter()
                    .copied()
                    .find(|d| *d > fix.pos)
                    .ok_or_else(|| {
                        format!(
                            "asm! jumps to label {}f which is never defined after the jump",
                            fix.label
                        )
                    })?
            } else {
                defs.iter()
                    .copied()
                    .rev()
                    .find(|d| *d < fix.pos)
                    .ok_or_else(|| {
                        format!(
                            "asm! jumps to label {}b which is never defined before the jump",
                            fix.label
                        )
                    })?
            };
            let rel = target as i64 - (fix.pos as i64 + 4);
            if !(-2_147_483_648..2_147_483_648).contains(&rel) {
                return Err("asm! jump target is out of range".to_string());
            }
            let rel = rel as i32 as u32;
            self.out[fix.pos..fix.pos + 4]
                .copy_from_slice(&rel.to_le_bytes());
        }
        Ok(std::mem::take(&mut self.out))
    }
}

fn check_nops(ops: &[AsmOp], n: usize) -> Result<(), String> {
    if ops.len() != n {
        return Err(format!(
            "this asm! instruction takes {n} operand(s), got {}",
            ops.len()
        ));
    }
    Ok(())
}

fn require_reg(op: &AsmOp, m: &str) -> Result<(u8, u8), String> {
    match op {
        AsmOp::Reg { code, width } => Ok((*code, *width)),
        _ => Err(format!("instruction '{m}' needs a register operand")),
    }
}

fn require_mem<'a>(op: &'a AsmOp, m: &str) -> Result<&'a AsmOp, String> {
    match op {
        AsmOp::Mem { .. } => Ok(op),
        _ => Err(format!("instruction '{m}' needs a memory operand")),
    }
}

impl Emitter {
    /// `[base]` ModRM: rsp/r12 need a SIB byte, rbp/r13 need a disp8 of 0.
    fn modrm_indirect(&mut self, reg: u8, base: u8) {
        if (base & 7) == 5 {
            self.b(modrm(1, reg, base));
            self.b(0);
        } else {
            self.b(modrm(0, reg, base));
            if (base & 7) == 4 {
                self.b(0x24);
            }
        }
    }

    /// v3.1.0: load `width` bits from the memory at the address in
    /// `addr_reg` into `dest_reg`.
    fn load_mem_to_reg(
        &mut self,
        addr_reg: u8,
        dest_reg: u8,
        width: u8,
    ) {
        match width {
            8 => self.mem_base(&[0x8A], dest_reg, addr_reg, 0),
            16 => {
                self.b(0x66);
                self.mem_base(&[0x8B], dest_reg, addr_reg, 0);
            }
            32 => {
                self.b(rex(false, dest_reg >= 8, addr_reg >= 8));
                self.b(0x8B);
                self.modrm_indirect(dest_reg, addr_reg);
            }
            _ => self.mem_base(&[0x8B], dest_reg, addr_reg, 0),
        }
    }

    /// v3.1.0: store the low `width` bits of `src_reg` to the memory
    /// at the address in `addr_reg` (extended registers allowed).
    fn store_reg_to_mem(
        &mut self,
        addr_reg: u8,
        src_reg: u8,
        width: u8,
    ) {
        match width {
            8 => {
                self.b(rex(false, src_reg >= 8, addr_reg >= 8));
                self.b(0x88);
                self.modrm_indirect(src_reg, addr_reg);
            }
            16 => {
                self.b(0x66);
                self.b(rex(false, src_reg >= 8, addr_reg >= 8));
                self.b(0x89);
                self.modrm_indirect(src_reg, addr_reg);
            }
            32 => {
                self.b(rex(false, src_reg >= 8, addr_reg >= 8));
                self.b(0x89);
                self.modrm_indirect(src_reg, addr_reg);
            }
            _ => {
                self.b(rex(true, src_reg >= 8, addr_reg >= 8));
                self.b(0x89);
                self.modrm_indirect(src_reg, addr_reg);
            }
        }
    }

    /// v3.1.0: move a register value into another register
    /// (`mov dst, src`, Intel order).
    fn mov_reg_to_reg(&mut self, dst: u8, src: u8, width: u8) {
        // `mov dst, src` (opcode 88/89, reg field = src).
        match width {
            8 => {
                self.b(rex(false, src >= 8, dst >= 8));
                self.b(0x88);
                self.b(modrm(3, src, dst));
            }
            16 => {
                self.b(0x66);
                self.b(rex(false, src >= 8, dst >= 8));
                self.b(0x89);
                self.b(modrm(3, src, dst));
            }
            32 => {
                self.b(rex(false, src >= 8, dst >= 8));
                self.b(0x89);
                self.b(modrm(3, src, dst));
            }
            _ => {
                self.b(rex(true, src >= 8, dst >= 8));
                self.b(0x89);
                self.b(modrm(3, src, dst));
            }
        }
    }

    /// v3.1.0: emit one `asm!` block (docs/design/V3.1.md §5). Operand values are
    /// moved into their registers first, the template is encoded
    /// with the whitelist encoder, then `out`/`inout` values are
    /// stored back through their place addresses.
    ///
    /// Spill rule (§5.4): locals always live in stack slots in this
    /// emitter, so no spill is needed around the block.
    fn emit_asm_block(
        &mut self,
        template: &str,
        operands: &[AsmIrOperand],
        _options: &[String],
    ) -> Result<(), String> {
        // Resolve each operand to a register (name, code, width).
        struct OpReg {
            code: u8,
            width: u8,
            subst: String,
        }
        let pool: [u8; 8] = [RAX, RCX, RDX, RBX, RSI, RDI, R8, R9];
        let mut used_codes: Vec<u8> = Vec::new();
        let mut regs: Vec<Option<OpReg>> = Vec::with_capacity(operands.len());
        for op in operands {
            match op.kind {
                AsmIrOpKind::Const => regs.push(None),
                _ => {
                    if let Some(name) = &op.reg {
                        let (code, width) =
                            asm_reg_name(&name.to_ascii_lowercase())
                                .ok_or_else(|| {
                                    format!(
                                        "asm! uses unknown register '{name}'"
                                    )
                                })?;
                        if code == RSP {
                            // `rsp`/`rip` are rejected by the type
                            // checker; this is defence in depth.
                            return Err(
                                "asm! may not use rsp or rip as an operand register"
                                    .to_string(),
                            );
                        }
                        used_codes.push(code);
                        regs.push(Some(OpReg {
                            code,
                            width,
                            subst: name.clone(),
                        }));
                    } else {
                        let code = pool
                            .iter()
                            .copied()
                            .find(|c| !used_codes.contains(c))
                            .ok_or_else(|| {
                                "asm! needs more registers than are available"
                                    .to_string()
                            })?;
                        used_codes.push(code);
                        regs.push(Some(OpReg {
                            code,
                            width: 64,
                            subst: asm_reg64_name(code).to_string(),
                        }));
                    }
                }
            }
        }
        // Scratch registers for the out-stores: two registers no
        // operand uses (never rsp/rbp).
        // Never RBX/R12-R15: the register allocator keeps the caller's
        // temps there and an asm fn (no plan, no prologue save) would
        // clobber them for good.
        let scratch: Vec<u8> = [R10, 11, RAX, RCX, RDX, RSI, RDI, R8, R9]
            .iter()
            .copied()
            .filter(|c| !used_codes.contains(c))
            .take(2)
            .collect();
        let (scratch_addr, scratch_val) = match scratch.as_slice() {
            [a, v, ..] => (*a, *v),
            _ => {
                return Err(
                    "asm! needs more registers than are available".to_string()
                )
            }
        };
        // An auto-picked RBX is callee-saved and may hold a caller temp.
        let saves_rbx = operands.iter().zip(regs.iter()).any(|(op, r)| {
            op.reg.is_none() && r.as_ref().map_or(false, |r| r.code == RBX)
        });
        if saves_rbx {
            self.code.push(0x53); // push rbx
        }
        // Move `in` / `inout` values into their registers.
        for (op, reg) in operands.iter().zip(regs.iter()) {
            let Some(reg) = reg else { continue };
            match op.kind {
                AsmIrOpKind::In => {
                    self.mov_slot_to_reg(op.temp, reg.code);
                }
                AsmIrOpKind::InOut => {
                    self.mov_slot_to_reg(op.temp, scratch_addr);
                    self.load_mem_to_reg(
                        scratch_addr,
                        reg.code,
                        reg.width,
                    );
                }
                _ => {}
            }
        }
        // Substitute placeholders and encode the template.
        let mut subst: Vec<String> = Vec::with_capacity(operands.len());
        for (op, reg) in operands.iter().zip(regs.iter()) {
            match op.kind {
                AsmIrOpKind::Const => {
                    subst.push(op.const_val.to_string());
                }
                _ => {
                    subst.push(reg.as_ref().unwrap().subst.clone());
                }
            }
        }
        let text = substitute_asm_placeholders(template, &subst)?;
        let mut enc = AsmEncoder::new();
        let bytes = enc.encode_template(&text)?;
        self.code.extend_from_slice(&bytes);
        // Store `out` / `inout` values back through their places.
        for (op, reg) in operands.iter().zip(regs.iter()) {
            let Some(reg) = reg else { continue };
            if !matches!(
                op.kind,
                AsmIrOpKind::Out | AsmIrOpKind::InOut
            ) {
                continue;
            }
            // Copy the register value aside first (the address
            // load must not clobber it).
            self.mov_reg_to_reg(scratch_val, reg.code, reg.width);
            self.mov_slot_to_reg(op.temp, scratch_addr);
            self.store_reg_to_mem(scratch_addr, scratch_val, reg.width);
        }
        if saves_rbx {
            self.code.push(0x5B); // pop rbx
        }
        Ok(())
    }
}

// ---------- v3.1.0 freestanding mode (docs/design/V3.1.md §1, §6) ----------
//
// A freestanding ELF64: one PT_LOAD segment (RWE), sections
// `.text` / `.rodata` / `.data` / `.bss` (NOBITS) plus `.symtab`,
// `.strtab`, `.shstrtab`; no INTERP, no dynamic section. The
// runtime is the OS-free subset: a bump allocator, panic-to-halt,
// a generated `_start` (or `kernel_main` as the entry point), and
// the `__ferra_boot_info` / `__ferra_panic_info` slots in `.data`.

/// v3.1.0: options for a freestanding build.
#[derive(Debug, Clone)]
pub struct FreestandingOpts {
    /// `.text` load address (default `0x100000`; a linker script
    /// may override it).
    pub text_base: u64,
    /// `--boot multiboot2`: emit the Multiboot2 header.
    pub multiboot: bool,
    /// Heap size in bytes (default 16 MiB).
    pub heap_size: u64,
    /// Stack reservation in `.bss`, in bytes (default 64 KiB).
    pub stack_size: u64,
    /// `ENTRY(...)` from a linker script, if any.
    pub entry: Option<String>,
    /// `__ferra_heap_start = <addr>` from a linker script, if any
    /// (default: the end of the `.bss` stack reservation).
    pub heap_start: Option<u64>,
}

impl Default for FreestandingOpts {
    fn default() -> Self {
        FreestandingOpts {
            text_base: 0x100000,
            multiboot: false,
            heap_size: 16 * 1024 * 1024,
            stack_size: 64 * 1024,
            entry: None,
            heap_start: None,
        }
    }
}

/// v3.1.0: emit a freestanding ELF64 for a lowered program.
pub fn emit_freestanding(
    prog: &IrProgram,
    opts: &FreestandingOpts,
) -> Result<Vec<u8>, String> {
    let mut e = Emitter::new_for(OsTarget::Freestanding);
    let entry = e.emit_program_freestanding(prog, opts)?;
    e.finish_freestanding(prog, opts, &entry)
}

impl Emitter {
    fn is_freestanding(&self) -> bool {
        self.target == OsTarget::Freestanding
    }

    /// v3.1.0: `movabs $symbol, %reg` — the 8-byte immediate is an
    /// absolute-symbol fixup, patched in `finish_freestanding`
    /// from `abs_syms`.
    fn movabs_sym(&mut self, reg: u8, symbol: &str) {
        if reg >= 8 {
            self.b(0x49);
        } else {
            self.b(0x48);
        }
        self.b(0xB8 + (reg & 7));
        self.abs_fixups.push((self.code.len(), symbol.to_string()));
        self.u64(0);
    }

    /// v3.1.0: the halt loop (`hlt; jmp .` — docs/design/V3.1.md §6.5).
    fn emit_halt(&mut self) {
        self.bytes(&[0xF4, 0xEB, 0xFE]);
    }

    /// v3.1.0: record the panic message (msg ptr in `%rdi`, len in
    /// `%rsi`) into `__ferra_panic_info` and halt. Layout
    /// (docs/design/V3.1.md §6.5): `msg_ptr: u64, msg_len: u64, file_ptr: u64,
    /// line: u32, col: u32` — 32 bytes in `.data`.
    fn emit_panic_halt(&mut self) {
        self.sym("ferra_panic_halt");
        self.lea_rip(RAX, "__ferra_panic_info");
        self.mem_base(&[0x89], RDI, RAX, 0); // mov %rdi, (%rax)
        self.mem_base(&[0x89], RSI, RAX, 8); // mov %rsi, 8(%rax)
        // file_ptr/line/col stay zero (the `.data` slot is
        // zero-initialised; only msg_ptr/msg_len are written).
        self.emit_halt();
    }

    /// v3.1.0: a named panic that records a fixed `.rodata` message
    /// and halts (the freestanding replacement for `emit_panic`).
    fn emit_panic_halt_msg(
        &mut self,
        sym: &'static str,
        data: &'static str,
        len: usize,
    ) {
        self.sym(sym);
        self.lea_rip(RDI, data);
        self.mov_imm32_reg(RSI, len as u32);
        self.jmp_code("ferra_panic_halt");
    }

    /// v3.1.0: `ferra_oom` — out of memory: record the fixed marker
    /// and halt (the §9.2 test-exit port is NOT written on OOM).
    fn emit_oom(&mut self) {
        self.sym("ferra_oom");
        self.lea_rip(RDI, ".Lferra_oom");
        // "out of memory" without the trailing newline.
        self.mov_imm32_reg(RSI, 13);
        self.jmp_code("ferra_panic_halt");
    }

    /// v3.1.0: `ferra_boot_info() -> usize` — the saved Multiboot2
    /// info pointer, or 0 with no boot method (docs/design/V3.1.md §6.2).
    fn emit_boot_info(&mut self) {
        self.sym("ferra_boot_info");
        self.load_rip(RAX, "__ferra_boot_info");
        self.ret();
    }

    /// Allocator v2 freestanding variant
    /// (docs/design/ALLOC-V2.md): size-class free lists +
    /// quarantine over the heap bump region, no lock
    /// (single-threaded), OOM halts via `ferra_oom`.
    fn emit_alloc_bump(&mut self) {
        self.sym("ferra_alloc");
        self.push_reg(RBX);
        self.push_reg(R12);
        self.push_reg(R13);
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax
        self.imm8_reg(0, RAX, 15);
        self.imm8_reg(4, RAX, 0xF8); // total, 8-aligned
        self.imm8_reg(7, RAX, 16);
        self.jcc_local(CC_JAE, "fa_sz");
        self.mov_imm32_reg(RAX, 16);
        self.local("fa_sz");
        self.rr(&[0x89], RAX, RBX); // total needed
        self.emit_alloc_class("fa_clsbig", "fa_clsdone");
        self.rr(&[0x89], RCX, R12); // class
        self.local("fa_class");
        self.cmp_imm32_reg(R12, 640);
        self.jcc_local(CC_JAE, "fa_bump");
        self.lea_rip(RDX, "ferra_buckets");
        self.lea_index(RDX, RDX, R12, 8);
        self.mem_base(&[0x8B], RSI, RDX, 0); // node
        self.mov_imm32_reg(R9, 64); // scan cap
        self.local("fa_scan");
        self.rr(&[0x85], RSI, RSI);
        self.jcc_local(CC_JE, "fa_next");
        self.mem_base(&[0x8B], RAX, RSI, 0);
        self.bit_imm(6, RAX, 63);
        self.rr(&[0x39], RBX, RAX); // cmp %rbx, %rax
        self.jcc_local(CC_JAE, "fa_found");
        self.reg_op(&[0xFF], 1, R9); // dec %r9
        self.jcc_local(CC_JE, "fa_next");
        self.mem_base(&[0x8D], RDX, RSI, 8);
        self.mem_base(&[0x8B], RSI, RDX, 0);
        self.jmp_local("fa_scan");
        self.local("fa_next");
        self.reg_op(&[0xFF], 0, R12); // inc %r12
        self.jmp_local("fa_class");
        self.local("fa_found");
        self.mem_base(&[0x8B], RCX, RSI, 8);
        self.mem_base(&[0x89], RCX, RDX, 0); // unlink
        self.mem_base(&[0x8B], RAX, RSI, 0);
        self.bit_imm(6, RAX, 63);
        self.rr(&[0x89], RAX, R13);
        self.rr(&[0x29], RBX, R13); // remainder
        self.imm8_reg(7, R13, 32);
        self.jcc_local(CC_JB, "fa_whole");
        self.mem_base(&[0x89], RBX, RSI, 0);
        self.lea_index(RDI, RSI, RBX, 1); // remainder base
        self.rr(&[0x89], R13, RAX);
        self.rr(&[0x89], RAX, RCX);
        self.bit_imm(5, RCX, 63);
        self.mem_base(&[0x89], RCX, RDI, 0);
        self.rr(&[0x89], RDI, R8);
        self.emit_bucket_insert("fa_sclsbig", "fa_sclsdone");
        self.mem_base(&[0x8D], RAX, RSI, 8);
        self.jmp_local("fa_ret");
        self.local("fa_whole");
        self.rr(&[0x89], R13, RAX);
        self.rr(&[0x01], RBX, RAX);
        self.mem_base(&[0x89], RAX, RSI, 0);
        self.mem_base(&[0x8D], RAX, RSI, 8);
        self.jmp_local("fa_ret");
        self.local("fa_bump");
        self.load_rip(RCX, "ferra_heap_cur");
        self.rr(&[0x89], RCX, RSI); // block base
        self.rr(&[0x01], RBX, RCX); // new cur
        self.movabs_sym(R8, "__ferra_heap_end");
        self.rr(&[0x39], R8, RCX); // cmp %r8, %rcx
        self.jcc_local(CC_JA, "fa_oom");
        self.mem_base(&[0x89], RBX, RSI, 0);
        self.store_rip(RCX, "ferra_heap_cur");
        self.mem_base(&[0x8D], RAX, RSI, 8);
        self.local("fa_ret");
        self.pop_reg(R13);
        self.pop_reg(R12);
        self.pop_reg(RBX);
        self.ret();
        self.local("fa_oom");
        self.pop_reg(R13);
        self.pop_reg(R12);
        self.pop_reg(RBX);
        self.jmp_code("ferra_oom");
    }

    /// Allocator v2 freestanding free: quarantine FIFO
    /// (8 MiB byte cap), double-free/bogus ignored.
    fn emit_free_noop(&mut self) {
        self.sym("ferra_free");
        self.rr(&[0x85], RDI, RDI);
        self.jcc_local(CC_JE, "ff_done");
        self.mem_base(&[0x8D], RSI, RDI, -8); // block base
        self.movabs_sym(RAX, "__ferra_heap_start");
        self.rr(&[0x39], RAX, RSI); // cmp %rax, %rsi
        self.jcc_local(CC_JB, "ff_done"); // below heap
        self.movabs_sym(RAX, "__ferra_heap_end");
        self.rr(&[0x39], RAX, RSI);
        self.jcc_local(CC_JAE, "ff_done"); // at/above heap end
        self.mem_base(&[0x8B], RAX, RSI, 0); // total
        self.bit_imm(4, RAX, 63);
        self.jcc_local(CC_JB, "ff_done"); // double free
        self.imm8_reg(7, RAX, 16);
        self.jcc_local(CC_JB, "ff_done");
        self.cmp_imm32_reg(RAX, 67108864);
        self.jcc_local(CC_JA, "ff_done");
        self.emit_quarantine(
            "ff_qempty", "ff_qtail", "ff_evcheck", "ff_evict",
            "ff_evtail", "ff_qdone", "ff_clsbig", "ff_clsdone",
            8388608,
        );
        self.local("ff_done");
        self.ret();
    }

    /// Allocator v2 freestanding realloc: in place when it
    /// fits, else allocate-copy-free.
    fn emit_realloc_bump(&mut self) {
        self.sym("ferra_realloc");
        self.rr(&[0x85], RDI, RDI);
        self.jcc_local(CC_JNE, "fre_grow");
        self.rr(&[0x89], RSI, RDI);
        self.jmp_code("ferra_alloc");
        self.local("fre_grow");
        self.mem_base(&[0x8B], RCX, RDI, -8); // old total
        self.bit_imm(6, RCX, 63);
        self.imm8_reg(5, RCX, 8); // old usable
        self.rr(&[0x39], RSI, RCX);
        self.jcc_local(CC_JB, "fre_alloc");
        self.rr(&[0x89], RDI, RAX); // fits in place
        self.ret();
        self.local("fre_alloc");
        self.push_reg(RDI); // old ptr
        self.push_reg(RSI); // new size
        self.rr(&[0x89], RSI, RDI);
        self.call_sym("ferra_alloc");
        self.rr(&[0x89], RAX, R8); // new ptr
        self.pop_reg(RSI); // new size
        self.pop_reg(R9); // old ptr
        self.mem_base(&[0x8B], RCX, R9, -8);
        self.bit_imm(6, RCX, 63);
        self.imm8_reg(5, RCX, 8);
        self.rr(&[0x39], RSI, RCX);
        self.jcc_local(CC_JBE, "fre_copy");
        self.rr(&[0x89], RSI, RCX);
        self.local("fre_copy");
        self.rr(&[0x89], R9, RSI); // src
        self.rr(&[0x89], R8, RDI); // dst
        self.bytes(&[0xF3, 0xA4]); // rep movsb
        self.rr(&[0x89], R9, RDI);
        self.push_reg(R8); // save new ptr (free clobbers r8)
        self.call_sym("ferra_free");
        self.pop_reg(RAX);
        self.ret();
    }

    /// v3.1.0: the freestanding runtime subset (docs/design/V3.1.md §6). Only
    /// helpers that never emit a Linux syscall: the bump
    /// allocator, the pure string/Vec/Box/slice/enum helpers, and
    /// the halt panics. Everything that prints, reads, writes,
    /// spawns, locks, or sockets is omitted — the type checker
    /// rejects those in freestanding mode, so no IR references
    /// them (an unresolved code symbol at link time would be a
    /// compiler bug, not a missing feature).
    fn emit_runtime_freestanding(&mut self) {
        self.emit_alloc_bump();
        self.emit_free_noop();
        self.emit_realloc_bump();
        self.emit_str_eq();
        self.emit_str_cmp();
        self.emit_str_case(true);
        self.emit_str_case(false);
        self.emit_char_case(true);
        self.emit_char_case(false);
        self.emit_panic_halt_msg(
            "ferra_panic_divzero",
            ".Lferra_divzero",
            b"attempt to divide by zero\n".len(),
        );
        self.emit_string_from();
        self.emit_box_new();
        self.emit_drop_string();
        self.emit_drop("ferra_drop_box", "db_done");
        self.emit_vec_new();
        self.emit_vec_push();
        self.emit_slice_new();
        self.emit_slice_of_array();
        self.emit_drop("ferra_drop_vec", "dv_done");
        self.emit_drop("ferra_drop_slice", "dslice_done");
        self.emit_enum_new();
        self.emit_drop_vec_string();
        self.emit_string_from_cstr();
        self.emit_string_from_bytes();
        self.emit_str_concat();
        self.emit_str_slice();
        self.emit_stdlib_batch();
        self.emit_string_from_char();
        self.emit_int_to_string();
        self.emit_bool_to_string();
        self.emit_str_contains();
        self.emit_str_find();
        self.emit_path_to_cstr();
        self.emit_string_from_utf8();
        self.emit_net_utf8_validate();
        self.emit_panic_halt_msg(
            "ferra_panic_chan_closed",
            ".Lferra_chan_closed",
            b"send on closed channel\n".len(),
        );
        self.emit_panic_halt_msg(
            "ferra_panic_chan_cap",
            ".Lferra_chan_cap",
            b"channel capacity must be positive\n".len(),
        );
        self.emit_panic_halt_msg(
            "ferra_panic_index",
            ".Lferra_index",
            b"index out of bounds\n".len(),
        );
        // `ferra_panic_oom` is what the IR calls on an
        // allocation failure (e.g. Vec growth); the bump
        // allocator itself jumps to `ferra_oom`. Both record
        // the same message and halt.
        self.emit_panic_halt_msg(
            "ferra_panic_oom",
            ".Lferra_oom",
            b"out of memory\n".len(),
        );
        // v4.11: closures work freestanding (env box via the
        // bump allocator; drop frees captures + box).
        self.emit_closure_drop();
        self.emit_panic_halt();
        self.emit_oom();
        self.emit_boot_info();
    }

    /// v3.1.0: emit the freestanding program. Returns the entry
    /// symbol name (`_start` or `kernel_main`).
    fn emit_program_freestanding(
        &mut self,
        prog: &IrProgram,
        opts: &FreestandingOpts,
    ) -> Result<String, String> {
        let has_main = prog.fns.iter().any(|f| f.name == "main");
        let has_kernel_main =
            prog.fns.iter().any(|f| f.name == "kernel_main");
        let entry = match &opts.entry {
            Some(e) if e == "_start" => {
                if !has_main {
                    return Err(
                        "linker script sets ENTRY(_start) but the program defines no fn main()".to_string(),
                    );
                }
                "_start".to_string()
            }
            Some(e) if e == "kernel_main" => {
                if !has_kernel_main {
                    return Err(
                        "linker script sets ENTRY(kernel_main) but the program defines no fn kernel_main()".to_string(),
                    );
                }
                "kernel_main".to_string()
            }
            Some(e) => {
                return Err(format!(
                    "linker script: ENTRY must be _start or kernel_main, not '{e}'"
                ));
            }
            None => {
                if has_main {
                    "_start".to_string()
                } else if has_kernel_main {
                    "kernel_main".to_string()
                } else {
                    return Err(
                        "freestanding program has no entry point: define fn main() or fn kernel_main()".to_string(),
                    );
                }
            }
        };
        // Multiboot2 header placeholder (patched in
        // `finish_freestanding` once the layout is known).
        if opts.multiboot {
            self.code.extend_from_slice(&[0u8; 60]);
        }
        if entry == "_start" {
            self.sym("_start");
            if opts.multiboot {
                // Save the Multiboot2 info pointer (`%rbx` per
                // the F0 stub contract — docs/design/V3.1.md §6.2 / §10 Q1).
                self.store_rip(RBX, "__ferra_boot_info");
            } else {
                self.mov_imm64_reg(RAX, 0);
                self.store_rip(RAX, "__ferra_boot_info");
            }
            self.movabs_sym(RSP, "__ferra_stack_top");
            self.b(0xFC); // cld
            self.call_sym("main");
            // main returns: halt (there is no exit code to return
            // to — docs/design/V3.1.md §1.3).
            self.emit_halt();
        }
        for (i, f) in prog.fns.iter().enumerate() {
            self.emit_fn(prog, i, f);
        }
        self.emit_runtime_freestanding();
        Ok(entry)
    }

    /// v3.1.0: `.rodata` for a freestanding program — the interned
    /// strings plus the fixed panic messages. No argc/argv, no
    /// arena/freelist/lock quads (those are hosted-only).
    fn build_rodata_freestanding(&mut self, prog: &IrProgram) {
        for s in &prog.strings {
            while self.rodata.len() % 8 != 0 {
                self.rodata.push(0);
            }
            self.rodata
                .extend_from_slice(&(s.bytes.len() as u64).to_le_bytes());
            self.data.insert(s.label.clone(), self.rodata.len());
            self.rodata.extend_from_slice(&s.bytes);
        }
        // `true` / `false` / newline literals: reachable from
        // freestanding code through `bool_to_string` and the
        // format machinery, even though `println!` is rejected.
        for (label, bytes) in [
            (".Lferra_true", b"true".as_slice()),
            (".Lferra_false", b"false".as_slice()),
            (".Lferra_nl", b"\n".as_slice()),
            (".Lferra_divzero", b"attempt to divide by zero\n".as_slice()),
            (".Lferra_index", b"index out of bounds\n".as_slice()),
            (".Lferra_oom", b"out of memory\n".as_slice()),
            (
                ".Lferra_chan_closed",
                b"send on closed channel\n".as_slice(),
            ),
            (
                ".Lferra_chan_cap",
                b"channel capacity must be positive\n".as_slice(),
            ),
            // Referenced by `ferra_string_from_utf8` (kept in the
            // freestanding runtime for `String::from_utf8`).
            (".Lferra_net_utf8_err", b"invalid utf-8".as_slice()),
        ] {
            self.data.insert(label.to_string(), self.rodata.len());
            self.rodata.extend_from_slice(bytes);
        }
        // `.data` (mutable runtime state — see
        // `finish_freestanding`): `ferra_heap_cur` (8, initialised
        // to `__ferra_heap_start` after layout), `__ferra_boot_info`
        // (8), `__ferra_panic_info` (32).
        // Allocator v2 state after the panic info:
        // `ferra_buckets` (640 heads) + quarantine FIFO.
        self.data_buf.extend_from_slice(&[0u8; 5208]);
        self.data2.insert("ferra_heap_cur".to_string(), 0);
        self.data2.insert("__ferra_boot_info".to_string(), 8);
        self.data2.insert("__ferra_panic_info".to_string(), 16);
        self.data2.insert("ferra_buckets".to_string(), 48);
        self.data2.insert("ferra_q_ring".to_string(), 5168);
        self.data2.insert("ferra_q_head".to_string(), 5176);
        self.data2.insert("ferra_q_tail".to_string(), 5184);
        self.data2.insert("ferra_q_count".to_string(), 5192);
        self.data2.insert("ferra_q_bytes".to_string(), 5200);
        // Quarantine ring buffer: first 2 MiB of `.bss`
        // (NOBITS), before the stack reservation.
        self.data2.insert("ferra_q_ring_buf".to_string(), 5208);
    }

    /// v3.1.0: resolve fixups against the freestanding layout and
    /// write the ELF with section headers + symtab.
    fn finish_freestanding(
        mut self,
        prog: &IrProgram,
        opts: &FreestandingOpts,
        entry: &str,
    ) -> Result<Vec<u8>, String> {
        if let Some(e) = self.err.take() {
            return Err(e);
        }
        self.build_rodata_freestanding(prog);
        // Layout: `.text` at `text_base` (file offset 0x80, as in
        // the hosted writer), then `.rodata`, then `.data`, then
        // `.bss` (the stack reservation, NOBITS), then the heap.
        let text_vaddr = opts.text_base;
        let rodata_vaddr = text_vaddr + self.code.len() as u64;
        while self.rodata.len() % 8 != 0 {
            self.rodata.push(0);
        }
        let data_vaddr = rodata_vaddr + self.rodata.len() as u64;
        let bss_vaddr = data_vaddr + self.data_buf.len() as u64;
        let stack_top = bss_vaddr + 2097152 + opts.stack_size; // quarantine ring + stack
        let heap_start = opts.heap_start.unwrap_or(stack_top);
        let heap_end = heap_start + opts.heap_size;
        // `ferra_heap_cur` starts at `__ferra_heap_start`.
        self.data_buf[0..8]
            .copy_from_slice(&heap_start.to_le_bytes());
        // `ferra_q_ring` points at the BSS ring buffer.
        self.data_buf[5168..5176]
            .copy_from_slice(&bss_vaddr.to_le_bytes());
        // Absolute symbols (link-time constants, docs/design/V3.1.md §6.3).
        self.abs_syms.insert("__ferra_heap_start".to_string(), heap_start);
        self.abs_syms.insert("__ferra_heap_end".to_string(), heap_end);
        self.abs_syms.insert("__ferra_stack_top".to_string(), stack_top);
        // Entry address.
        let entry_off = *self
            .syms
            .get(entry)
            .ok_or_else(|| format!("internal error: unresolved entry symbol `{entry}`"))?;
        let entry_vaddr = text_vaddr + entry_off as u64;
        // Resolve fixups.
        for fx in &self.fixups {
            let target = match &fx.target {
                Target::Code(name) => match self.syms.get(name) {
                    Some(&off) => text_vaddr + off as u64,
                    None => {
                        return Err(format!(
                            "internal error: unresolved code symbol `{name}`"
                        ))
                    }
                },
                Target::Data(name) => {
                    if let Some(&off) = self.data.get(name) {
                        rodata_vaddr + off as u64
                    } else if let Some(&off) = self.data2.get(name) {
                        data_vaddr + off as u64
                    } else {
                        return Err(format!(
                            "internal error: unresolved data symbol `{name}`"
                        ));
                    }
                }
                Target::Label(f, l) => match self.labels.get(&(*f, *l)) {
                    Some(&off) => text_vaddr + off as u64,
                    None => {
                        return Err(format!(
                            "internal error: unresolved label L{l} in function {f}"
                        ))
                    }
                },
                Target::Local(name) => match self.locals.get(name) {
                    Some(&off) => text_vaddr + off as u64,
                    None => {
                        return Err(format!(
                            "internal error: unresolved local label `{name}`"
                        ))
                    }
                },
                Target::Import(name) => {
                    return Err(format!(
                        "internal error: import `{name}` used in a freestanding program"
                    ))
                }
            };
            let rel = target as i64
                - (text_vaddr + fx.pos as u64 + 4) as i64;
            let rel32 = i32::try_from(rel).map_err(|_| {
                "internal error: jump/call target out of range".to_string()
            })?;
            self.code[fx.pos..fx.pos + 4]
                .copy_from_slice(&rel32.to_le_bytes());
        }
        // Absolute-symbol (imm64) fixups.
        for (pos, name) in &self.abs_fixups {
            let v = *self.abs_syms.get(name).ok_or_else(|| {
                format!("internal error: unresolved absolute symbol `{name}`")
            })?;
            self.code[*pos..*pos + 8].copy_from_slice(&v.to_le_bytes());
        }
        // Multiboot2 header (docs/design/V3.1.md §1.6): 60 bytes at the start
        // of `.text` — magic, arch, length, checksum, address tag,
        // entry-address tag, end tag.
        if opts.multiboot {
            let load_end = data_vaddr + self.data_buf.len() as u64;
            let bss_end = bss_vaddr + 2097152 + opts.stack_size;
            let magic: u32 = 0xE85250D6;
            let length: u32 = 60;
            let checksum: u32 =
                (0u32).wrapping_sub(magic.wrapping_add(0).wrapping_add(length));
            let mut h = [0u8; 60];
            put_u32(&mut h, 0, magic);
            put_u32(&mut h, 4, 0); // arch: i386
            put_u32(&mut h, 8, length);
            put_u32(&mut h, 12, checksum);
            // Address tag (type 2, flags 0, size 24): the
            // `type` u32 at 16 covers type (u16) + flags (u16),
            // then size, header_addr, load_addr, load_end,
            // bss_end — 24 bytes total (16..40).
            put_u32(&mut h, 16, 2);
            put_u32(&mut h, 20, 24);
            put_u32(&mut h, 24, text_vaddr as u32); // header_addr
            put_u32(&mut h, 28, (text_vaddr - TEXT_OFF) as u32); // load_addr
            put_u32(&mut h, 32, load_end as u32);
            put_u32(&mut h, 36, bss_end as u32);
            // Entry-address tag (type 3, flags 0, size 12):
            // `type` u32 at 40 covers type + flags, then size
            // (44) and the entry address (48). The end tag
            // (52..60) stays zero.
            put_u32(&mut h, 40, 3);
            put_u32(&mut h, 44, 12);
            put_u32(&mut h, 48, entry_vaddr as u32);
            // End tag (type 0, flags 0, size 8): type/flags
            // are zero already; the size must be written.
            put_u32(&mut h, 56, 8);
            self.code[0..60].copy_from_slice(&h);
        }
        Ok(write_elf_freestanding(
            &self.code,
            &self.rodata,
            &self.data_buf,
            opts,
            text_vaddr,
            rodata_vaddr,
            data_vaddr,
            bss_vaddr,
            entry_vaddr,
            entry,
            &self.syms,
        ))
    }
}

/// v3.1.0: write a freestanding ELF64 with section headers and a
/// symbol table (docs/design/V3.1.md §6). One PT_LOAD segment (RWE) covers the
/// headers + `.text` + `.rodata` + `.data`; `.bss` is NOBITS.
#[allow(clippy::too_many_arguments)]
fn write_elf_freestanding(
    code: &[u8],
    rodata: &[u8],
    data: &[u8],
    opts: &FreestandingOpts,
    text_vaddr: u64,
    rodata_vaddr: u64,
    data_vaddr: u64,
    bss_vaddr: u64,
    entry_vaddr: u64,
    entry: &str,
    syms: &HashMap<String, usize>,
) -> Vec<u8> {
    let text_off = TEXT_OFF as usize;
    let rodata_off = text_off + code.len();
    let data_off = rodata_off + rodata.len();
    let bss_size = 2097152 + opts.stack_size as usize; // quarantine ring + stack
    // Section header table (8 sections), then symtab/strtab/shstrtab.
    let shoff = align_up((data_off + data.len()) as u64, 8) as usize;
    let shstrtab: Vec<u8> = {
        let mut s = vec![0u8];
        s.extend_from_slice(b".text\0");
        s.extend_from_slice(b".rodata\0");
        s.extend_from_slice(b".data\0");
        s.extend_from_slice(b".bss\0");
        s.extend_from_slice(b".symtab\0");
        s.extend_from_slice(b".strtab\0");
        s.extend_from_slice(b".shstrtab\0");
        s
    };
    let sh_name = |name: &str| -> u32 {
        shstrtab
            .windows(name.len())
            .position(|w| w == name.as_bytes())
            .map(|p| p as u32)
            .unwrap_or(0)
    };
    // Symbol table: null, ferra_heap_cur (local), then globals.
    // (name, info, shndx, value, size)
    let stack_top = bss_vaddr + bss_size as u64;
    let heap_start = opts.heap_start.unwrap_or(stack_top);
    let heap_end = heap_start + opts.heap_size;
    let mut symbols: Vec<(String, u8, u16, u64, u64)> = Vec::new();
    symbols.push((
        "ferra_heap_cur".to_string(),
        0x10, // STB_LOCAL(0) | STT_OBJECT(1)
        3,    // .data
        data_vaddr,
        8,
    ));
    symbols.push((
        entry.to_string(),
        0x12, // STB_GLOBAL(1) | STT_FUNC(2)
        1,    // .text
        entry_vaddr,
        0,
    ));
    if entry != "main" {
        if let Some(&off) = syms.get("main") {
            symbols.push((
                "main".to_string(),
                0x12,
                1,
                text_vaddr + off as u64,
                0,
            ));
        }
    }
    symbols.push((
        "__ferra_heap_start".to_string(),
        0x10, // STB_GLOBAL(1) | STT_NOTYPE(0)
        0xFFF1, // SHN_ABS
        heap_start,
        0,
    ));
    symbols.push((
        "__ferra_heap_end".to_string(),
        0x10,
        0xFFF1,
        heap_end,
        0,
    ));
    symbols.push((
        "__ferra_stack_top".to_string(),
        0x10,
        0xFFF1,
        stack_top,
        0,
    ));
    symbols.push((
        "__ferra_boot_info".to_string(),
        0x11, // STB_GLOBAL(1) | STT_OBJECT(1)
        3,
        data_vaddr + 8,
        8,
    ));
    symbols.push((
        "__ferra_panic_info".to_string(),
        0x11,
        3,
        data_vaddr + 16,
        32,
    ));
    let nsyms = symbols.len() + 1; // + null symbol
    let symtab_off = shoff + 8 * 64;
    let strtab_off = symtab_off + nsyms * 24;
    let shstrtab_off = strtab_off + {
        let mut n = 1usize;
        for (name, _, _, _, _) in &symbols {
            n += name.len() + 1;
        }
        n
    };
    let total = shstrtab_off + shstrtab.len();
    let mut out = vec![0u8; total];
    // ELF header.
    out[0] = 0x7F;
    out[1] = b'E';
    out[2] = b'L';
    out[3] = b'F';
    out[4] = 2; // ELFCLASS64
    out[5] = 1; // little-endian
    out[6] = 1; // version
    put_u16(&mut out, 16, 2); // ET_EXEC
    put_u16(&mut out, 18, 62); // x86-64
    put_u32(&mut out, 20, 1); // version
    put_u64(&mut out, 24, entry_vaddr);
    put_u64(&mut out, 32, 64); // e_phoff
    put_u64(&mut out, 40, shoff as u64);
    put_u32(&mut out, 48, 0); // flags
    put_u16(&mut out, 52, 64); // ehsize
    put_u16(&mut out, 54, 56); // phentsize
    put_u16(&mut out, 56, 1); // phnum
    put_u16(&mut out, 58, 64); // shentsize
    put_u16(&mut out, 60, 8); // shnum
    put_u16(&mut out, 62, 7); // shstrndx
    // Program header: one PT_LOAD (RWE), file offset 0.
    let ph = 64usize;
    put_u32(&mut out, ph, 1); // PT_LOAD
    put_u32(&mut out, ph + 4, 7); // R+W+X
    put_u64(&mut out, ph + 8, 0); // offset
    put_u64(&mut out, ph + 16, text_vaddr - TEXT_OFF); // vaddr
    put_u64(&mut out, ph + 24, text_vaddr - TEXT_OFF); // paddr
    put_u64(&mut out, ph + 32, (data_off + data.len()) as u64); // filesz
    put_u64(
        &mut out,
        ph + 40,
        (data_off + data.len() + bss_size) as u64,
    ); // memsz
    put_u64(&mut out, ph + 48, 0x1000); // align
    // File contents.
    out[text_off..text_off + code.len()].copy_from_slice(code);
    out[rodata_off..rodata_off + rodata.len()].copy_from_slice(rodata);
    out[data_off..data_off + data.len()].copy_from_slice(data);
    // Section headers.
    let mut sh = |idx: usize,
                  name: u32,
                  ty: u32,
                  flags: u64,
                  addr: u64,
                  off: u64,
                  size: u64,
                  link: u32,
                  info: u32,
                  align: u64,
                  entsize: u64| {
        let o = shoff + idx * 64;
        put_u32(&mut out, o, name);
        put_u32(&mut out, o + 4, ty);
        put_u64(&mut out, o + 8, flags);
        put_u64(&mut out, o + 16, addr);
        put_u64(&mut out, o + 24, off);
        put_u64(&mut out, o + 32, size);
        put_u32(&mut out, o + 40, link);
        put_u32(&mut out, o + 44, info);
        put_u64(&mut out, o + 48, align);
        put_u64(&mut out, o + 56, entsize);
    };
    sh(0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0);
    sh(1, sh_name(".text"), 1, 6, text_vaddr, text_off as u64, code.len() as u64, 0, 0, 16, 0);
    sh(2, sh_name(".rodata"), 1, 2, rodata_vaddr, rodata_off as u64, rodata.len() as u64, 0, 0, 8, 0);
    sh(3, sh_name(".data"), 1, 3, data_vaddr, data_off as u64, data.len() as u64, 0, 0, 8, 0);
    sh(4, sh_name(".bss"), 8, 3, bss_vaddr, (data_off + data.len()) as u64, bss_size as u64, 0, 0, 16, 0);
    sh(5, sh_name(".symtab"), 2, 0, 0, symtab_off as u64, (nsyms * 24) as u64, 6, 2, 8, 24);
    sh(6, sh_name(".strtab"), 3, 0, 0, strtab_off as u64, 0, 0, 0, 1, 0); // size patched below
    sh(7, sh_name(".shstrtab"), 3, 0, 0, shstrtab_off as u64, shstrtab.len() as u64, 0, 0, 1, 0);
    // Symbol table.
    let mut strtab: Vec<u8> = vec![0];
    let str_off = |strtab: &mut Vec<u8>, name: &str| -> u32 {
        let off = strtab.len() as u32;
        strtab.extend_from_slice(name.as_bytes());
        strtab.push(0);
        off
    };
    let mut sym_off = symtab_off;
    let write_sym = |out: &mut Vec<u8>,
                         off: &mut usize,
                         name: u32,
                         info: u8,
                         shndx: u16,
                         value: u64,
                         size: u64| {
        put_u32(out, *off, name);
        out[*off + 4] = info;
        out[*off + 5] = 0;
        put_u16(out, *off + 6, shndx);
        put_u64(out, *off + 8, value);
        put_u64(out, *off + 16, size);
        *off += 24;
    };
    write_sym(&mut out, &mut sym_off, 0, 0, 0, 0, 0);
    for (name, info, shndx, value, size) in &symbols {
        let name_off = str_off(&mut strtab, name);
        write_sym(&mut out, &mut sym_off, name_off, *info, *shndx, *value, *size);
    }
    // .strtab contents + its section size.
    out[strtab_off..strtab_off + strtab.len()].copy_from_slice(&strtab);
    put_u64(&mut out, shoff + 6 * 64 + 32, strtab.len() as u64);
    out[shstrtab_off..shstrtab_off + shstrtab.len()].copy_from_slice(&shstrtab);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser;

    fn ir_for(src: &str) -> IrProgram {
        let prog = parser::parse(src).unwrap();
        lower(&prog).unwrap()
    }

    #[test]
    fn rsrc_from_ico_is_dynamic() {
        // Two frames of different sizes/formats: nothing is hardcoded.
        let mut ico = vec![0, 0, 1, 0, 2, 0];
        for (w, size, off) in [(16u8, 4u32, 38u32), (0u8, 6u32, 42u32)] {
            ico.extend_from_slice(&[w, w, 0, 0, 1, 0, 32, 0]);
            ico.extend_from_slice(&size.to_le_bytes());
            ico.extend_from_slice(&off.to_le_bytes());
        }
        ico.extend_from_slice(b"AAAABBBBBB");
        let r = build_rsrc(&ico, 0x5000).unwrap();
        assert_eq!(r.len() % 4, 0);
        // root: 2 ID entries (RT_ICON=3, RT_GROUP_ICON=14), both subdirs
        assert_eq!(&r[12..16], &[0, 0, 2, 0]);
        assert_eq!(u32::from_le_bytes(r[16..20].try_into().unwrap()), 3);
        assert_eq!(u32::from_le_bytes(r[24..28].try_into().unwrap()), 14);
        assert!(r.windows(4).any(|w| w == b"AAAA") && r.windows(6).any(|w| w == b"BBBBBB"));
        assert!(build_rsrc(&ico[..20], 0x5000).is_err());
        assert!(build_rsrc(b"not an icon", 0x5000).is_err());
    }

    #[test]
    fn sha256_vectors() {
        // FIPS 180-4 vectors: empty string and "abc" (the two
        // vectors the Mach-O CodeDirectory hashes depend on).
        let hex = |h: [u8; 32]| h.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(
            hex(sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // A multi-block input (56 bytes: exactly one block after
        // padding pushes it to two blocks) — guards the padding.
        assert_eq!(
            hex(sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn encoder_sse_movsd_and_cvtsi2sd() {
        // v1.1: `movsd [rbp+disp], %xmm0` is F2 0F 10 45 <disp8>
        // (no REX), `movsd %xmm0, [rbp+disp]` is F2 0F 11 45
        // <disp8>, and `cvtsi2sd %xmm0, [rbp+disp]` is
        // F2 REX.W 0F 2A 45 <disp8>.
        let mut e = Emitter::new();
        e.movsd_slot_to_xmm(0, 0); // -8(%rbp)
        e.movsd_xmm_to_slot(0, 0);
        e.cvtsi2sd_slot_to_xmm(0, 0);
        assert_eq!(
            e.code,
            [
                0xF2, 0x0F, 0x10, 0x45, 0xF8, // movsd -8(%rbp), %xmm0
                0xF2, 0x0F, 0x11, 0x45, 0xF8, // movsd %xmm0, -8(%rbp)
                0xF2, 0x48, 0x0F, 0x2A, 0x45, 0xF8, // cvtsi2sd -8(%rbp), %xmm0
            ]
        );
    }

    #[test]
    fn floats_emit_sse_bytes() {
        // v1.1: the direct-ELF path emits the same SSE sequences
        // as the asm path — addsd (F2 0F 58 C1), ucomisd
        // (66 0F 2E C1), cvttsd2si (F2 48 0F 2C C0), cvtsd2ss
        // (F2 0F 5A C0) and the sign-bit flip for negation
        // (movabs 0x8000... + movq %xmm1, %rax + xorpd).
        let ir = ir_for(
            "fn main() { let x = 1.5 + 2.5; let y = x as i32; let z = 3 as f64; let w = -x; let b = x > 2.0; let f = 0.1f64 as f32; println!(\"{}\", x); }",
        );
        let bytes = emit(&ir).unwrap();
        let has = |pat: &[u8]| {
            bytes.windows(pat.len()).any(|w| w == pat)
        };
        assert!(has(&[0xF2, 0x0F, 0x58, 0xC1]), "addsd missing");
        assert!(has(&[0x66, 0x0F, 0x2E, 0xC1]), "ucomisd missing");
        assert!(has(&[0xF2, 0x48, 0x0F, 0x2C, 0xC0]), "cvttsd2si missing");
        assert!(has(&[0xF2, 0x0F, 0x5A, 0xC0]), "cvtsd2ss missing");
        assert!(has(&[0x66, 0x0F, 0xEF, 0xC1]), "xorpd missing");
    }

    #[test]
    fn encoder_mov_imm64_and_ret() {
        let mut e = Emitter::new();
        e.mov_imm64_reg(RAX, 42);
        e.ret();
        assert_eq!(
            e.code,
            [0x48, 0xB8, 42, 0, 0, 0, 0, 0, 0, 0, 0xC3]
        );
    }

    #[test]
    fn encoder_stack_slots_use_disp8_then_disp32() {
        let mut e = Emitter::new();
        e.mov_slot_to_reg(0, RAX); // -8(%rbp): disp8
        e.mov_slot_to_reg(15, RAX); // -128(%rbp): disp8
        e.mov_slot_to_reg(16, RAX); // -136(%rbp): disp32
        assert_eq!(&e.code[0..4], [0x48, 0x8B, 0x45, 0xF8]);
        assert_eq!(&e.code[4..8], [0x48, 0x8B, 0x45, 0x80]);
        assert_eq!(
            &e.code[8..15],
            [0x48, 0x8B, 0x85, 0x78, 0xFF, 0xFF, 0xFF]
        );
    }

    #[test]
    fn encoder_add_sequence() {
        let mut e = Emitter::new();
        e.mov_slot_to_reg(1, RAX);
        e.mem_rbp(&[0x03], RAX, Emitter::slot_disp(2)); // add -24(%rbp), %rax
        e.mov_reg_to_slot(RAX, 3);
        assert_eq!(
            e.code,
            [
                0x48, 0x8B, 0x45, 0xF0, // mov -16(%rbp), %rax
                0x48, 0x03, 0x45, 0xE8, // add -24(%rbp), %rax
                0x48, 0x89, 0x45, 0xE0, // mov %rax, -32(%rbp)
            ]
        );
    }

    #[test]
    fn elf_header_and_entry_for_const_main() {
        let ir = ir_for("fn main() -> i32 { 42 }");
        let elf = emit(&ir).unwrap();
        assert_eq!(&elf[0..4], b"\x7FELF");
        assert_eq!(elf[4], 2); // 64-bit
        assert_eq!(elf[5], 1); // little-endian
        assert_eq!(u16::from_le_bytes([elf[16], elf[17]]), 2); // ET_EXEC
        assert_eq!(u16::from_le_bytes([elf[18], elf[19]]), 62); // x86-64
        let entry = u64::from_le_bytes(elf[24..32].try_into().unwrap());
        assert_eq!(entry, BASE + TEXT_OFF);
        // e_phnum == 1, no section headers.
        assert_eq!(u16::from_le_bytes([elf[56], elf[57]]), 1);
        assert_eq!(u64::from_le_bytes(elf[40..48].try_into().unwrap()), 0);
        // Phase 7: the single segment is R+W+X (p_flags at offset 68)
        // so the `ferra_argc`/`ferra_argv` quads in .rodata are writable.
        assert_eq!(u32::from_le_bytes(elf[68..72].try_into().unwrap()), 7);
        // `_start` now saves argc/argv first: `mov (%rsp), %rax`
        // (48 8B 04 24), then two RIP-relative stores, then
        // `lea 8(%rsp), %rax`, then the `std::net` SIGPIPE ignore
        // (`rt_sigaction`, 83 bytes), then `call main` (E8 rel32)
        // at TEXT_OFF + 106.
        assert_eq!(&elf[TEXT_OFF as usize..TEXT_OFF as usize + 4], [0x48, 0x8B, 0x04, 0x24]);
        assert_eq!(elf[TEXT_OFF as usize + 106], 0xE8);
        // The imm64 42 of `mov $42, %rax` is in .text.
        assert!(elf
            .windows(10)
            .any(|w| w == [0x48, 0xB8, 42, 0, 0, 0, 0, 0, 0, 0]));
    }

    #[test]
    fn rodata_holds_length_prefixed_strings() {
        let ir = ir_for("fn main() { println!(\"hi\"); }");
        let elf = emit(&ir).unwrap();
        // Length prefix 2 followed by 'h', 'i'.
        let pos = elf
            .windows(10)
            .position(|w| w == [2, 0, 0, 0, 0, 0, 0, 0, b'h', b'i']);
        assert!(pos.is_some(), "rodata string not found");
        // Runtime constants are present too.
        assert!(elf.windows(4).any(|w| w == b"true"));
        assert!(elf.windows(5).any(|w| w == b"false"));
    }

    #[test]
    fn missing_main_is_an_error_not_a_bad_binary() {
        // `ir::lower` already rejects a missing `main`, so build the
        // IR by hand: `emit` must still refuse to produce a binary
        // whose `_start` calls a function that does not exist.
        let ir = IrProgram {
            fns: vec![IrFn {
                name: "f".to_string(),
                params: vec![],
                param_temps: vec![],
                ret: IrTy::Int,
                ret_ptr_temp: None,
                instrs: vec![
                    IrInstr::Const { dest: 0, val: 1 },
                    IrInstr::Return { src: Some(0) },
                ],
                ntemps: 1,
                multi: vec![],
            }],
            strings: vec![],
            dyn_vtables: vec![],
        };
        assert!(emit(&ir).is_err());
    }

    #[test]
    fn calls_and_jumps_resolve() {
        // A recursive function exercises call + conditional-jump fixups.
        let ir = ir_for(
            "fn fib(n: i32) -> i32 { if n <= 1 { return n; } return fib(n - 1) + fib(n - 2); }
             fn main() { println!(\"{}\", fib(10)); }",
        );
        let elf = emit(&ir).unwrap();
        assert_eq!(&elf[0..4], b"\x7FELF");
        // No unresolved fixup may survive: every rel32 in .text must
        // point inside the file (a zero rel32 from an unpatched
        // placeholder would jump to the next instruction, which for
        // a `call main` at _start would be harmless-looking but
        // wrong — so check the call target explicitly instead).
        let start = TEXT_OFF as usize;
        // Phase 7: `call main` is at _start + 23 (after the
        // argc/argv save), so its rel32 is at start + 24.
        let rel = i32::from_le_bytes(elf[start + 24..start + 28].try_into().unwrap());
        let target = (BASE + TEXT_OFF) as i64 + 23 + 5 + rel as i64;
        // The call target must be the `main` function, i.e. at or
        // past _start's own 40 bytes.
        assert!(target >= (BASE + TEXT_OFF) as i64 + 40);
    }
}
