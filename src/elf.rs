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
use std::collections::HashMap;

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
const R12: u8 = 12;
const R13: u8 = 13;
const R14: u8 = 14;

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
pub fn emit_windows(prog: &IrProgram) -> Result<Vec<u8>, String> {
    // `std::net` (docs/design/NET.md §1) is Linux-only in v1: defence in
    // depth behind the `build_program` gate in main.rs.
    if prog_uses_net(prog) {
        return Err("std::net is not supported on Windows yet".to_string());
    }
    let mut e = Emitter::new_for(OsTarget::Windows);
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
}

/// Windows imports (fixed list, always emitted whole — see
/// docs/design/WINDOWS-MACOS.md §4.1): (dll, function). Grouped by DLL, in
/// alphabetical order within each DLL; `build_idata` lays them
/// out in this order.
const WIN_IMPORTS: &[(&str, &str)] = &[
    ("kernel32.dll", "AcquireSRWLockExclusive"),
    ("kernel32.dll", "CloseHandle"),
    ("kernel32.dll", "CreateFileA"),
    ("kernel32.dll", "CreateThread"),
    ("kernel32.dll", "ExitProcess"),
    ("kernel32.dll", "ExitThread"),
    ("kernel32.dll", "GetCommandLineW"),
    ("kernel32.dll", "GetStdHandle"),
    ("kernel32.dll", "LocalFree"),
    ("kernel32.dll", "ReadFile"),
    ("kernel32.dll", "ReleaseSRWLockExclusive"),
    ("kernel32.dll", "SleepConditionVariableSRW"),
    ("kernel32.dll", "VirtualAlloc"),
    ("kernel32.dll", "VirtualFree"),
    ("kernel32.dll", "WaitForSingleObject"),
    ("kernel32.dll", "WakeAllConditionVariable"),
    ("kernel32.dll", "WakeConditionVariable"),
    ("kernel32.dll", "WideCharToMultiByte"),
    ("kernel32.dll", "WriteFile"),
    ("shell32.dll", "CommandLineToArgvW"),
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
    "close",
    "exit",
    "mmap",
    "munmap",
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
    "pthread_mutex_unlock",
    "read",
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
    code: Vec<u8>,
    /// Code symbol name -> offset in `code`.
    syms: HashMap<String, usize>,
    /// (function index, IR label) -> offset in `code`.
    labels: HashMap<(usize, LabelId), usize>,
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
            code: Vec::new(),
            syms: HashMap::new(),
            labels: HashMap::new(),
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
        self.syms.insert(name.to_string(), self.code.len());
    }

    /// Mark the current position as a runtime-local label.
    fn local(&mut self, name: &'static str) {
        self.locals.insert(name, self.code.len());
    }

    /// Record a rel32 fixup at the current position (4 zero bytes).
    fn fixup(&mut self, target: Target) {
        let pos = self.code.len();
        self.fixups.push(Fixup { pos, target });
        self.u32(0);
    }

    // ---------- encoding helpers ----------

    fn syscall(&mut self) {
        self.bytes(&[0x0F, 0x05]);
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
        debug_assert!(base != RSP && base != RBP);
        self.b(rex(true, reg >= 8, base >= 8));
        self.bytes(opcode);
        if disp == 0 && (base & 7) == 5 {
            // v1.2: mod=00 with rm=101 is RIP-relative addressing,
            // not `[r13]` — r13 (like rbp) has no no-displacement
            // encoding, so use a disp8 of 0 instead.
            self.b(modrm(1, reg, base));
            self.b(0);
        } else if disp == 0 {
            self.b(modrm(0, reg, base));
        } else if (-128..128).contains(&disp) {
            self.b(modrm(1, reg, base));
            self.b(disp as u8);
        } else {
            self.b(modrm(2, reg, base));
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
        let reserve = 48 + 8 * stack_args;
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

    fn mov_reg_to_slot(&mut self, reg: u8, t: Temp) {
        self.mem_rbp(&[0x89], reg, Self::slot_disp(t));
    }

    fn mov_slot_to_reg(&mut self, t: Temp, reg: u8) {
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
        while self.rodata.len() % 8 != 0 {
            self.rodata.push(0);
        }
        let argc_off = self.rodata.len();
        self.data.insert("ferra_argc".to_string(), argc_off);
        self.data.insert("ferra_argv".to_string(), argc_off + 8);
        // B0 follow-up A (freelist, B9) + RAM optimisation
        // (slab/arena): five more writable quads in the same
        // tail — `ferra_freelist` (head of the cached 4 KiB
        // blocks) and `ferra_freecount` (number of cached
        // blocks), plus `ferra_arena_cur` (bump pointer into
        // the current arena page) and `ferra_arena_end` (end
        // of the current arena page), plus `ferra_alloc_lock`
        // (the allocator lock word, 0 = free — see
        // `emit_alloc_lock_acquire`). All start zeroed.
        self.data.insert("ferra_freelist".to_string(), argc_off + 16);
        self.data.insert("ferra_freecount".to_string(), argc_off + 24);
        self.data.insert("ferra_arena_cur".to_string(), argc_off + 32);
        self.data.insert("ferra_arena_end".to_string(), argc_off + 40);
        self.data.insert("ferra_alloc_lock".to_string(), argc_off + 48);
        self.rodata.extend_from_slice(&[0u8; 56]);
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
            return Ok(write_pe(
                &self.code,
                &self.rodata,
                &idata,
                text_rva,
                rdata_rva,
                idata_rva,
            ));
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
    /// six writable quads at the rodata tail (`ferra_argc`,
    /// `ferra_argv`, `ferra_freelist`, `ferra_freecount`,
    /// `ferra_arena_cur`, `ferra_arena_end`), which live in
    /// `__DATA.__data` after the 8-byte image-loader-cache word;
    /// imports resolve to the `__stubs` slot for that symbol
    /// (not an IAT slot as on Windows).
    fn resolve_fixups_macos(&mut self, layout: &MachoLayout) -> Result<(), String> {
        // The six writable quads are the last 48 bytes of the
        // rodata buffer (`build_rodata` appends them last).
        let quads_base = self.rodata.len() - 48;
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

/// PE32+ header + 3 sections (.text, .rdata, .idata). No debug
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
) -> Vec<u8> {
    let headers_size = align_up(0x80 + 4 + 20 + 240 + 3 * 40, PE_FILE_ALIGN);
    let text_off = headers_size;
    let text_raw = align_up(code.len() as u64, PE_FILE_ALIGN);
    let rdata_off = text_off + text_raw;
    let rdata_raw = align_up(rodata.len() as u64, PE_FILE_ALIGN);
    let idata_off = rdata_off + rdata_raw;
    let idata_raw = align_up(idata.len() as u64, PE_FILE_ALIGN);
    let total = (idata_off + idata_raw) as usize;
    let size_of_image = align_up(idata_rva + idata.len() as u64, PE_SECTION_ALIGN) as u32;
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
    put_u16(&mut out, 0x86, 3); // NumberOfSections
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
    put_u32(&mut out, o + 8, (align_up(rodata.len() as u64, PE_FILE_ALIGN) + align_up(idata.len() as u64, PE_FILE_ALIGN)) as u32); // SizeOfInitializedData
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
    put_u64(&mut out, o + 72, 0x100000); // SizeOfStackReserve (1 MiB)
    put_u64(&mut out, o + 80, 0x1000); // SizeOfStackCommit (4 KiB)
    put_u64(&mut out, o + 88, 0x100000); // SizeOfHeapReserve (1 MiB)
    put_u64(&mut out, o + 96, 0x1000); // SizeOfHeapCommit (4 KiB)
    put_u32(&mut out, o + 104, 0); // LoaderFlags
    put_u32(&mut out, o + 108, 16); // NumberOfRvaAndSizes
    // Data directories: [0] export (empty), [1] import.
    put_u32(&mut out, o + 112 + 8, idata_rva as u32); // Import RVA
    put_u32(&mut out, o + 112 + 12, idata.len() as u32); // Import size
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
    /// length (rodata without the 48-byte writable-quad tail,
    /// which lives in `__DATA` instead).
    const_off: usize,
    const_vaddr: u64,
    const_len: usize,
    /// `__TEXT` segment file size (== vmsize), page-rounded.
    text_filesz: u64,
    /// File offset / virtual address of `__DATA`.
    data_fileoff: u64,
    data_vaddr: u64,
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
    let const_len = rodata_len - 48;
    let text_vaddr = MAC_TEXT_VADDR + MAC_TEXT_OFF;
    let stubs_off = code_len;
    let helper_off = stubs_off + stubs_len;
    let const_off = helper_off + helper_len;
    let text_filesz = align_up(MAC_TEXT_OFF + (const_off + const_len) as u64, MAC_PAGE);
    let data_fileoff = text_filesz;
    let data_vaddr = MAC_TEXT_VADDR + data_fileoff;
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
        // `__data` is 56 bytes (8-byte image-loader-cache word
        // + the 48 writable quads), so the lazy pointers start
        // at data + 56 and the single `__got` slot at data + 224.
        la_vaddr: data_vaddr + 56,
        got_vaddr: data_vaddr + 224,
        linkedit_fileoff: data_fileoff + MAC_PAGE,
        linkedit_vaddr: MAC_TEXT_VADDR + data_fileoff + MAC_PAGE,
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
    uleb(56, &mut rebase); // offset of the first lazy-pointer slot
    rebase.push(0x60); // REBASE_OPCODE_DO_REBASE_ULEB_TIMES
    uleb(n_imports as u64, &mut rebase);
    rebase.push(0x00); // REBASE_OPCODE_DONE
    // Bind: NOT empty — the single `__got` slot holds
    // `dyld_stub_binder`, bound non-lazily at load time from
    // libSystem (ordinal 1). The bind-stream name carries no
    // leading underscore (see docs/design/WINDOWS-MACOS.md §2.5.4).
    let mut bind = vec![0x70u8]; // BIND_OPCODE_SET_SEGMENT_AND_OFFSET_ULEB
    uleb(2, &mut bind); // __DATA
    uleb(224, &mut bind); // offset of the __got slot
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
        uleb((56 + i * 8) as u64, &mut lazy_bind); // this slot's offset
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
    // Stubs then lazy pointers (symtab indices 1..=21, in import
    // order), then the __got entry (symtab index 22).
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
        MAC_PAGE,
        layout.data_fileoff,
        MAC_PAGE,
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
        56,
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
        layout.data_fileoff + 56,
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
        layout.data_fileoff + 224,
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
    // __const: rodata without the writable-quad tail.
    out[text_base + layout.const_off..text_base + layout.const_off + layout.const_len]
        .copy_from_slice(&rodata[..layout.const_len]);
    // __data: the image-loader-cache word (zero; dyld fills it
    // in) followed by the 48 writable quads (the rodata tail).
    let dbase = layout.data_fileoff as usize;
    out[dbase + 8..dbase + 56].copy_from_slice(&rodata[rodata.len() - 48..]);
    // __la_symbol_ptr: each slot initially points at its
    // __stub_helper entry (dyld rebases these at load time,
    // then patches them with the bound address on first call).
    for i in 0..n_imports {
        let at = dbase + 56 + i * 8;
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
            self.call_sym("main");
            self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (exit code)
            self.call_sym("ferra_exit"); // ExitProcess: never returns
            for (i, f) in prog.fns.iter().enumerate() {
                self.emit_fn(prog, i, f);
            }
            self.emit_runtime();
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
            self.call_sym("main");
            self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (exit code)
            self.call_sym("ferra_exit"); // _exit: never returns
            for (i, f) in prog.fns.iter().enumerate() {
                self.emit_fn(prog, i, f);
            }
            self.emit_runtime();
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
        self.emit_runtime();
    }

    fn emit_fn(&mut self, prog: &IrProgram, idx: usize, f: &IrFn) {
        // Frame: one 8-byte slot per temp, rounded up to a multiple
        // of 16 so %rsp stays 16-byte aligned at every call.
        let frame = (f.ntemps as usize * 8).next_multiple_of(16);
        self.sym(&f.name);
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        if frame > 0 {
            self.b(0x48);
            self.b(0x81);
            self.b(0xEC); // sub $frame, %rsp
            self.u32(frame as u32);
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
        for ins in &f.instrs {
            self.emit_instr(prog, idx, ins);
        }
    }

    fn emit_instr(&mut self, prog: &IrProgram, f: usize, ins: &IrInstr) {
        match ins {
            IrInstr::Const { dest, val } => {
                self.mov_imm64_reg(RAX, *val as u64);
                self.mov_reg_to_slot(RAX, *dest);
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
                self.mov_slot_to_reg(*addr, RAX);
                self.mem_base(&[0x8B], RAX, RAX, 0); // mov (%rax), %rax
                self.mov_reg_to_slot(RAX, *dest);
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
                self.mov_slot_to_reg(*addr, RAX);
                self.mov_slot_to_reg(*src, RCX);
                self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax)
            }
            IrInstr::LoadOff { dest, base, offset } => {
                // B0a: dest = *(base + offset).
                self.mov_slot_to_reg(*base, RAX);
                self.mem_base(&[0x8B], RAX, RAX, *offset as i32);
                self.mov_reg_to_slot(RAX, *dest);
            }
            IrInstr::StoreOff { base, offset, src } => {
                // B0a: *(base + offset) = src.
                self.mov_slot_to_reg(*base, RAX);
                self.mov_slot_to_reg(*src, RCX);
                self.mem_base(&[0x89], RCX, RAX, *offset as i32);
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
                };
                self.mov_slot_to_reg(*src, RDI);
                self.call_sym(helper);
                self.mem_rbp(&[0xC7], 0, Self::slot_disp(*src)); // movq $0, slot
                self.u32(0);
            }
            IrInstr::Call { dest, name, args } => {
                self.emit_call(name, args);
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
                self.mov_slot_to_reg(*cond, RAX);
                self.rr(&[0x85], RAX, RAX); // test %rax, %rax
                self.jcc_label(CC_JNE, f, *label);
            }
            IrInstr::JumpIfNot { cond, label } => {
                self.mov_slot_to_reg(*cond, RAX);
                self.rr(&[0x85], RAX, RAX); // test %rax, %rax
                self.jcc_label(CC_JE, f, *label);
            }
            IrInstr::Label(l) => {
                self.labels.insert((f, *l), self.code.len());
            }
            IrInstr::Return { src } => {
                match src {
                    Some(t) => self.mov_slot_to_reg(*t, RAX),
                    None => self.bytes(&[0x31, 0xC0]), // xor %eax, %eax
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
                self.mov_slot_to_reg(lhs, RAX);
                self.mem_rbp(opcode, RAX, Self::slot_disp(rhs));
                self.mov_reg_to_slot(RAX, dest);
            }
            IrBinOp::Div | IrBinOp::Mod => {
                // Division by zero is a panic in Ferra (exit 101),
                // not a SIGFPE: check the divisor first.
                self.mem_rbp(&[0x83], 7, Self::slot_disp(rhs)); // cmpq $0, slot
                self.b(0);
                self.jcc_code(CC_JE, "ferra_panic_divzero");
                self.mov_slot_to_reg(lhs, RAX);
                self.bytes(&[0x48, 0x99]); // cqo
                self.mem_rbp(&[0xF7], 7, Self::slot_disp(rhs)); // idivq slot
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
                self.mov_slot_to_reg(lhs, RAX);
                self.mem_rbp(&[0x3B], RAX, Self::slot_disp(rhs)); // cmp slot, %rax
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
}

// ---------- runtime ----------

impl Emitter {
    fn emit_runtime(&mut self) {
        self.emit_alloc();
        self.emit_free();
        self.emit_realloc();
        // Windows port (docs/design/WINDOWS-MACOS.md §5.1): the four OS
        // primitives factored out of the inline syscall sites, one
        // implementation per target.
        self.emit_write_fd();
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
        self.emit_string_from_char();
        self.emit_int_to_string();
        self.emit_bool_to_string();
        self.emit_str_contains();
        self.emit_str_find();
        self.emit_path_to_cstr();
        self.emit_write_to_string();
        self.emit_write_bytes();
        self.emit_set_executable();
        self.emit_args();
        self.emit_read_to_string();
        // v2.0 port (P0): the three new std functions.
        self.emit_create_dir_all();
        self.emit_read_dir();
        self.emit_current_dir();
        // LSP port (P0): the two new stdin std functions.
        self.emit_read_stdin_line();
        self.emit_read_stdin_bytes();
        // v1.2: threads and mutexes (see docs/design/V1.2.md §3–§4).
        self.emit_mutex_new();
        self.emit_mutex_lock();
        self.emit_mutex_unlock();
        self.emit_thread_spawn();
        self.emit_thread_join();
        // v1.3: channels (see docs/design/V1.3.md §5).
        self.emit_channel_new();
        self.emit_channel_send();
        self.emit_channel_recv();
        self.emit_channel_clone_sender();
        self.emit_channel_sender_drop();
        self.emit_channel_receiver_drop();
        // `std::net` (docs/design/NET.md §1): the socket runtime — Linux raw
        // syscalls only (see the `emit_net_*` helpers below).
        self.emit_net_parse_addr();
        self.emit_net_sockaddr();
        self.emit_net_put_u32();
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
        self.emit_panic(
            "ferra_panic_index",
            ".Lferra_index",
            b"index out of bounds\n".len(),
        );
        self.emit_panic("ferra_panic_oom", ".Lferra_oom", b"out of memory\n".len());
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
        if self.is_macos() {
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
        if self.is_macos() {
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

    /// `ferra_alloc(size in %rdi) -> %rax`: mmap one fresh
    /// page-rounded region and return a pointer 8 bytes past its
    /// base; the mapped size is stored at `[ptr - 8]` so
    /// `ferra_free` can munmap it. Never returns null: an mmap
    /// failure (negative return) panics with exit 101.
    /// Clobbers rax, rcx, rdx, rsi, rdi, r8, r9, r10, r11.
    /// `ferra_alloc(size in %rdi) -> %rax`: return a pointer 8
    /// bytes past a page-rounded region; the mapped size is
    /// stored at `[ptr - 8]` so `ferra_free` can munmap it.
    /// Never returns null: an mmap failure (negative return)
    /// panics with exit 101.
    ///
    /// RAM optimisation (slab/arena): requests with
    /// `size + 8 <= 4088` are packed several-per-page into a
    /// bump arena — one 4 KiB page holds many small strings
    /// instead of one string per page. An arena block stores
    /// `size + 8` at `[ptr - 8]` (so `ferra_realloc` still
    /// reads the usable size as `stored - 8`, and the value
    /// is always `< 4096`, which is how `ferra_free` tells
    /// an arena block from a mapped region). `ferra_free` is
    /// a no-op for arena blocks — the compiler is
    /// short-lived, so arena pages leak until exit.
    /// Larger requests use the B9 freelist / mmap path.
    /// Thread-safe: the whole function runs under the
    /// allocator lock (`emit_alloc_lock_acquire` /
    /// `emit_alloc_lock_release`) — the arena bump pointer,
    /// the freelist, and the `mmap` refill are all shared
    /// state (docs/design/NET.md §7 Q16). The refill retry jumps to the
    /// internal `alloc_body` label, not back to the symbol
    /// entry, so the lock is taken exactly once per call.
    /// Mirrors `runtime_alloc` in `codegen_runtime.fer`.
    fn emit_alloc(&mut self) {
        self.sym("ferra_alloc");
        self.emit_alloc_lock_acquire("al_spin", "al_done");
        self.local("alloc_body");
        // Arena fast path: size + 8 <= 4088.
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax
        self.imm8_reg(0, RAX, 8); // add $8, %rax (stored value)
        self.mov_imm32_reg(RCX, 4088);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax
        self.jcc_local(CC_JA, "alloc_big");
        // Block total = (size + 8 + 7) & ~7, 8-aligned.
        self.rr(&[0x89], RAX, RDX); // mov %rax, %rdx
        self.imm8_reg(0, RDX, 7); // add $7, %rdx
        self.imm8_reg(4, RDX, 0xF8); // and $-8, %rdx
        self.load_rip(RCX, "ferra_arena_cur");
        self.rr(&[0x89], RCX, RSI); // mov %rcx, %rsi (block base)
        self.rr(&[0x01], RDX, RCX); // add %rdx, %rcx (new cur)
        self.load_rip(R8, "ferra_arena_end");
        self.rr(&[0x39], R8, RCX); // cmp %r8, %rcx
        self.jcc_local(CC_JA, "arena_refill");
        self.mem_base(&[0x89], RAX, RSI, 0); // mov %rax, (%rsi)
        self.store_rip(RCX, "ferra_arena_cur");
        self.mem_base(&[0x8D], RAX, RSI, 8); // lea 8(%rsi), %rax
        self.jmp_local("alloc_unlock");
        // Refill: map one fresh 4096-byte arena page, then retry.
        // Blocks start 8 bytes past the page base. Linux: `mmap`;
        // Windows: `VirtualAlloc` (NULL on failure, not a negative
        // errno — hence the null check, not a sign check).
        self.local("arena_refill");
        self.push_reg(RDI); // save requested size
        if self.is_windows() {
            self.bytes(&[0x31, 0xC9]); // xor %ecx, %ecx (lpAddress = NULL)
            self.mov_imm32_reg(RDX, 4096); // dwSize
            self.mov_imm32_reg(R8, 0x3000); // MEM_COMMIT|MEM_RESERVE
            self.mov_imm32_reg(R9, 4); // PAGE_READWRITE
            self.win_prologue(0);
            self.win_call("VirtualAlloc");
            self.rr(&[0x85], RAX, RAX); // test %rax, %rax
            self.jcc_code(CC_JE, "ferra_panic_oom"); // NULL on failure
        } else if self.is_macos() {
            // macOS: `_mmap(NULL, 4096, PROT_READ|PROT_WRITE,
            // MAP_PRIVATE|MAP_ANON, -1, 0)`. Failure is MAP_FAILED
            // (-1), not a sign check (a mapped address is never
            // -1). Alignment: `push %rdi` above left rsp%16==0,
            // so the call is aligned.
            self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (addr = NULL)
            self.mov_imm32_reg(RSI, 4096); // length
            self.mov_imm32_reg(RDX, 3); // PROT_READ|PROT_WRITE
            self.mov_imm32_reg(RCX, 0x1002); // MAP_PRIVATE|MAP_ANON
            self.mov_imm32_reg(R8, 0xFFFF_FFFF); // fd = -1
            self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d (offset = 0)
            self.mac_call("mmap");
            self.imm8_reg(7, RAX, 0xFF); // cmp $-1, %rax
            self.jcc_code(CC_JE, "ferra_panic_oom"); // MAP_FAILED
        } else {
            self.mov_imm32_reg(RSI, 4096); // length
            self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (addr = 0)
            self.bytes(&[0xB8, 0x09, 0x00, 0x00, 0x00]); // mov $9, %eax (mmap)
            self.bytes(&[0xBA, 0x03, 0x00, 0x00, 0x00]); // mov $3, %edx (PROT_READ|WRITE)
            self.bytes(&[0x41, 0xBA, 0x22, 0x00, 0x00, 0x00]); // mov $0x22, %r10d (MAP_PRIVATE|ANONYMOUS)
            self.bytes(&[0x49, 0xC7, 0xC0, 0xFF, 0xFF, 0xFF, 0xFF]); // mov $-1, %r8
            self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d (offset = 0)
            self.syscall();
            self.rr(&[0x85], RAX, RAX); // test %rax, %rax
            self.jcc_code(CC_JS, "ferra_panic_oom"); // mmap error is negative
        }
        self.mem_base(&[0x8D], RCX, RAX, 8); // lea 8(%rax), %rcx (cur)
        self.store_rip(RCX, "ferra_arena_cur");
        self.mem_base(&[0x8D], RCX, RAX, 4096); // lea 4096(%rax), %rcx (end)
        self.store_rip(RCX, "ferra_arena_end");
        self.pop_reg(RDI); // requested size
        self.jmp_local("alloc_body"); // retry with a fresh page (lock still held)
        // Freelist fast path (B0 follow-up A): %rax still
        // holds size + 8 from the arena attempt.
        self.local("alloc_big");
        self.mov_imm32_reg(RCX, 4096);
        self.rr(&[0x39], RCX, RAX); // cmp %rcx, %rax
        self.jcc_local(CC_JA, "alloc_mmap");
        self.load_rip(RCX, "ferra_freelist");
        self.rr(&[0x85], RCX, RCX); // test %rcx, %rcx
        self.jcc_local(CC_JE, "alloc_mmap");
        self.mem_base(&[0x8B], RAX, RCX, 0); // mov (%rcx), %rax (next)
        self.store_rip(RAX, "ferra_freelist");
        self.load_rip(RDX, "ferra_freecount");
        self.imm8_reg(5, RDX, 1); // sub $1, %rdx
        self.store_rip(RDX, "ferra_freecount");
        self.mov_imm32_reg(RDX, 4096);
        self.mem_base(&[0x89], RDX, RCX, 0); // mov %rdx, (%rcx) (size)
        self.rr(&[0x89], RCX, RAX); // mov %rcx, %rax
        self.imm8_reg(0, RAX, 8); // add $8, %rax
        self.jmp_local("alloc_unlock");
        // Slow path: map one fresh page-rounded region. Linux:
        // `mmap`; Windows: `VirtualAlloc` (same rounding, same
        // size stored at `[ptr - 8]`).
        self.local("alloc_mmap");
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax
        // add $4103, %rax: size + 8 (header) + 4095 (rounding)
        self.bytes(&[0x48, 0x05, 0x07, 0x10, 0x00, 0x00]);
        // and $-4096, %rax: round down to a page multiple
        self.bytes(&[0x48, 0x25, 0x00, 0xF0, 0xFF, 0xFF]);
        self.push_reg(RAX); // save mapped size
        if self.is_windows() {
            self.rr(&[0x89], RAX, RDX); // mov %rax, %rdx (dwSize)
            self.bytes(&[0x31, 0xC9]); // xor %ecx, %ecx (lpAddress = NULL)
            self.mov_imm32_reg(R8, 0x3000); // MEM_COMMIT|MEM_RESERVE
            self.mov_imm32_reg(R9, 4); // PAGE_READWRITE
            self.win_prologue(0);
            self.win_call("VirtualAlloc");
            self.pop_reg(RCX); // mapped size
            self.rr(&[0x85], RAX, RAX); // test %rax, %rax
            self.jcc_code(CC_JE, "ferra_panic_oom"); // NULL on failure
        } else if self.is_macos() {
            // macOS: `_mmap(NULL, len, PROT_READ|PROT_WRITE,
            // MAP_PRIVATE|MAP_ANON, -1, 0)` — same flags as the
            // arena refill above; failure is MAP_FAILED (-1).
            // `push %rax` above left rsp%16==0, so the call is
            // aligned.
            self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (length)
            self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (addr = NULL)
            self.mov_imm32_reg(RDX, 3); // PROT_READ|PROT_WRITE
            self.mov_imm32_reg(RCX, 0x1002); // MAP_PRIVATE|MAP_ANON
            self.mov_imm32_reg(R8, 0xFFFF_FFFF); // fd = -1
            self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d (offset = 0)
            self.mac_call("mmap");
            self.pop_reg(RCX); // mapped size
            self.imm8_reg(7, RAX, 0xFF); // cmp $-1, %rax
            self.jcc_code(CC_JE, "ferra_panic_oom"); // MAP_FAILED
        } else {
            self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (length)
            self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (addr = 0)
            self.bytes(&[0xB8, 0x09, 0x00, 0x00, 0x00]); // mov $9, %eax (mmap)
            self.bytes(&[0xBA, 0x03, 0x00, 0x00, 0x00]); // mov $3, %edx (PROT_READ|WRITE)
            self.bytes(&[0x41, 0xBA, 0x22, 0x00, 0x00, 0x00]); // mov $0x22, %r10d (MAP_PRIVATE|ANONYMOUS)
            self.bytes(&[0x49, 0xC7, 0xC0, 0xFF, 0xFF, 0xFF, 0xFF]); // mov $-1, %r8
            self.bytes(&[0x45, 0x31, 0xC9]); // xor %r9d, %r9d (offset = 0)
            self.syscall();
            self.pop_reg(RCX); // mapped size
            self.rr(&[0x85], RAX, RAX); // test %rax, %rax
            self.jcc_code(CC_JS, "ferra_panic_oom"); // mmap error is negative
        }
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax)
        self.imm8_reg(0, RAX, 8); // add $8, %rax
        self.local("alloc_unlock");
        self.emit_alloc_lock_release("al_rel_done");
        self.ret();
    }

    /// `ferra_free(ptr in %rdi)`: return the region `ptr` came
    /// from. A null pointer is a no-op. Arena blocks (stored
    /// size `< 4096`) are never returned — a no-op, since the
    /// compiler is short-lived. Exactly-4096-byte regions are
    /// pushed onto the `ferra_freelist` (B0 follow-up A, capped
    /// at 4096 blocks); larger regions are munmapped as
    /// before. Thread-safe: the freelist push/pop and the
    /// `munmap` run under the allocator lock (see
    /// `emit_alloc_lock_acquire`) — the freelist is shared
    /// with `ferra_alloc` (docs/design/NET.md §7 Q16). The null check
    /// runs before the lock is taken, so freeing null never
    /// contends; so does the arena check below — the stored
    /// size is written once at allocation time and never
    /// changes, so a block whose size reads `< 4096` is an
    /// arena block that touches no shared state, and freeing
    /// it takes no lock at all. (A non-arena block re-reads
    /// its size under the lock; the in-lock check below is
    /// belt-and-braces.) Mirrors `runtime_free` in
    /// `codegen_runtime.fer`.
    fn emit_free(&mut self) {
        self.sym("ferra_free");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JE, "free_null");
        self.mem_base(&[0x8B], RSI, RDI, -8); // mov -8(%rdi), %rsi (size)
        self.mov_imm32_reg(RCX, 4096);
        self.rr(&[0x39], RCX, RSI); // cmp %rcx, %rsi
        self.jcc_local(CC_JB, "free_null"); // size < 4096 -> arena block
        self.emit_alloc_lock_acquire("fl_spin", "fl_done");
        self.mem_base(&[0x8B], RSI, RDI, -8); // mov -8(%rdi), %rsi (size)
        self.mov_imm32_reg(RCX, 4096);
        self.rr(&[0x39], RCX, RSI); // cmp %rcx, %rsi
        self.jcc_local(CC_JB, "free_unlock"); // size < 4096 -> arena block
        self.jcc_local(CC_JNE, "free_munmap"); // size != 4096 -> munmap
        self.load_rip(RCX, "ferra_freecount");
        self.mov_imm32_reg(RDX, 4096);
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_local(CC_JAE, "free_munmap"); // count >= 4096 -> munmap
        // Push: block base = ptr - 8; [base] = old head;
        // head = base; count++.
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax
        self.imm8_reg(5, RAX, 8); // sub $8, %rax
        self.load_rip(RCX, "ferra_freelist");
        self.mem_base(&[0x89], RCX, RAX, 0); // mov %rcx, (%rax)
        self.store_rip(RAX, "ferra_freelist");
        self.load_rip(RCX, "ferra_freecount");
        self.imm8_reg(0, RCX, 1); // add $1, %rcx
        self.store_rip(RCX, "ferra_freecount");
        self.jmp_local("free_unlock");
        self.local("free_munmap");
        if self.is_windows() {
            // VirtualFree(base, 0, MEM_RELEASE): frees the whole
            // region; the size must be 0 and the base the region
            // base (ptr - 8).
            self.mem_base(&[0x8D], RCX, RDI, -8); // lea -8(%rdi), %rcx (base)
            self.bytes(&[0x31, 0xD2]); // xor %edx, %edx (dwSize = 0)
            self.mov_imm32_reg(R8, 0x8000); // MEM_RELEASE
            self.win_prologue(0);
            self.win_call("VirtualFree");
        } else if self.is_macos() {
            // macOS: `_munmap(base, len)`; the result is ignored.
            // `free_munmap` is reached by a jump with rsp%16==8,
            // so `push %rax` aligns the stack for the call.
            self.mem_base(&[0x8B], RSI, RDI, -8); // mov -8(%rdi), %rsi (size)
            self.mem_base(&[0x8D], RDI, RDI, -8); // lea -8(%rdi), %rdi (base)
            self.push_reg(RAX);
            self.mac_call("munmap");
            self.pop_reg(RAX);
        } else {
            self.mem_base(&[0x8B], RSI, RDI, -8); // mov -8(%rdi), %rsi (size)
            self.mem_base(&[0x8D], RDI, RDI, -8); // lea -8(%rdi), %rdi (base)
            self.bytes(&[0xB8, 0x0B, 0x00, 0x00, 0x00]); // mov $11, %eax (munmap)
            self.syscall();
        }
        self.local("free_unlock");
        self.emit_alloc_lock_release("fl_rel_done");
        self.ret();
        self.local("free_null");
        self.ret();
    }

    /// `ferra_realloc(ptr in %rdi, size in %rsi) -> %rax`: like
    /// libc realloc, but over `ferra_alloc`/`ferra_free`. Copies
    /// min(old usable size, new size) bytes. A null pointer behaves
    /// like `ferra_alloc`.
    fn emit_realloc(&mut self) {
        self.sym("ferra_realloc");
        self.rr(&[0x85], RDI, RDI); // test %rdi, %rdi
        self.jcc_local(CC_JNE, "re_grow");
        self.rr(&[0x89], RSI, RDI); // mov %rsi, %rdi
        self.jmp_code("ferra_alloc"); // tail call
        self.local("re_grow");
        self.push_reg(RDI); // save old ptr
        self.push_reg(RSI); // save new size
        self.rr(&[0x89], RSI, RDI); // mov %rsi, %rdi
        self.call_sym("ferra_alloc");
        self.rr(&[0x89], RAX, R8); // mov %rax, %r8 (new ptr)
        self.pop_reg(RSI); // new size
        self.pop_reg(R9); // old ptr
        self.mem_base(&[0x8B], RCX, R9, -8); // mov -8(%r9), %rcx (mapped size)
        self.imm8_reg(5, RCX, 8); // sub $8, %rcx (old usable size)
        self.rr(&[0x39], RSI, RCX); // cmp %rsi, %rcx
        self.jcc_local(CC_JBE, "re_copy"); // old usable <= new size
        self.rr(&[0x89], RSI, RCX); // mov %rsi, %rcx (copy new size)
        self.local("re_copy");
        self.rr(&[0x89], R9, RSI); // mov %r9, %rsi (src)
        self.rr(&[0x89], R8, RDI); // mov %r8, %rdi (dst)
        self.bytes(&[0xF3, 0xA4]); // rep movsb
        self.rr(&[0x89], R9, RDI); // mov %r9, %rdi
        self.call_sym("ferra_free");
        self.rr(&[0x89], R8, RAX); // mov %r8, %rax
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
    /// mutex box `[lock:8][value:8]` (lock word 0 = free) and store
    /// the value. Clobbers rax, rcx, rdx, rsi, rdi, r8, r9, r10, r11
    /// (via `ferra_alloc`); preserves rbx.
    /// macOS: the lock word holds a POINTER to a heap-allocated,
    /// initialised `pthread_mutex_t` (see docs/design/WINDOWS-MACOS.md
    /// §4.5.3) — an 8-byte word cannot hold the 64-byte object,
    /// so a second 128-byte arena block holds it.
    fn emit_mutex_new(&mut self) {
        self.sym("ferra_mutex_new");
        self.push_reg(RBX); // save value
        self.rr(&[0x89], RDI, RBX); // mov %rdi, %rbx
        self.mov_imm32_reg(RDI, 16);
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
            self.pop_reg(RBX);
            self.ret();
            return;
        }
        self.mem_base(&[0xC7], 0, RAX, 0); // movq $0, (%rax) (lock)
        self.u32(0);
        self.mem_base(&[0x89], RBX, RAX, 8); // mov %rbx, 8(%rax) (value)
        self.pop_reg(RBX);
        self.ret();
    }

    /// v1.2: `ferra_mutex_lock(box in %rdi)`: acquire the lock
    /// word at offset 0 and return the box in %rax (the guard IS
    /// the box pointer, so the caller reads the protected value
    /// at offset 8). Linux: spin with a locked `xchg` (an atomic
    /// read-modify-write, and a full barrier, so the previous
    /// holder's writes to the protected value are visible), with
    /// a `pause` in the spin loop. Windows: `AcquireSRWLockExclusive`
    /// — the lock word IS an SRWLOCK (8 bytes, zero-initialised,
    /// same layout as the spinlock word), so a contended mutex
    /// blocks in the OS instead of spinning; the channel boxes
    /// share this lock because `SleepConditionVariableSRW` needs
    /// an SRWLOCK. Preserves %rdi (Win64 callee-saved).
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
        self.local("ml_spin");
        self.mov_imm32_reg(RAX, 1); // mov $1, %eax
        self.bytes(&[0x87, 0x07]); // xchg %eax, (%rdi) (implicitly locked)
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JE, "ml_done");
        self.bytes(&[0xF3, 0x90]); // pause
        self.jmp_local("ml_spin");
        self.local("ml_done");
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax (return the box:
        // the guard IS the box pointer, so the caller reads the
        // protected value at offset 8)
        self.ret();
    }

    /// v1.2: `ferra_mutex_unlock(box in %rdi)`: release the lock.
    /// Linux: a locked exchange of 0 (a full barrier, so the
    /// holder's writes to the protected value are visible to the
    /// next holder). Windows: `ReleaseSRWLockExclusive`. A null
    /// pointer is a no-op (a moved-from guard slot is zeroed by
    /// its `Drop`, so a repeated drop is harmless). Preserves %rdi.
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
            self.bytes(&[0x87, 0x07]); // xchg %eax, (%rdi)
        }
        self.local("mu_done");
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
        self.rr(&[0x89], RDI, R13); // mov %rdi, %r13 (box)
        self.rr(&[0x89], RSI, R14); // mov %rsi, %r14 (value)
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
        self.rr(&[0x89], RDI, R13); // mov %rdi, %r13 (box)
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

    /// `std::net`: `ferra_net_parse_addr(str in %rdi) ->
    /// %rax = IPv4 address (memory order: o1 | o2<<8 | o3<<16 |
    /// o4<<24, so a plain u32 store yields network-order bytes),
    /// %rdx = port (host order), %rcx = 1 on success, 0 on
    /// failure`. Accepts `"a.b.c.d:port"` and `"localhost:port"`
    /// (by string comparison, = 127.0.0.1); no DNS, no IPv6.
    /// Pure register code: no calls, no stack use, caller-saved
    /// registers only. On failure `%rax`/`%rdx` are garbage —
    /// callers must check `%rcx` first.
    fn emit_net_parse_addr(&mut self) {
        self.sym("ferra_net_parse_addr");
        // %rsi = string pointer, %r10 = length, %rax = index,
        // %rdi = ip accumulator, %r8 = current value, %r9 =
        // digit count, %rdx = octet index (then port).
        self.rr(&[0x89], RDI, RSI); // mov %rdi, %rsi
        self.mem_base(&[0x8B], R10, RSI, -8); // mov -8(%rsi), %r10 (len)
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
        // Success: %rax = ip, %rdx = port, %rcx = 1.
        self.rr(&[0x89], R8, RDX); // mov %r8, %rdx (port)
        self.rr(&[0x89], RDI, RAX); // mov %rdi, %rax (ip)
        self.mov_imm32_reg(RCX, 1); // ok = 1
        self.ret();
        self.local("pa_fail");
        self.bytes(&[0x31, 0xC9]); // xor %ecx, %ecx (ok = 0)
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
    fn emit_net_tcp_bind(&mut self) {
        self.sym("ferra_net_tcp_bind");
        self.emit_net_frame(80);
        self.mem_rbp(&[0x89], RDI, -8); // mov %rdi, -8(%rbp) (addr)
        self.call_sym("ferra_net_parse_addr");
        self.mem_rbp(&[0x89], RAX, -24); // mov %rax, -24(%rbp) (ip)
        self.mem_rbp(&[0x89], RDX, -32); // mov %rdx, -32(%rbp) (port)
        self.rr(&[0x85], RCX, RCX); // test %rcx, %rcx (ok)
        self.jcc_local(CC_JE, "tb_bad_addr");
        // socket(AF_INET=2, SOCK_STREAM=1, 0).
        self.mov_imm32_reg(RAX, 41);
        self.mov_imm32_reg(RDI, 2);
        self.mov_imm32_reg(RSI, 1);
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
        // bind(fd, sockaddr, 16).
        self.mem_rbp(&[0x8B], RAX, -24); // mov -24(%rbp), %rax (ip)
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.mem_rbp(&[0x8B], RAX, -32); // mov -32(%rbp), %rax (port)
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi
        self.mem_rbp(&[0x8D], RDX, -64); // lea -64(%rbp), %rdx (sockaddr)
        self.call_sym("ferra_net_sockaddr");
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mem_rbp(&[0x8D], RSI, -64); // lea -64(%rbp), %rsi
        self.mov_imm32_reg(RDX, 16);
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
        self.call_sym("ferra_box_new");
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
    fn emit_net_udp_bind(&mut self) {
        self.sym("ferra_net_udp_bind");
        self.emit_net_frame(80);
        self.mem_rbp(&[0x89], RDI, -8); // mov %rdi, -8(%rbp) (addr)
        self.call_sym("ferra_net_parse_addr");
        self.mem_rbp(&[0x89], RAX, -24); // mov %rax, -24(%rbp) (ip)
        self.mem_rbp(&[0x89], RDX, -32); // mov %rdx, -32(%rbp) (port)
        self.rr(&[0x85], RCX, RCX); // test %rcx, %rcx (ok)
        self.jcc_local(CC_JE, "ub_bad_addr");
        // socket(AF_INET=2, SOCK_DGRAM=2, 0).
        self.mov_imm32_reg(RAX, 41);
        self.mov_imm32_reg(RDI, 2);
        self.mov_imm32_reg(RSI, 2);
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
        // bind(fd, sockaddr, 16).
        self.mem_rbp(&[0x8B], RAX, -24); // mov -24(%rbp), %rax (ip)
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.mem_rbp(&[0x8B], RAX, -32); // mov -32(%rbp), %rax (port)
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi
        self.mem_rbp(&[0x8D], RDX, -64); // lea -64(%rbp), %rdx (sockaddr)
        self.call_sym("ferra_net_sockaddr");
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mem_rbp(&[0x8D], RSI, -64); // lea -64(%rbp), %rsi
        self.mov_imm32_reg(RDX, 16);
        self.mov_imm32_reg(RAX, 49); // bind
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "ub_close_err");
        // Box the fd and return Ok.
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.call_sym("ferra_box_new");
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
        self.mem_base(&[0x8B], RDI, RDI, 0); // mov (%rdi), %rdi (fd)
        self.mov_imm32_reg(RAX, 43); // accept
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (no addr)
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx (no addrlen)
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "ta_err");
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (fd)
        self.call_sym("ferra_box_new");
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (payload)
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.call_sym("ferra_enum_new");
        self.ret();
        self.local("ta_err");
        self.lea_rip(RDI, ".Lferra_net_accept_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi (Err payload)
        self.mov_imm32_reg(RDI, 1); // mov $1, %rdi (tag 1 = Err)
        self.call_sym("ferra_enum_new");
        self.ret();
    }

    /// `std::net`: `ferra_net_tcp_connect(addr in %rdi) ->
    /// Result<TcpStream, String>` — `socket` + `connect`. Same
    /// frame layout as the bind helpers.
    fn emit_net_tcp_connect(&mut self) {
        self.sym("ferra_net_tcp_connect");
        self.emit_net_frame(80);
        self.mem_rbp(&[0x89], RDI, -8); // mov %rdi, -8(%rbp) (addr)
        self.call_sym("ferra_net_parse_addr");
        self.mem_rbp(&[0x89], RAX, -24); // mov %rax, -24(%rbp) (ip)
        self.mem_rbp(&[0x89], RDX, -32); // mov %rdx, -32(%rbp) (port)
        self.rr(&[0x85], RCX, RCX); // test %rcx, %rcx (ok)
        self.jcc_local(CC_JE, "tc_bad_addr");
        // socket(AF_INET=2, SOCK_STREAM=1, 0).
        self.mov_imm32_reg(RAX, 41);
        self.mov_imm32_reg(RDI, 2);
        self.mov_imm32_reg(RSI, 1);
        self.bytes(&[0x31, 0xD2]); // xor %edx, %edx
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "tc_conn_err");
        self.mem_rbp(&[0x89], RAX, -16); // mov %rax, -16(%rbp) (fd)
        // connect(fd, sockaddr, 16).
        self.mem_rbp(&[0x8B], RAX, -24); // mov -24(%rbp), %rax (ip)
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.mem_rbp(&[0x8B], RAX, -32); // mov -32(%rbp), %rax (port)
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi
        self.mem_rbp(&[0x8D], RDX, -64); // lea -64(%rbp), %rdx (sockaddr)
        self.call_sym("ferra_net_sockaddr");
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.mem_rbp(&[0x8D], RSI, -64); // lea -64(%rbp), %rsi
        self.mov_imm32_reg(RDX, 16);
        self.mov_imm32_reg(RAX, 42); // connect
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "tc_close_err");
        // Box the fd and return Ok.
        self.mem_rbp(&[0x8B], RDI, -16); // mov -16(%rbp), %rdi (fd)
        self.call_sym("ferra_box_new");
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
        self.jcc_local(CC_JS, "tr_read_err");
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
        self.local("tr_read_err");
        self.mem_rbp(&[0x8B], RDI, -32); // mov -32(%rbp), %rdi (vec)
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_read_err");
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
        self.jcc_local(CC_JLE, "tw_err");
        self.mem_rbp(&[0x01], RAX, -48); // add %rax, -48(%rbp) (done += n)
        self.jmp_local("tw_loop");
        self.local("tw_free_ok");
        self.mem_rbp(&[0x8B], RDI, -40); // mov -40(%rbp), %rdi (packed)
        self.call_sym("ferra_free");
        self.local("tw_ok");
        self.emit_net_ok_unit_ret();
        self.local("tw_err");
        self.mem_rbp(&[0x8B], RDI, -40); // mov -40(%rbp), %rdi (packed)
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_write_err");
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
        self.jcc_local(CC_JLE, "ts_err");
        self.mem_rbp(&[0x01], RAX, -40); // add %rax, -40(%rbp) (done += n)
        self.jmp_local("ts_loop");
        self.local("ts_ok");
        self.emit_net_ok_unit_ret();
        self.local("ts_err");
        self.emit_net_err(".Lferra_net_write_err");
    }

    /// `std::net`: `ferra_net_udp_send_to(socket box in %rdi,
    /// slots in %rsi, len in %rdx, addr in %rcx) -> Result<i32,
    /// String>` — pack the `Vec<u8>` slots, then loop `sendto`
    /// until everything is out (a `sendto` returning 0 is an
    /// error). An empty payload sends one empty datagram and
    /// returns 0. Frame (96 bytes): -8 box, -16 fd, -24 slots,
    /// -32 len, -40 addr, -48 ip, -56 port, -64 packed,
    /// -72 done, -96 sockaddr (16 bytes).
    fn emit_net_udp_send_to(&mut self) {
        self.sym("ferra_net_udp_send_to");
        self.emit_net_frame(96);
        self.mem_rbp(&[0x89], RDI, -8); // mov %rdi, -8(%rbp) (box)
        self.mem_rbp(&[0x89], RSI, -24); // mov %rsi, -24(%rbp) (slots)
        self.mem_rbp(&[0x89], RDX, -32); // mov %rdx, -32(%rbp) (len)
        self.mem_rbp(&[0x89], RCX, -40); // mov %rcx, -40(%rbp) (addr)
        self.mem_rbp(&[0x8B], RDI, -40); // mov -40(%rbp), %rdi (addr)
        self.call_sym("ferra_net_parse_addr");
        self.mem_rbp(&[0x89], RAX, -48); // mov %rax, -48(%rbp) (ip)
        self.mem_rbp(&[0x89], RDX, -56); // mov %rdx, -56(%rbp) (port)
        self.rr(&[0x85], RCX, RCX); // test %rcx, %rcx (ok)
        self.jcc_local(CC_JE, "us_bad_addr");
        // fd = *box.
        self.mem_rbp(&[0x8B], RAX, -8); // mov -8(%rbp), %rax (box)
        self.mem_base(&[0x8B], RAX, RAX, 0); // mov (%rax), %rax (fd)
        self.mem_rbp(&[0x89], RAX, -16); // mov %rax, -16(%rbp) (fd)
        // Build the destination sockaddr.
        self.mem_rbp(&[0x8B], RAX, -48); // mov -48(%rbp), %rax (ip)
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi
        self.mem_rbp(&[0x8B], RAX, -56); // mov -56(%rbp), %rax (port)
        self.rr(&[0x89], RAX, RSI); // mov %rax, %rsi
        self.mem_rbp(&[0x8D], RDX, -96); // lea -96(%rbp), %rdx (sockaddr)
        self.call_sym("ferra_net_sockaddr");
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
        self.mem_rbp(&[0x8D], R8, -96); // lea -96(%rbp), %r8 (sockaddr)
        self.mov_imm32_reg(R9, 16); // addrlen
        self.mov_imm32_reg(RAX, 44); // sendto
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JLE, "us_err");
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
        self.mem_rbp(&[0x8D], R8, -96); // lea -96(%rbp), %r8 (sockaddr)
        self.mov_imm32_reg(R9, 16); // addrlen
        self.mov_imm32_reg(RAX, 44); // sendto
        self.syscall();
        self.rr(&[0x85], RAX, RAX); // test %rax, %rax
        self.jcc_local(CC_JS, "us_err_no_free");
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (sent = 0)
        self.emit_net_ok_ret();
        self.local("us_err");
        self.mem_rbp(&[0x8B], RDI, -64); // mov -64(%rbp), %rdi (packed)
        self.call_sym("ferra_free");
        self.local("us_err_no_free");
        self.emit_net_err(".Lferra_net_send_err");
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
        self.jcc_local(CC_JS, "ur_recv_err");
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
        self.local("ur_recv_err");
        self.mem_rbp(&[0x8B], RDI, -32); // mov -32(%rbp), %rdi (vec)
        self.call_sym("ferra_free");
        self.emit_net_err(".Lferra_net_recv_err");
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

    /// Windows: `CreateFileA(path in %rcx, access in %rdx, share=0,
    /// security=NULL, disposition, FILE_ATTRIBUTE_NORMAL, NULL) ->
    /// %rax (HANDLE)`. The path and access must already be in
    /// rcx/rdx. 3 stack args (disposition, attributes, template).
    fn win_create_file(&mut self, disposition: u32) {
        self.bytes(&[0x45, 0x31, 0xC0]); // xor %r8d, %r8d (dwShareMode = 0)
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
    fn emit_write_to_string_windows(&mut self) {
        self.sym("ferra_write_to_string");
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 48); // sub $48, %rsp
        self.mem_rbp(&[0x89], RSI, -24); // mov %rsi, -24(%rbp) (content)
        self.mem_base(&[0x8B], RAX, RSI, -8); // mov -8(%rsi), %rax (len)
        self.mem_rbp(&[0x89], RAX, -32); // mov %rax, -32(%rbp)
        self.call_sym("ferra_path_to_cstr");
        self.mem_rbp(&[0x89], RAX, -16); // pathbuf
        self.mem_rbp(&[0x8B], RCX, -16); // lpFileName
        self.mov_imm32_reg(RDX, 0x4000_0000); // GENERIC_WRITE
        self.win_create_file(2); // CREATE_ALWAYS
        self.win_check_handle("wws_open_err");
        self.mem_rbp(&[0x89], RAX, -8); // handle
        self.mem_rbp(&[0xC7], 0, -40);
        self.u32(0); // movq $0, -40(%rbp) (written)
        self.local("wws_loop");
        self.mem_rbp(&[0x8B], RAX, -40); // written
        self.mem_rbp(&[0x3B], RAX, -32); // cmp -32(%rbp), %rax
        self.jcc_local(CC_JAE, "wws_done"); // written >= len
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
        self.jcc_local(CC_JE, "wws_write_err");
        self.mem_rbp(&[0x8B], RAX, -48); // bytes written (a DWORD:
        self.zext_eax(); // zero-extend it — see `zext_eax`)
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JE, "wws_write_err"); // 0 bytes: no progress
        self.mem_rbp(&[0x01], RAX, -40); // add %rax, -40(%rbp) (written += n)
        self.jmp_local("wws_loop");
        self.local("wws_done");
        self.mem_rbp(&[0x8B], RDI, -8); // CloseHandle(handle)
        self.win_close_handle();
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (payload unused)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("wws_open_err");
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_open_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("wws_write_err");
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
    fn emit_write_bytes_windows(&mut self) {
        self.sym("ferra_write_bytes");
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 48); // sub $48, %rsp
        self.mem_rbp(&[0x89], RSI, -24); // mov %rsi, -24(%rbp) (data)
        self.mem_rbp(&[0x89], RDX, -32); // mov %rdx, -32(%rbp) (len)
        self.call_sym("ferra_path_to_cstr");
        self.mem_rbp(&[0x89], RAX, -16); // pathbuf
        self.mem_rbp(&[0x8B], RCX, -16); // lpFileName
        self.mov_imm32_reg(RDX, 0x4000_0000); // GENERIC_WRITE
        self.win_create_file(2); // CREATE_ALWAYS
        self.win_check_handle("wwb_open_err");
        self.mem_rbp(&[0x89], RAX, -8); // handle
        self.mem_rbp(&[0xC7], 0, -40);
        self.u32(0); // movq $0, -40(%rbp) (i)
        self.local("wwb_loop");
        self.mem_rbp(&[0x8B], RAX, -40); // i
        self.mem_rbp(&[0x3B], RAX, -32); // cmp -32(%rbp), %rax
        self.jcc_local(CC_JAE, "wwb_done"); // i >= len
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
        self.jcc_local(CC_JE, "wwb_write_err");
        self.mem_rbp(&[0x8B], RAX, -48); // count (a DWORD:
        self.zext_eax(); // zero-extend it — see `zext_eax`)
        self.rr(&[0x85], RAX, RAX);
        self.jcc_local(CC_JE, "wwb_write_err");
        self.mem_rbp(&[0xFF], 0, -40); // incq -40(%rbp) (i += 1)
        self.jmp_local("wwb_loop");
        self.local("wwb_done");
        self.mem_rbp(&[0x8B], RDI, -8); // CloseHandle(handle)
        self.win_close_handle();
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.bytes(&[0x31, 0xFF]); // xor %edi, %edi (tag 0 = Ok)
        self.bytes(&[0x31, 0xF6]); // xor %esi, %esi (payload unused)
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("wwb_open_err");
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_open_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("wwb_write_err");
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
        self.win_create_file(3); // OPEN_EXISTING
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
    fn emit_write_to_string(&mut self) {
        if self.is_windows() {
            return self.emit_write_to_string_windows();
        }
        self.sym("ferra_write_to_string");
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
            self.mov_imm32_reg(RSI, 0x601); // macOS O_WRONLY|O_CREAT|O_TRUNC
            self.mov_imm32_reg(RDX, 420); // mode 0644
            self.mac_call("open");
            self.imm8_reg(7, RAX, 0xFF); // cmp $-1, %rax
            self.jcc_local(CC_JE, "fws_open_err");
        } else {
            self.mov_imm32_reg(RSI, 577);
            self.mov_imm32_reg(RDX, 420);
            self.mov_imm32_reg(RAX, 2); // SYS_open
            self.syscall();
            self.rr(&[0x85], RAX, RAX);
            self.jcc_local(CC_JS, "fws_open_err");
        }
        self.mem_rbp(&[0x89], RAX, -8); // fd
        self.mem_rbp(&[0xC7], 0, -40);
        self.u32(0); // movq $0, -40(%rbp) (written)
        self.local("fws_loop");
        self.mem_rbp(&[0x8B], RAX, -40); // written
        self.mem_rbp(&[0x3B], RAX, -32); // cmp -32(%rbp), %rax
        self.jcc_local(CC_JAE, "fws_done"); // written >= len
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
        self.jcc_local(CC_JLE, "fws_write_err");
        self.mem_rbp(&[0x01], RAX, -40); // add %rax, -40(%rbp) (written += n)
        self.jmp_local("fws_loop");
        self.local("fws_done");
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
        self.local("fws_open_err");
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_open_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("fws_write_err");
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
    fn emit_write_bytes(&mut self) {
        if self.is_windows() {
            return self.emit_write_bytes_windows();
        }
        self.sym("ferra_write_bytes");
        self.b(0x55); // push %rbp
        self.rr(&[0x89], RSP, RBP); // mov %rsp, %rbp
        self.imm8_reg(5, RSP, 48); // sub $48, %rsp
        self.mem_rbp(&[0x89], RSI, -24); // mov %rsi, -24(%rbp) (data)
        self.mem_rbp(&[0x89], RDX, -32); // mov %rdx, -32(%rbp) (len)
        self.call_sym("ferra_path_to_cstr");
        self.mem_rbp(&[0x89], RAX, -16); // pathbuf
        self.mem_rbp(&[0x8B], RDI, -16); // open(pathbuf, O_WRONLY|O_CREAT|O_TRUNC, 0644)
        if self.is_macos() {
            self.mov_imm32_reg(RSI, 0x601); // macOS O_WRONLY|O_CREAT|O_TRUNC
            self.mov_imm32_reg(RDX, 420); // mode 0644
            self.mac_call("open");
            self.imm8_reg(7, RAX, 0xFF); // cmp $-1, %rax
            self.jcc_local(CC_JE, "fwb_open_err");
        } else {
            self.mov_imm32_reg(RSI, 577);
            self.mov_imm32_reg(RDX, 420);
            self.mov_imm32_reg(RAX, 2); // SYS_open
            self.syscall();
            self.rr(&[0x85], RAX, RAX);
            self.jcc_local(CC_JS, "fwb_open_err");
        }
        self.mem_rbp(&[0x89], RAX, -8); // fd
        self.mem_rbp(&[0xC7], 0, -40);
        self.u32(0); // movq $0, -40(%rbp) (i)
        self.local("fwb_loop");
        self.mem_rbp(&[0x8B], RAX, -40); // i
        self.mem_rbp(&[0x3B], RAX, -32); // cmp -32(%rbp), %rax
        self.jcc_local(CC_JAE, "fwb_done"); // i >= len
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
        self.jcc_local(CC_JLE, "fwb_write_err");
        self.mem_rbp(&[0xFF], 0, -40); // incq -40(%rbp) (i += 1)
        self.jmp_local("fwb_loop");
        self.local("fwb_done");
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
        self.local("fwb_open_err");
        self.mem_rbp(&[0x8B], RDI, -16); // free(pathbuf)
        self.call_sym("ferra_free");
        self.lea_rip(RDI, ".Lferra_open_err");
        self.call_sym("ferra_string_from");
        self.rr(&[0x89], RAX, RSI); // Err payload
        self.mov_imm32_reg(RDI, 1); // tag 1 = Err
        self.call_sym("ferra_enum_new");
        self.b(0xC9); // leave
        self.ret();
        self.local("fwb_write_err");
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
    /// %rbx (like `ferra_args`). Windows/macOS: returns `Err`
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

    /// LSP port (P0): `ferra_read_stdin_line() -> %rax`: read
    /// one line from stdin (fd 0), one byte per `read` syscall
    /// (headers are short; correctness over throughput),
    /// returning a `Result<String, String>` box. The line is
    /// returned without its trailing `\n` (and without a
    /// trailing `\r`, since LSP headers end `\r\n`); a final
    /// line with no trailing newline is also `Ok`. EOF before
    /// any byte is `Err("eof")`; a read failure is
    /// `Err("cannot read stdin")`. Frame slots (from %rbp):
    /// -16 buf, -24 cap, -32 len. Windows/macOS: returns
    /// `Err` (P0 precedent).
    fn emit_read_stdin_line(&mut self) {
        self.sym("ferra_read_stdin_line");
        if self.is_windows() || self.is_macos() {
            self.lea_rip(RDI, ".Lferra_stdin_read_err");
            self.call_sym("ferra_string_from");
            self.rr(&[0x89], RAX, RSI); // Err payload
            self.mov_imm32_reg(RDI, 1); // tag 1 = Err
            self.call_sym("ferra_enum_new");
            self.ret();
            return;
        }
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
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (SYS_read = 0)
        self.syscall();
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
    /// -8 n, -16 buf, -24 len. Windows/macOS: returns `Err`
    /// (P0 precedent).
    fn emit_read_stdin_bytes(&mut self) {
        self.sym("ferra_read_stdin_bytes");
        if self.is_windows() || self.is_macos() {
            self.lea_rip(RDI, ".Lferra_stdin_read_err");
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
        self.bytes(&[0x31, 0xC0]); // xor %eax, %eax (SYS_read = 0)
        self.syscall();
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
                self.b(modrm(0, dest_reg, addr_reg));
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
                self.b(modrm(0, src_reg, addr_reg));
            }
            16 => {
                self.b(0x66);
                self.b(rex(false, src_reg >= 8, addr_reg >= 8));
                self.b(0x89);
                self.b(modrm(0, src_reg, addr_reg));
            }
            32 => {
                self.b(rex(false, src_reg >= 8, addr_reg >= 8));
                self.b(0x89);
                self.b(modrm(0, src_reg, addr_reg));
            }
            _ => {
                self.b(rex(true, src_reg >= 8, addr_reg >= 8));
                self.b(0x89);
                self.b(modrm(0, src_reg, addr_reg));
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
        let scratch: Vec<u8> = [R10, 11, 12, 13, 14, 15, RAX, RCX, RDX, RBX, RSI, RDI, R8, R9]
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

    /// v3.1.0: the bump allocator (docs/design/V3.1.md §6.4). Heap
    /// `[__ferra_heap_start, __ferra_heap_end)`; `ferra_heap_cur`
    /// in `.data`, initialised to `__ferra_heap_start`.
    /// `ferra_alloc(size)`: `size = align_up(size + 8, 8)`; if
    /// `ferra_heap_cur + size > __ferra_heap_end` -> `ferra_oom()`;
    /// store the size at `[ptr]`, return `ptr + 8` (the same
    /// `[ptr - 8]` header convention as hosted).
    fn emit_alloc_bump(&mut self) {
        self.sym("ferra_alloc");
        self.load_rip(RAX, "ferra_heap_cur"); // cur
        self.imm8_reg(0, RDI, 8); // add $8, %rdi (size + 8)
        self.imm8_reg(0, RDI, 7); // add $7, %rdi
        self.imm8_reg(4, RDI, 0xF8); // and $-8, %rdi (align 8)
        // lea (%rax,%rdi), %rcx — new cur (raw bytes: 48 8D 0C 38).
        self.bytes(&[0x48, 0x8D, 0x0C, 0x38]);
        self.movabs_sym(RDX, "__ferra_heap_end");
        self.rr(&[0x39], RDX, RCX); // cmp %rdx, %rcx
        self.jcc_code(CC_JA, "ferra_oom");
        self.store_rip(RCX, "ferra_heap_cur");
        self.mem_base(&[0x89], RDI, RAX, 0); // mov %rdi, (%rax) (size header)
        self.mem_base(&[0x8D], RAX, RAX, 8); // lea 8(%rax), %rax
        self.ret();
    }

    /// v3.1.0: `ferra_free` is always a no-op (docs/design/V3.1.md §6.4).
    fn emit_free_noop(&mut self) {
        self.sym("ferra_free");
        self.ret();
    }

    /// v3.1.0: `ferra_realloc(ptr, new_size)` — bump-allocate fresh,
    /// copy `min(old_size, new_size)`, leak the old block.
    fn emit_realloc_bump(&mut self) {
        self.sym("ferra_realloc");
        self.push_reg(RDI); // old ptr
        self.push_reg(RSI); // new size
        self.rr(&[0x89], RSI, RDI); // mov %rsi, %rdi (new size)
        self.call_sym("ferra_alloc"); // rax = new ptr
        self.pop_reg(RCX); // new size
        self.pop_reg(RSI); // old ptr
        self.rr(&[0x85], RSI, RSI); // test %rsi, %rsi
        self.jcc_local(CC_JE, "re_done");
        self.mem_base(&[0x8B], RDX, RSI, -8); // mov -8(%rsi), %rdx (old size)
        self.rr(&[0x39], RCX, RDX); // cmp %rcx, %rdx
        self.jcc_local(CC_JBE, "re_copy");
        self.rr(&[0x89], RCX, RDX); // mov %rcx, %rdx (copy new size)
        self.local("re_copy");
        self.rr(&[0x89], RAX, RDI); // mov %rax, %rdi (dst)
        self.bytes(&[0xF3, 0xA4]); // rep movsb
        self.local("re_done");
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
        self.data_buf.extend_from_slice(&[0u8; 48]);
        self.data2.insert("ferra_heap_cur".to_string(), 0);
        self.data2.insert("__ferra_boot_info".to_string(), 8);
        self.data2.insert("__ferra_panic_info".to_string(), 16);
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
        let stack_top = bss_vaddr + opts.stack_size;
        let heap_start = opts.heap_start.unwrap_or(stack_top);
        let heap_end = heap_start + opts.heap_size;
        // `ferra_heap_cur` starts at `__ferra_heap_start`.
        self.data_buf[0..8]
            .copy_from_slice(&heap_start.to_le_bytes());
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
            let bss_end = bss_vaddr + opts.stack_size;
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
    let bss_size = opts.stack_size as usize;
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
            }],
            strings: vec![],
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
