// ARM64 (AArch64, macOS / Apple Silicon) code generator.
//
// Dead code is expected until phase 4 wires `emit_arm64_program`
// into a CLI target: the emitter is public API for that phase and
// has no caller yet, so the whole graph reads as dead in the
// non-test build. Remove this allow once phase 4 lands.
#![allow(dead_code)]
//
// Mirrors the x86-64 `Emitter` in `src/elf.rs` but emits AArch64 machine code
// through the low-level word encoder in `src/arm64.rs` (imported here as
// `LowEmitter` to avoid a name clash with this struct).
//
// The emitter produces position-independent-ish code: every cross-symbol
// reference is emitted as a placeholder word and recorded as an
// `Arm64Fixup`. `emit_arm64_program` resolves all fixups against a
// provisional layout (see `MAC64_TEXT_VADDR` and `resolve_fixups`) so the
// emitted bytes can be verified with capstone without a Mach-O linker.
// Phase 4 (Mach-O writer) re-resolves the retained fixup list against the
// real `__TEXT`/`__stubs`/`__const`/`__DATA` layout; the provisional
// addresses are never part of the final file.
//
// Conventions (see docs/design/WINDOWS-MACOS.md §2.6):
// - AAPCS64: args in x0-x7, extras on the stack (16-byte aligned), the
//   hidden struct-return out-pointer in x8 (it does NOT consume an
//   argument slot), result in x0. Floats travel as f64 bit patterns in
//   general registers and frame slots, exactly like the x86-64 emitter
//   (which never distinguishes float temps at call sites); FP operations
//   move the bits through d0/d1 with `fmov`.
// - One 8-byte frame slot per IR temp, addressed off x29. `slot_addr`
//   materialises arbitrary slot addresses in x9.
// - Scratch registers: x9-x15 only. x16/x17 are stub scratch and never
//   hold live values across a call; x18 is never touched; x19-x22 are
//   callee-saved (used in the runtime helpers).
// - SP is 16-byte aligned at every `BL`. All saves are paired 16-byte
//   `stp`/`ldp`; a single value is pushed as `(reg, XZR)`.

use crate::arm64::{
    enc_add_imm, enc_adrp_from_pc, enc_b_from_pc, enc_bcond_from_pc, enc_bl_from_pc,
    enc_cbnz_from_pc, enc_cbz_from_pc, enc_csinc, Arm64Emitter as LowEmitter, Cond, MemSize,
    Shift, SP, X0, X1, X2, X3, X4, X5, X8, X9, X10, X11, X12, X13, X14, X15, X16,
    X19, X20, X21, X22, X23, X24, X29, X30, XZR,
};
use crate::ir::{DropKind, IrBinOp, IrInstr, IrProgram, IrUnOp, LabelId, PrintKind, Temp};
use std::collections::HashMap;

/// Mach-O `__TEXT` base for the provisional layout (matches §2.6.5:
/// the segment loads at `0x1_0000_0000` and `__text` starts at file
/// offset `0x4000`, i.e. vaddr `0x100004000`).
pub const MAC64_TEXT_VADDR: u64 = 0x1_0000_0000;
/// File offset of `__text` in the provisional layout.
pub const MAC64_TEXT_OFF: u64 = 0x4000;

/// The 23 libSystem imports (v4.11 adds `clock_gettime` for
/// `std::time`). The list holds bare names (no leading
/// underscore); the Mach-O writer adds the underscore.
pub const MAC64_IMPORTS: &[&str] = &[
    "chmod",
    "clock_gettime",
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
    "pthread_mutex_trylock",
    "pthread_mutex_unlock",
    "read",
    "write",
];

/// The writable tail that lives at the end of the rodata buffer in
/// this emitter (same names, order and sizes as the ELF
/// `build_rodata` tail; allocator v2, docs/design/ALLOC-V2.md).
/// On real macOS phase 4 places it in `__DATA.__data` after the
/// 8-byte `__dyld_private` word; the offsets here are relative to the
/// start of the rodata buffer. Each entry is (name, byte size);
/// `ferra_buckets` is the 640-entry size-class free-list table.
pub const MAC64_DATA_QUADS: &[(&str, usize)] = &[
    ("ferra_argc", 8),
    ("ferra_argv", 8),
    ("ferra_buckets", 5120),
    ("ferra_arena_cur", 8),
    ("ferra_arena_end", 8),
    ("ferra_alloc_lock", 8),
    ("ferra_q_ring", 8),
    ("ferra_q_head", 8),
    ("ferra_q_tail", 8),
    ("ferra_q_count", 8),
    ("ferra_q_bytes", 8),
];

/// Byte length of the writable tail (5200 bytes). The Mach-O
/// writer (`src/arm64_macho.rs`) derives its `__data` layout from
/// this instead of a literal.
pub const MAC64_DATA_QUADS_BYTES: usize = 5200;

/// Size of one lazy `__stubs` entry: `adrp` + `ldr` + `br` = 12 bytes.
pub const MAC64_STUB_SIZE: usize = 12;

/// The shape of the instruction at a fixup site, i.e. how the target
/// address must be patched in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arm64BranchForm {
    /// `BL` (26-bit PC-relative).
    Bl,
    /// `B` (26-bit PC-relative).
    B,
    /// `B.cond` (19-bit PC-relative).
    Bcond(Cond),
    /// `CBZ` (19-bit PC-relative); the bool is `sf64` (true = 64-bit).
    Cbz(bool),
    /// `CBNZ` (19-bit PC-relative); the bool is `sf64`.
    Cbnz(bool),
    /// An `ADRP` + `ADD` pair: `ADRP rd, page` at `pos`, then
    /// `ADD rd, rd, #page_offset` at `add_off`.
    AdrpAdd { add_off: usize },
}

/// What a fixup points at. Mirrors the `Target` enum in `src/elf.rs`.
/// `Local` carries an owned `String` (not `&'static str`) so generated
/// labels (e.g. the memcpy loop of a particular call site) can be unique.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Arm64FixupKind {
    /// A user function or runtime helper (code offset in `symbols`).
    Code(String),
    /// A rodata symbol (offset in `data`); resolved as ADRP+ADD.
    Data(String),
    /// An IR label inside function `usize` (offset in `labels`).
    Label(usize, LabelId),
    /// A local (generated) label inside the current function.
    Local(String),
    /// A libSystem import; resolves to the `__stubs` slot address.
    Import(String),
}

/// One unresolved (or resolved) reference from the code to a target.
#[derive(Debug, Clone)]
pub struct Arm64Fixup {
    /// Byte offset of the placeholder word in the code.
    pub pos: usize,
    /// What the fixup points at.
    pub kind: Arm64FixupKind,
    /// How the placeholder must be patched.
    pub branch: Arm64BranchForm,
    /// Function name scoping a `Local` fixup (empty otherwise).
    pub scope: String,
    /// Set by `resolve_fixups`.
    pub resolved: bool,
}

/// Output of `emit_arm64_program`. `code` is the raw `__text` bytes;
/// `rodata` is the `__const` bytes (interned strings + the six writable
/// quads at the tail). `symbols` maps function/helper names to byte
/// offsets in `code`; `data_quads` gives the rodata offset of each
/// writable quad. `stubs_vaddr`/`rodata_vaddr`/`text_vaddr` document the
/// provisional layout the fixups were resolved against (phase 4
/// re-resolves `fixups` against the real layout). `labels`,
/// `locals` and `data` are the offset maps the phase-4 writer
/// needs to re-resolve the retained `fixups` (the provisional
/// resolution already patched the code, so the maps — not the
/// patched words — are the source of truth for the targets).
#[derive(Debug, Clone)]
pub struct Arm64Output {
    pub code: Vec<u8>,
    pub rodata: Vec<u8>,
    pub data_quads: Vec<(String, u64)>,
    pub symbols: HashMap<String, usize>,
    pub labels: HashMap<(usize, LabelId), usize>,
    pub locals: HashMap<(String, String), usize>,
    pub data: HashMap<String, usize>,
    pub imports: Vec<String>,
    pub fixups: Vec<Arm64Fixup>,
    pub text_vaddr: u64,
    pub rodata_vaddr: u64,
    pub stubs_vaddr: u64,
}

/// The ARM64 code generator. `enc` is the low-level word emitter from
/// `src/arm64.rs`; the other fields accumulate the program being built.
pub struct Arm64Emitter {
    enc: LowEmitter,
    /// Function/helper name -> byte offset in `code`.
    syms: HashMap<String, usize>,
    /// (function index, label id) -> byte offset in `code`.
    labels: HashMap<(usize, LabelId), usize>,
    /// (function name, local label name) -> byte offset in `code`.
    locals: HashMap<(String, String), usize>,
    fixups: Vec<Arm64Fixup>,
    rodata: Vec<u8>,
    /// Rodata symbol -> byte offset in `rodata`.
    data: HashMap<String, usize>,
    /// Name of the function/helper currently being emitted; scopes
    /// `Local` fixups and local labels.
    cur_fn: String,
    /// Index of the user function currently being emitted (for `Label`).
    cur_fn_idx: usize,
    /// Frame size of the user function currently being emitted (epilogue).
    cur_frame: usize,
    /// Counter for fresh unique local labels.
    local_counter: usize,
}

fn align16(n: usize) -> usize {
    (n + 15) & !15
}

impl Arm64Emitter {
    pub fn new() -> Self {
        Arm64Emitter {
            enc: LowEmitter::new(),
            syms: HashMap::new(),
            labels: HashMap::new(),
            locals: HashMap::new(),
            fixups: Vec::new(),
            rodata: Vec::new(),
            data: HashMap::new(),
            cur_fn: String::new(),
            cur_fn_idx: 0,
            cur_frame: 0,
            local_counter: 0,
        }
    }

    fn pos(&self) -> usize {
        self.enc.len()
    }

    fn word(&mut self, w: u32) {
        self.enc.word(w);
    }

    /// Record a symbol at the current code position and make it the
    /// current local-label scope.
    fn sym(&mut self, name: &str) {
        self.syms.insert(name.to_string(), self.pos());
        self.cur_fn = name.to_string();
    }

    /// Record a local label at the current code position.
    fn local(&mut self, name: &str) {
        self.locals
            .insert((self.cur_fn.clone(), name.to_string()), self.pos());
    }

    /// A fresh unique local-label base name with the given prefix.
    fn fresh_tag(&mut self, prefix: &str) -> String {
        let n = self.local_counter;
        self.local_counter += 1;
        format!("{prefix}{n}")
    }

    // -- register / stack primitives -------------------------------------

    fn mov_imm(&mut self, rd: u8, value: u64) {
        self.enc.mov_imm64(rd, value);
    }

    fn mov_reg(&mut self, rd: u8, rn: u8) {
        self.enc.mov_reg(true, rd, rn);
    }

    fn zero_reg(&mut self, rd: u8) {
        self.enc.mov_reg(true, rd, XZR);
    }

    /// `sub sp, sp, #n` (n decomposed: 4096-chunks via shift-12 + rest).
    fn sub_sp(&mut self, mut n: usize) -> Result<(), String> {
        while n >= 4096 {
            self.enc.sub_imm(true, SP, SP, 1, true)?;
            n -= 4096;
        }
        if n > 0 {
            self.enc.sub_imm(true, SP, SP, n as u32, false)?;
        }
        Ok(())
    }

    /// `add sp, sp, #n`.
    fn add_sp(&mut self, mut n: usize) -> Result<(), String> {
        while n >= 4096 {
            self.enc.add_imm(true, SP, SP, 1, true)?;
            n -= 4096;
        }
        if n > 0 {
            self.enc.add_imm(true, SP, SP, n as u32, false)?;
        }
        Ok(())
    }

    /// Standard frame prologue for a helper with `frame` bytes of locals:
    /// `stp x29, x30, [sp, #-16]!; mov x29, sp; sub sp, sp, #frame`.
    fn frame_prologue(&mut self, frame: usize) -> Result<(), String> {
        self.enc.stp_pre(true, X29, X30, SP, -16)?;
        self.enc.add_imm(true, X29, SP, 0, false)?;
        self.sub_sp(frame)?;
        Ok(())
    }

    /// Matching epilogue: `add sp, sp, #frame; ldp x29, x30, [sp], #16; ret`.
    fn frame_epilogue(&mut self, frame: usize) -> Result<(), String> {
        self.add_sp(frame)?;
        self.enc.ldp_post(true, X29, X30, SP, 16)?;
        self.enc.ret();
        Ok(())
    }

    /// Push two registers as one 16-byte pair (SP stays aligned).
    fn push2(&mut self, a: u8, b: u8) -> Result<(), String> {
        self.enc.stp_pre(true, a, b, SP, -16)?;
        Ok(())
    }

    /// Pop a 16-byte pair pushed with `push2`.
    fn pop2(&mut self, a: u8, b: u8) -> Result<(), String> {
        self.enc.ldp_post(true, a, b, SP, 16)?;
        Ok(())
    }

    /// Push a single register (paired with XZR so SP stays aligned).
    fn push1(&mut self, a: u8) -> Result<(), String> {
        self.push2(a, XZR)
    }

    /// Pop a single register pushed with `push1`.
    fn pop1(&mut self, a: u8) -> Result<(), String> {
        self.pop2(a, XZR)
    }

    // -- frame slots (user functions, off x29) ---------------------------

    /// Byte offset of temp `t` from x29: slot `t` is at `[x29, #-8*(t+1)]`.
    fn slot_off(t: Temp) -> i64 {
        -8 * (t as i64 + 1)
    }

    /// `rd = x29 - 8*(t+1)`: materialise a slot address in `rd` (x9 scratch).
    fn slot_addr(&mut self, rd: u8, t: Temp) -> Result<(), String> {
        let off = 8u64 * (t as u64 + 1);
        if off <= 4095 {
            self.enc.sub_imm(true, rd, X29, off as u32, false)?;
        } else {
            self.enc.mov_imm64(X9, off);
            self.enc.sub_reg(true, rd, X29, X9, Shift::Lsl, 0)?;
        }
        Ok(())
    }

    /// Load temp `t` into `rd` (must not be x9).
    fn load_slot(&mut self, rd: u8, t: Temp) -> Result<(), String> {
        let off = Self::slot_off(t);
        if (-256..=-8).contains(&off) {
            self.enc.ldur(MemSize::X64, rd, X29, off as i32)?;
        } else {
            self.slot_addr(X9, t)?;
            self.enc.ldr_uoff(MemSize::X64, rd, X9, 0)?;
        }
        Ok(())
    }

    /// Store `reg` into temp `t`.
    fn store_slot(&mut self, reg: u8, t: Temp) -> Result<(), String> {
        let off = Self::slot_off(t);
        if (-256..=-8).contains(&off) {
            self.enc.stur(MemSize::X64, reg, X29, off as i32)?;
        } else {
            self.slot_addr(X9, t)?;
            self.enc.str_uoff(MemSize::X64, reg, X9, 0)?;
        }
        Ok(())
    }

    /// Zero temp `t`.
    fn zero_slot(&mut self, t: Temp) -> Result<(), String> {
        self.store_slot(XZR, t)
    }

    /// `rd = base + offset` (base is a register, usually x0 holding a slot
    /// value). `rd` must not be x9.
    fn addr_plus(&mut self, rd: u8, base: u8, offset: i64) -> Result<(), String> {
        if offset == 0 {
            if rd != base {
                self.mov_reg(rd, base);
            }
        } else if (1..=4095).contains(&offset) {
            self.enc
                .add_imm(true, rd, base, offset as u32, false)?;
        } else if (-4095..=-1).contains(&offset) {
            self.enc
                .sub_imm(true, rd, base, (-offset) as u32, false)?;
        } else {
            // Large offset: add the two's-complement constant.
            self.enc.mov_imm64(X9, offset as u64);
            self.enc.add_reg(true, rd, base, X9, Shift::Lsl, 0)?;
        }
        Ok(())
    }

    /// Load the 8-byte value at `slot(base) + offset` into `rd`.
    fn load_off(&mut self, rd: u8, base: Temp, offset: i64) -> Result<(), String> {
        self.load_slot(X0, base)?;
        self.addr_plus(X10, X0, offset)?;
        self.enc.ldr_uoff(MemSize::X64, rd, X10, 0)?;
        Ok(())
    }

    /// Store the 8-byte value in `src` temp at `slot(base) + offset`.
    fn store_off(&mut self, base: Temp, offset: i64, src: Temp) -> Result<(), String> {
        self.load_slot(X0, base)?;
        self.load_slot(X1, src)?;
        self.addr_plus(X10, X0, offset)?;
        self.enc.str_uoff(MemSize::X64, X1, X10, 0)?;
        Ok(())
    }

    // -- frame slots (helper locals, off x29) ----------------------------

    /// Load helper-local slot `i` (slot 0 is at `[x29, #-8]`) into `rd`.
    fn fload(&mut self, rd: u8, slot: usize) -> Result<(), String> {
        let off = -8 * (slot as i32 + 1);
        self.enc.ldur(MemSize::X64, rd, X29, off)?;
        Ok(())
    }

    /// Store `reg` into helper-local slot `i`.
    fn fstore(&mut self, reg: u8, slot: usize) -> Result<(), String> {
        let off = -8 * (slot as i32 + 1);
        self.enc.stur(MemSize::X64, reg, X29, off)?;
        Ok(())
    }

    // -- fixups: branches, calls, address materialisation ----------------

    fn push_fixup(&mut self, pos: usize, kind: Arm64FixupKind, branch: Arm64BranchForm) {
        self.fixups.push(Arm64Fixup {
            pos,
            kind,
            branch,
            scope: self.cur_fn.clone(),
            resolved: false,
        });
    }

    /// `BL <code symbol>` (fixup kind `Code`).
    fn bl_code(&mut self, name: &str) -> Result<(), String> {
        let pos = self.pos();
        self.enc.bl(0)?;
        self.push_fixup(pos, Arm64FixupKind::Code(name.to_string()), Arm64BranchForm::Bl);
        Ok(())
    }

    /// `B <code symbol>`.
    fn b_code(&mut self, name: &str) -> Result<(), String> {
        let pos = self.pos();
        self.enc.b(0)?;
        self.push_fixup(pos, Arm64FixupKind::Code(name.to_string()), Arm64BranchForm::B);
        Ok(())
    }

    /// `BL` to a libSystem stub (fixup kind `Import`).
    fn bl_import(&mut self, name: &str) -> Result<(), String> {
        let pos = self.pos();
        self.enc.bl(0)?;
        self.push_fixup(
            pos,
            Arm64FixupKind::Import(name.to_string()),
            Arm64BranchForm::Bl,
        );
        Ok(())
    }

    /// `BL <import>` followed by `sxtw x0, w0`: the standard tail of an
    /// int-returning libSystem call (§2.6.12: bits 32-63 are unspecified).
    fn bl_import_sxtw(&mut self, name: &str) -> Result<(), String> {
        self.bl_import(name)?;
        self.enc.sxtw(X0, X0);
        Ok(())
    }

    /// `B <IR label>` inside the current user function.
    fn b_label(&mut self, f: usize, label: LabelId) -> Result<(), String> {
        let pos = self.pos();
        self.enc.b(0)?;
        self.push_fixup(
            pos,
            Arm64FixupKind::Label(f, label),
            Arm64BranchForm::B,
        );
        Ok(())
    }

    /// `B <local label>`.
    fn b_local(&mut self, name: &str) -> Result<(), String> {
        let pos = self.pos();
        self.enc.b(0)?;
        self.push_fixup(
            pos,
            Arm64FixupKind::Local(name.to_string()),
            Arm64BranchForm::B,
        );
        Ok(())
    }

    /// `B.cond <local label>`.
    fn bcond_local(&mut self, cond: Cond, name: &str) -> Result<(), String> {
        let pos = self.pos();
        self.enc.bcond(cond, 0)?;
        self.push_fixup(
            pos,
            Arm64FixupKind::Local(name.to_string()),
            Arm64BranchForm::Bcond(cond),
        );
        Ok(())
    }

    /// `B.cond <code symbol>`.
    fn bcond_code(&mut self, cond: Cond, name: &str) -> Result<(), String> {
        let pos = self.pos();
        self.enc.bcond(cond, 0)?;
        self.push_fixup(
            pos,
            Arm64FixupKind::Code(name.to_string()),
            Arm64BranchForm::Bcond(cond),
        );
        Ok(())
    }

    /// `CBZ <reg>, <IR label>`.
    fn cbz_label(&mut self, reg: u8, f: usize, label: LabelId) -> Result<(), String> {
        let pos = self.pos();
        self.enc.cbz(true, reg, 0)?;
        self.push_fixup(
            pos,
            Arm64FixupKind::Label(f, label),
            Arm64BranchForm::Cbz(true),
        );
        Ok(())
    }

    /// `CBNZ <reg>, <IR label>`.
    fn cbnz_label(&mut self, reg: u8, f: usize, label: LabelId) -> Result<(), String> {
        let pos = self.pos();
        self.enc.cbnz(true, reg, 0)?;
        self.push_fixup(
            pos,
            Arm64FixupKind::Label(f, label),
            Arm64BranchForm::Cbnz(true),
        );
        Ok(())
    }

    /// `CBZ <reg>, <local label>`.
    fn cbz_local(&mut self, reg: u8, name: &str) -> Result<(), String> {
        let pos = self.pos();
        self.enc.cbz(true, reg, 0)?;
        self.push_fixup(
            pos,
            Arm64FixupKind::Local(name.to_string()),
            Arm64BranchForm::Cbz(true),
        );
        Ok(())
    }

    /// `CBNZ <reg>, <local label>`.
    fn cbnz_local(&mut self, reg: u8, name: &str) -> Result<(), String> {
        let pos = self.pos();
        self.enc.cbnz(true, reg, 0)?;
        self.push_fixup(
            pos,
            Arm64FixupKind::Local(name.to_string()),
            Arm64BranchForm::Cbnz(true),
        );
        Ok(())
    }

    /// `CBZ <reg>, <code symbol>`.
    fn cbz_code(&mut self, reg: u8, name: &str) -> Result<(), String> {
        let pos = self.pos();
        self.enc.cbz(true, reg, 0)?;
        self.push_fixup(
            pos,
            Arm64FixupKind::Code(name.to_string()),
            Arm64BranchForm::Cbz(true),
        );
        Ok(())
    }

    /// `CBZ w<reg>, <local label>` (32-bit form, e.g. byte checks).
    fn cbz_w_local(&mut self, reg: u8, name: &str) -> Result<(), String> {
        let pos = self.pos();
        self.enc.cbz(false, reg, 0)?;
        self.push_fixup(
            pos,
            Arm64FixupKind::Local(name.to_string()),
            Arm64BranchForm::Cbz(false),
        );
        Ok(())
    }

    /// `ADRP rd, <rodata symbol>` + `ADD rd, rd, #page_offset`.
    fn lea_data(&mut self, rd: u8, symbol: &str) -> Result<(), String> {
        let pos = self.pos();
        self.enc.adrp(rd, 0)?;
        let add_off = self.pos();
        self.enc.add_imm(true, rd, rd, 0, false)?;
        self.push_fixup(
            pos,
            Arm64FixupKind::Data(symbol.to_string()),
            Arm64BranchForm::AdrpAdd { add_off },
        );
        Ok(())
    }

    /// `ADRP rd, <code symbol>` + `ADD rd, rd, #page_offset`.
    fn lea_code(&mut self, rd: u8, name: &str) -> Result<(), String> {
        let pos = self.pos();
        self.enc.adrp(rd, 0)?;
        let add_off = self.pos();
        self.enc.add_imm(true, rd, rd, 0, false)?;
        self.push_fixup(
            pos,
            Arm64FixupKind::Code(name.to_string()),
            Arm64BranchForm::AdrpAdd { add_off },
        );
        Ok(())
    }

    /// Load a writable quad (e.g. `ferra_argc`) into `rd`.
    fn load_quad(&mut self, rd: u8, symbol: &str) -> Result<(), String> {
        self.lea_data(X10, symbol)?;
        self.enc.ldr_uoff(MemSize::X64, rd, X10, 0)?;
        Ok(())
    }

    /// Store `reg` into a writable quad.
    fn store_quad(&mut self, symbol: &str, reg: u8) -> Result<(), String> {
        self.lea_data(X10, symbol)?;
        self.enc.str_uoff(MemSize::X64, reg, X10, 0)?;
        Ok(())
    }

    /// `CSET rd, cond` = `CSINC rd, XZR, XZR, !cond`.
    fn cset(&mut self, rd: u8, cond: Cond) {
        let inv = match cond {
            Cond::Eq => Cond::Ne,
            Cond::Ne => Cond::Eq,
            Cond::Hs => Cond::Lo,
            Cond::Lo => Cond::Hs,
            Cond::Mi => Cond::Pl,
            Cond::Pl => Cond::Mi,
            Cond::Vs => Cond::Vc,
            Cond::Vc => Cond::Vs,
            Cond::Hi => Cond::Ls,
            Cond::Ls => Cond::Hi,
            Cond::Ge => Cond::Lt,
            Cond::Lt => Cond::Ge,
            Cond::Gt => Cond::Le,
            Cond::Le => Cond::Gt,
            Cond::Al => Cond::Al,
        };
        self.word(enc_csinc(true, rd, XZR, XZR, inv));
    }

    /// `AND rd, rn, #value` where the mask may not be a legal logical
    /// immediate: fall back to materialising the mask in x9 and using
    /// `AND rd, rn, x9`.
    fn and_const(&mut self, rd: u8, rn: u8, value: u64) -> Result<(), String> {
        match self.enc.and_imm(true, rd, rn, value) {
            Ok(()) => Ok(()),
            Err(_) => {
                self.enc.mov_imm64(X9, value);
                self.enc.and_reg(true, rd, rn, X9, Shift::Lsl, 0)?;
                Ok(())
            }
        }
    }

    /// Byte-copy `count` bytes from `src` to `dst` (`dst`/`src` in
    /// registers, `count` in a register). The loop is a post-index
    /// `LDRB`/`STRB` pair; `tag` names the generated local labels
    /// (`{tag}_loop` / `{tag}_done`) and must be unique per call site.
    /// Clobbers x10 (counter) and x11/x12 (src/dst cursors).
    fn emit_memcpy(&mut self, dst: u8, src: u8, count: u8, tag: &str) -> Result<(), String> {
        let loop_l = format!("{tag}_loop");
        let done_l = format!("{tag}_done");
        self.mov_reg(X11, src);
        self.mov_reg(X12, dst);
        self.mov_reg(X10, count);
        self.local(&loop_l);
        let cbz_pos = self.pos();
        self.enc.cbz(true, X10, 0)?;
        self.push_fixup(
            cbz_pos,
            Arm64FixupKind::Local(done_l.clone()),
            Arm64BranchForm::Cbz(true),
        );
        self.enc.ldr_post(MemSize::B8, X13, X11, 1)?;
        self.enc.str_post(MemSize::B8, X13, X12, 1)?;
        self.enc.sub_imm(true, X10, X10, 1, false)?;
        self.b_local(&loop_l)?;
        self.local(&done_l);
        Ok(())
    }

    /// `_open` (§2.6.12 trap): x0 = path, x1 = flags, x2 = mode.
    /// The variadic `mode` goes in a 16-byte stack slot, never in x2.
    /// Returns with x0 = fd (sign-extended) or -1.
    fn call_open(&mut self) -> Result<(), String> {
        self.enc.str_pre(MemSize::X64, X2, SP, -16)?;
        self.bl_import("open")?;
        self.add_sp(16)?;
        self.enc.sxtw(X0, X0);
        Ok(())
    }
}

impl Arm64Emitter {
    // -- rodata ------------------------------------------------------------

    /// Build the rodata buffer exactly like the ELF `build_rodata` in
    /// `src/elf.rs`: interned strings (8-byte aligned, 8-byte length
    /// prefix, `data` maps label -> data offset), then the raw (no prefix)
    /// literals, then the length-prefixed error payloads, then the
    /// 5200-byte writable tail (allocator v2). Returns the quad offsets
    /// in `MAC64_DATA_QUADS` order.
    fn build_rodata(&mut self, prog: &IrProgram) -> Vec<(String, u64)> {
        let mut data: HashMap<String, usize> = HashMap::new();
        let mut rodata: Vec<u8> = Vec::new();
        let push_aligned = |rodata: &mut Vec<u8>, bytes: &[u8]| {
            while rodata.len() % 8 != 0 {
                rodata.push(0);
            }
            let off = rodata.len();
            rodata.extend_from_slice(bytes);
            off
        };
        for s in prog.strings.iter() {
            let label = &s.label;
            let len_off = push_aligned(&mut rodata, &(s.bytes.len() as u64).to_le_bytes());
            rodata.extend_from_slice(&s.bytes);
            data.insert(label.clone(), len_off + 8);
        }
        for (label, bytes) in [
            (".Lferra_true", b"true".as_slice()),
            (".Lferra_false", b"false".as_slice()),
            (".Lferra_nl", b"\n".as_slice()),
            (".Lferra_divzero", b"error: division by zero\n".as_slice()),
            (".Lferra_index", b"error: index out of bounds\n".as_slice()),
            (".Lferra_oom", b"error: out of memory\n".as_slice()),
            (".Lferra_chan_closed", b"error: channel closed\n".as_slice()),
            (".Lferra_chan_cap", b"error: channel capacity must be > 0\n".as_slice()),
            // v3.2: `Mutex` poisoning (see docs/design/V3.2.md §5.2).
            (
                ".Lferra_mutex_poisoned",
                b"error: mutex is poisoned\n".as_slice(),
            ),
        ] {
            let off = push_aligned(&mut rodata, bytes);
            data.insert(label.to_string(), off);
        }
        for (label, bytes) in [
            (".Lferra_open_err", b"cannot open file".as_slice()),
            (".Lferra_read_err", b"cannot read file".as_slice()),
            (".Lferra_write_err", b"cannot write file".as_slice()),
            (".Lferra_chmod_err", b"cannot set executable".as_slice()),
            (".Lferra_mkdir_err", b"cannot create directory".as_slice()),
            (".Lferra_readdir_err", b"cannot read directory".as_slice()),
            (".Lferra_getcwd_err", b"cannot get current directory".as_slice()),
            // v3.4 (docs/design/V3.4.md §7): `remove_file` / `remove_dir`.
            (".Lferra_notfound_err", b"file not found".as_slice()),
            (".Lferra_remove_err", b"cannot remove file".as_slice()),
            (".Lferra_rmdir_err", b"cannot remove directory".as_slice()),
            (".Lferra_stdin_eof", b"eof".as_slice()),
            (".Lferra_stdin_read_err", b"cannot read stdin".as_slice()),
            (".Lferra_stdin_size_err", b"invalid read size".as_slice()),
            (".Lferra_io_read_err", b"cannot read fd".as_slice()),
            (".Lferra_io_write_err", b"cannot write fd".as_slice()),
            (".Lferra_io_close_err", b"cannot close fd".as_slice()),
            (".Lferra_net_invalid_addr", b"invalid address".as_slice()),
            (".Lferra_net_bind_err", b"cannot bind".as_slice()),
            (".Lferra_net_connect_err", b"cannot connect".as_slice()),
            (".Lferra_net_accept_err", b"cannot accept".as_slice()),
            (".Lferra_net_read_err", b"cannot read".as_slice()),
            (".Lferra_net_readsize_err", b"read too large".as_slice()),
            (".Lferra_net_write_err", b"cannot write".as_slice()),
            (".Lferra_net_send_err", b"cannot send".as_slice()),
            (".Lferra_net_recv_err", b"cannot receive".as_slice()),
            (".Lferra_net_utf8_err", b"invalid utf-8".as_slice()),
        ] {
            let len_off = push_aligned(&mut rodata, &(bytes.len() as u64).to_le_bytes());
            rodata.extend_from_slice(bytes);
            data.insert(label.to_string(), len_off + 8);
        }
        while rodata.len() % 8 != 0 {
            rodata.push(0);
        }
        // v4.0: `dyn Trait` vtables (§8.2) — one zeroed region per
        // (trait, concrete type) pair, `[kind, drop, method_0, ...]`,
        // 8 bytes per slot, filled by `ferra_dyn_vtables_init` at
        // startup (rodata holds no relocations). Before the
        // writable-quad tail, which the structural tests assert is
        // the rodata tail in order.
        for (tr, concrete, _kind, fns) in &prog.dyn_vtables {
            while rodata.len() % 8 != 0 {
                rodata.push(0);
            }
            let label = format!(
                "__vtable_{tr}_{}",
                crate::ast::type_mangle(concrete)
            );
            data.insert(label, rodata.len());
            rodata.extend_from_slice(&vec![0u8; 8 * (fns.len() + 1)]);
        }
        let mut quads = Vec::new();
        for (name, size) in MAC64_DATA_QUADS {
            quads.push((name.to_string(), rodata.len() as u64));
            data.insert(name.to_string(), rodata.len());
            rodata.extend_from_slice(&vec![0u8; *size]);
        }
        self.rodata = rodata;
        self.data = data;
        quads
    }

    // -- fixup resolution --------------------------------------------------

    /// Resolve every fixup against the provisional layout:
    /// code at `MAC64_TEXT_VADDR + MAC64_TEXT_OFF`, then the 21 stubs
    /// (12 bytes each, 16-byte aligned), then rodata (16-byte aligned).
    /// Phase 4 re-resolves the retained fixup list against the real
    /// Mach-O layout; this pass only proves the program is fully linked.
    fn resolve_fixups(&mut self) -> Result<(u64, u64), String> {
        let text_vaddr = MAC64_TEXT_VADDR + MAC64_TEXT_OFF;
        let stubs_off = align16(self.enc.len());
        let rodata_off = align16(stubs_off + MAC64_IMPORTS.len() * MAC64_STUB_SIZE);
        let stubs_vaddr = text_vaddr + stubs_off as u64;
        let rodata_vaddr = text_vaddr + rodata_off as u64;
        for i in 0..self.fixups.len() {
            let fx = self.fixups[i].clone();
            let target: u64 = match &fx.kind {
                Arm64FixupKind::Code(name) => {
                    let off = self.syms.get(name).ok_or_else(|| {
                        format!("arm64: unresolved code symbol `{name}`")
                    })?;
                    text_vaddr + *off as u64
                }
                Arm64FixupKind::Data(name) => {
                    let off = self.data.get(name).ok_or_else(|| {
                        format!("arm64: unresolved rodata symbol `{name}`")
                    })?;
                    rodata_vaddr + *off as u64
                }
                Arm64FixupKind::Label(f, l) => {
                    let off = self.labels.get(&(*f, *l)).ok_or_else(|| {
                        format!("arm64: unresolved label {l} in fn {f}")
                    })?;
                    text_vaddr + *off as u64
                }
                Arm64FixupKind::Local(name) => {
                    let off = self.locals.get(&(fx.scope.clone(), name.clone())).ok_or_else(
                        || format!("arm64: unresolved local label `{name}` in `{}`", fx.scope),
                    )?;
                    text_vaddr + *off as u64
                }
                Arm64FixupKind::Import(name) => {
                    let idx = MAC64_IMPORTS
                        .iter()
                        .position(|n| n == name)
                        .ok_or_else(|| format!("arm64: unknown import `{name}`"))?;
                    stubs_vaddr + (idx * MAC64_STUB_SIZE) as u64
                }
            };
            let pc = text_vaddr + fx.pos as u64;
            let old = self.enc.word_at(fx.pos);
            match fx.branch {
                Arm64BranchForm::Bl => {
                    let w = enc_bl_from_pc(pc, target)?;
                    self.enc.patch(fx.pos, w);
                }
                Arm64BranchForm::B => {
                    let w = enc_b_from_pc(pc, target)?;
                    self.enc.patch(fx.pos, w);
                }
                Arm64BranchForm::Bcond(cond) => {
                    let w = enc_bcond_from_pc(cond, pc, target)?;
                    self.enc.patch(fx.pos, w);
                }
                Arm64BranchForm::Cbz(sf64) => {
                    let rt = (old & 0x1f) as u8;
                    let w = enc_cbz_from_pc(sf64, rt, pc, target)?;
                    self.enc.patch(fx.pos, w);
                }
                Arm64BranchForm::Cbnz(sf64) => {
                    let rt = (old & 0x1f) as u8;
                    let w = enc_cbnz_from_pc(sf64, rt, pc, target)?;
                    self.enc.patch(fx.pos, w);
                }
                Arm64BranchForm::AdrpAdd { add_off } => {
                    let rd = (old & 0x1f) as u8;
                    let adrp = enc_adrp_from_pc(rd, pc, target)?;
                    self.enc.patch(fx.pos, adrp);
                    let add = enc_add_imm(true, rd, rd, (target & 0xfff) as u32, false)?;
                    self.enc.patch(add_off, add);
                }
            }
            self.fixups[i].resolved = true;
        }
        Ok((stubs_vaddr, rodata_vaddr))
    }

    // -- top level -----------------------------------------------------------

    /// Emit one user function (and all the functions it references are
    /// emitted by `emit_program`, not lazily here).
    fn emit_fn(&mut self, prog: &IrProgram, f_idx: usize) -> Result<(), String> {
        let f = &prog.fns[f_idx];
        self.cur_fn_idx = f_idx;
        let frame = (f.ntemps as usize * 8).next_multiple_of(16);
        self.cur_frame = frame;
        self.sym(&f.name);
        // Prologue: stp x29, x30, [sp, #-16]!; mov x29, sp; sub sp, sp, #frame.
        self.enc.stp_pre(true, X29, X30, SP, -16)?;
        self.enc.add_imm(true, X29, SP, 0, false)?;
        self.sub_sp(frame)?;
        // Incoming args: first 8 in x0-x7, the rest on the stack at
        // [x29, #16 + 8*(i-8)] (the stp pushed 16 bytes above x29).
        for i in 0..f.param_temps.len() {
            if i < 8 {
                self.store_slot(i as u8, f.param_temps[i])?;
            } else {
                let off = 16 + 8 * (i as u32 - 8);
                self.enc.ldr_uoff(MemSize::X64, X0, X29, off)?;
                self.store_slot(X0, f.param_temps[i])?;
            }
        }
        // Hidden struct/tuple-return out-pointer arrives in x8 (AAPCS64).
        if let Some(out_temp) = f.ret_ptr_temp {
            self.store_slot(X8, out_temp)?;
        }
        for instr in &f.instrs {
            self.emit_instr(prog, f_idx, instr)?;
        }
        // Fall-through end of function: return 0.
        self.zero_reg(X0);
        self.add_sp(frame)?;
        self.enc.ldp_post(true, X29, X30, SP, 16)?;
        self.enc.ret();
        Ok(())
    }

    /// Emit one IR instruction.
    #[allow(clippy::too_many_lines)]
    fn emit_instr(
        &mut self,
        prog: &IrProgram,
        f_idx: usize,
        instr: &IrInstr,
    ) -> Result<(), String> {
        match instr {
            IrInstr::Const { dest, val } => {
                self.mov_imm(X0, *val as u64);
                self.store_slot(X0, *dest)?;
            }
            IrInstr::FloatConst { dest, bits } => {
                self.mov_imm(X0, *bits);
                self.store_slot(X0, *dest)?;
            }
            IrInstr::IntToFloat { dest, src } => {
                self.load_slot(X0, *src)?;
                self.enc.scvtf(X0, X0, true, true);
                self.enc.fmov_fp_to_gpr(X0, X0, true, true);
                self.store_slot(X0, *dest)?;
            }
            IrInstr::FloatToInt { dest, src } => {
                self.load_slot(X0, *src)?;
                self.enc.fmov_gpr_to_fp(X0, X0, true, true);
                self.enc.fcvtzs(X0, X0, true, true);
                self.store_slot(X0, *dest)?;
            }
            IrInstr::FloatToFloat { dest, src } => {
                // f64 -> f32 -> f64 (same as the x86 round-trip).
                self.load_slot(X0, *src)?;
                self.enc.fmov_gpr_to_fp(X0, X0, true, true);
                self.enc.fcvt(X0, X0, true, false);
                self.enc.fcvt(X0, X0, false, true);
                self.enc.fmov_fp_to_gpr(X0, X0, true, true);
                self.store_slot(X0, *dest)?;
            }
            IrInstr::StrConst { dest, label } => {
                self.lea_data(X0, label)?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::Copy { dest, src } => {
                if dest != src {
                    self.load_slot(X0, *src)?;
                    self.store_slot(X0, *dest)?;
                }
            }
            IrInstr::Bin { dest, op, lhs, rhs } => {
                self.emit_bin(*dest, *op, *lhs, *rhs)?;
            }
            IrInstr::Un { dest, op, src } => match op {
                IrUnOp::Neg => {
                    self.load_slot(X0, *src)?;
                    self.enc.neg(true, X0, X0);
                    self.store_slot(X0, *dest)?;
                }
                IrUnOp::NegFloat => {
                    self.load_slot(X0, *src)?;
                    self.enc.fmov_gpr_to_fp(X0, X0, true, true);
                    self.enc.fneg(X0, X0, true);
                    self.enc.fmov_fp_to_gpr(X0, X0, true, true);
                    self.store_slot(X0, *dest)?;
                }
                IrUnOp::NotBool => {
                    self.load_slot(X0, *src)?;
                    self.enc.eor_imm(true, X0, X0, 1)?;
                    self.store_slot(X0, *dest)?;
                }
                IrUnOp::NotInt => {
                    self.load_slot(X0, *src)?;
                    self.enc.mov_imm64(X10, u64::MAX);
                    self.enc.eor_reg(true, X0, X0, X10, Shift::Lsl, 0)?;
                    self.store_slot(X0, *dest)?;
                }
            },
            IrInstr::Load { dest, addr } => {
                self.load_slot(X0, *addr)?;
                self.enc.ldr_uoff(MemSize::X64, X0, X0, 0)?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::Store { addr, src } => {
                self.load_slot(X0, *addr)?;
                self.load_slot(X1, *src)?;
                self.enc.str_uoff(MemSize::X64, X1, X0, 0)?;
            }
            IrInstr::LoadOff { dest, base, offset } => {
                self.load_off(X0, *base, *offset)?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::StoreOff { base, offset, src } => {
                self.store_off(*base, *offset, *src)?;
            }
            // v3.1.0: sized load/store through a raw pointer.
            // Volatile accesses lower to the same plain loads /
            // stores (this emitter never folds or reorders them).
            IrInstr::LoadSized {
                dest,
                addr,
                size,
                signed,
            }
            | IrInstr::VolatileLoad {
                dest,
                src: addr,
                size,
                signed,
            } => {
                self.load_slot(X0, *addr)?;
                match (*size, *signed) {
                    (1, false) => {
                        self.enc.ldrb(X0, X0, 0)?;
                    }
                    (1, true) => {
                        self.enc.ldrb(X0, X0, 0)?;
                        self.enc.sxtb(true, X0, X0);
                    }
                    (2, false) => {
                        self.enc.ldrh(X0, X0, 0)?;
                    }
                    (2, true) => {
                        self.enc.ldrh(X0, X0, 0)?;
                        self.enc.sxth(true, X0, X0);
                    }
                    (4, false) => {
                        self.enc.ldr_uoff(MemSize::W32, X0, X0, 0)?;
                    }
                    (4, true) => {
                        self.enc.ldrsw(X0, X0, 0)?;
                    }
                    (8, _) => {
                        self.enc.ldr_uoff(MemSize::X64, X0, X0, 0)?;
                    }
                    _ => {
                        return Err(format!(
                            "bad sized-load width {size} on arm64"
                        ))
                    }
                }
                self.store_slot(X0, *dest)?;
            }
            IrInstr::StoreSized { addr, src, size }
            | IrInstr::VolatileStore {
                src: addr,
                val: src,
                size,
            } => {
                self.load_slot(X0, *addr)?;
                self.load_slot(X1, *src)?;
                match size {
                    1 => self.enc.strb(X1, X0, 0)?,
                    2 => self.enc.strh(X1, X0, 0)?,
                    4 => self.enc.str_uoff(MemSize::W32, X1, X0, 0)?,
                    8 => self.enc.str_uoff(MemSize::X64, X1, X0, 0)?,
                    _ => {
                        return Err(format!(
                            "bad sized-store width {size} on arm64"
                        ))
                    }
                }
            }
            // v3.1.0: `asm!` is x86-64 only (docs/design/V3.1.md §5.6).
            IrInstr::Asm { .. } => {
                return Err(
                    "asm! is only supported for x86-64 targets in v3.1.0".to_string(),
                );
            }
            // v4.8: SIMD is x86-64 SSE2 only; the build gate in
            // main.rs rejects it for macos-aarch64 before codegen
            // (docs/design/V4.8.md §7) — this is defence in depth.
            IrInstr::Simd { .. } => {
                return Err(
                    "SIMD vector types (f32x4/f64x2/i32x4/i64x2) are not supported on macos-aarch64 yet (NEON support is deferred)"
                        .to_string(),
                );
            }
            IrInstr::AddrOf { dest, src } => {
                self.slot_addr(X0, *src)?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::FnAddr { dest, name } => {
                self.lea_code(X0, name)?;
                self.store_slot(X0, *dest)?;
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
                self.lea_data(X0, &label)?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::StrFrom { dest, src } => {
                self.load_slot(X0, *src)?;
                self.bl_code("ferra_string_from")?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::BoxNew { dest, src } => {
                self.load_slot(X0, *src)?;
                self.bl_code("ferra_box_new")?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::IndexAddr { dest, base, index, len } => {
                // Bounds: index >= len (unsigned) -> panic_index.
                self.load_slot(X1, *index)?;
                if *len <= 4095 {
                    self.enc.cmp_imm(true, X1, *len as u32, false)?;
                } else {
                    self.enc.mov_imm64(X10, *len as u64);
                    self.enc.cmp_reg(true, X1, X10, Shift::Lsl, 0)?;
                }
                self.bcond_code(Cond::Hs, "ferra_panic_index")?;
                // Elements live below the base slot: addr = slot_addr(base) - index*8.
                self.slot_addr(X0, *base)?;
                self.enc.lsl_imm(true, X1, X1, 3)?;
                self.enc.sub_reg(true, X0, X0, X1, Shift::Lsl, 0)?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::StrLen { dest, src } => {
                self.load_slot(X0, *src)?;
                self.enc.ldur(MemSize::X64, X0, X0, -8)?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::VecNew { dest } => {
                self.bl_code("ferra_vec_new")?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::VecPush { vec, elem } => {
                self.load_slot(X0, *vec)?;
                self.load_slot(X1, *elem)?;
                self.bl_code("ferra_vec_push")?;
                // The Vec may have moved: store the result back.
                self.store_slot(X0, *vec)?;
            }
            IrInstr::VecLen { dest, src } => {
                self.load_slot(X0, *src)?;
                self.enc.ldr_uoff(MemSize::X64, X0, X0, 0)?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::VecData { dest, src } => {
                self.load_slot(X0, *src)?;
                self.enc.add_imm(true, X0, X0, 16, false)?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::VecIndexAddr { dest, base, index } => {
                self.load_slot(X0, *base)?;
                self.enc.ldr_uoff(MemSize::X64, X1, X0, 0)?;
                self.load_slot(X2, *index)?;
                self.enc.cmp_reg(true, X2, X1, Shift::Lsl, 0)?;
                self.bcond_code(Cond::Hs, "ferra_panic_index")?;
                self.enc.add_imm(true, X0, X0, 16, false)?;
                self.enc.lsl_imm(true, X2, X2, 3)?;
                self.enc.add_reg(true, X0, X0, X2, Shift::Lsl, 0)?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::SliceNew {
                dest,
                data,
                len,
                start,
                end,
            } => {
                self.load_slot(X0, *data)?;
                self.load_slot(X1, *len)?;
                self.load_slot(X2, *start)?;
                self.load_slot(X3, *end)?;
                self.bl_code("ferra_slice_new")?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::SliceLen { dest, src } => {
                self.load_slot(X0, *src)?;
                self.enc.ldr_uoff(MemSize::X64, X0, X0, 8)?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::SliceData { dest, src } => {
                self.load_slot(X0, *src)?;
                self.enc.ldr_uoff(MemSize::X64, X0, X0, 0)?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::SliceIndexAddr { dest, base, index } => {
                self.load_slot(X0, *base)?;
                self.enc.ldr_uoff(MemSize::X64, X1, X0, 8)?;
                self.load_slot(X2, *index)?;
                self.enc.cmp_reg(true, X2, X1, Shift::Lsl, 0)?;
                self.bcond_code(Cond::Hs, "ferra_panic_index")?;
                self.enc.ldr_uoff(MemSize::X64, X0, X0, 0)?;
                self.enc.lsl_imm(true, X2, X2, 3)?;
                self.enc.add_reg(true, X0, X0, X2, Shift::Lsl, 0)?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::SliceOfArray {
                dest,
                data,
                len,
                start,
                end,
            } => {
                self.load_slot(X0, *data)?;
                self.load_slot(X1, *len)?;
                self.load_slot(X2, *start)?;
                self.load_slot(X3, *end)?;
                self.bl_code("ferra_slice_of_array")?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::EnumNew { dest, tag, payload } => {
                self.mov_imm(X0, *tag as u64);
                self.load_slot(X1, *payload)?;
                self.bl_code("ferra_enum_new")?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::EnumTag { dest, src } => {
                self.load_slot(X0, *src)?;
                self.enc.ldr_uoff(MemSize::X64, X0, X0, 0)?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::EnumPayload { dest, src } => {
                self.load_slot(X0, *src)?;
                self.enc.ldr_uoff(MemSize::X64, X0, X0, 8)?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::EnumNewMulti {
                dest,
                tag,
                payloads,
            } => {
                // Inline (like the x86 emitter): alloc
                // 8 * (1 + payloads.len()) bytes, store the tag at
                // [0] and the payloads at [8 + 8*i]. Payloads are
                // stack slots, so they survive the call.
                let size = 8 * (1 + payloads.len());
                self.mov_imm(X0, size as u64);
                self.bl_code("ferra_alloc")?;
                self.cbz_code(X0, "ferra_panic_oom")?;
                self.mov_imm(X10, *tag as u64);
                self.enc.str_uoff(MemSize::X64, X10, X0, 0)?;
                for (i, p) in payloads.iter().enumerate() {
                    self.load_slot(X10, *p)?;
                    self.enc
                        .str_uoff(MemSize::X64, X10, X0, (8 + 8 * i) as u32)?;
                }
                self.store_slot(X0, *dest)?;
            }
            IrInstr::StrIndex { dest, base, index } => {
                self.load_slot(X1, *base)?;
                self.enc.ldur(MemSize::X64, X2, X1, -8)?;
                self.load_slot(X0, *index)?;
                self.enc.cmp_reg(true, X0, X2, Shift::Lsl, 0)?;
                self.bcond_code(Cond::Hs, "ferra_panic_index")?;
                self.enc.add_reg(true, X10, X1, X0, Shift::Lsl, 0)?;
                self.enc.ldrb(X0, X10, 0)?;
                self.store_slot(X0, *dest)?;
            }
            IrInstr::Drop { src, kind } => {
                self.load_slot(X0, *src)?;
                match kind {
                    DropKind::String => self.bl_code("ferra_drop_string")?,
                    DropKind::Box | DropKind::Enum => self.bl_code("ferra_drop_box")?,
                    DropKind::Vec => self.bl_code("ferra_drop_vec")?,
                    DropKind::Slice => self.bl_code("ferra_drop_slice")?,
                    DropKind::VecStr => self.bl_code("ferra_drop_vec_string")?,
                    DropKind::MutexGuard => self.bl_code("ferra_mutex_unlock")?,
                    DropKind::Sender => self.bl_code("ferra_channel_sender_drop")?,
                    DropKind::Receiver => self.bl_code("ferra_channel_receiver_drop")?,
                    // v4.0: a trait object drops via its vtable
                    // (the drop function, then freeing the box).
                    DropKind::Dyn => self.bl_code("ferra_dyn_drop")?,
                    // v4.11: a closure drops via its
                    // environment drop function.
                    DropKind::Closure => {
                        self.bl_code("ferra_closure_drop")?
                    }
                    DropKind::NetSocket => {
                        return Err(
                            "arm64: std::net is not supported on macOS aarch64".to_string()
                        )
                    }
                }
                self.zero_slot(*src)?;
            }
            IrInstr::Call { dest, name, args } => {
                self.emit_call(prog, name, args)?;
                if let Some(d) = dest {
                    self.store_slot(X0, *d)?;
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
                // comes from a temp, loaded into x9 after the
                // arguments are placed (`blr x9`).
                self.emit_dyn_call(*fn_ptr, args)?;
                if let Some(d) = dest {
                    self.store_slot(X0, *d)?;
                }
            }
            IrInstr::Print { kind, src, stderr } => {
                let fd = if *stderr { 2 } else { 1 };
                self.load_slot(X0, *src)?;
                self.mov_imm(X1, fd);
                match kind {
                    PrintKind::Int => self.bl_code("ferra_write_i64")?,
                    PrintKind::Bool => self.bl_code("ferra_write_bool")?,
                    PrintKind::Str => self.bl_code("ferra_write_str")?,
                }
            }
            IrInstr::PrintLit { label, stderr } => {
                let fd = if *stderr { 2 } else { 1 };
                let len = prog.str_len(label).ok_or_else(|| {
                    format!("arm64: unknown string label `{label}`")
                })?;
                self.emit_print_lit(label, len, fd)?;
            }
            IrInstr::PrintNewline { stderr } => {
                let fd = if *stderr { 2 } else { 1 };
                self.emit_print_lit(".Lferra_nl", 1, fd)?;
            }
            IrInstr::Jump { label } => {
                self.b_label(f_idx, *label)?;
            }
            IrInstr::JumpIf { cond, label } => {
                self.load_slot(X0, *cond)?;
                self.cbnz_label(X0, f_idx, *label)?;
            }
            IrInstr::JumpIfNot { cond, label } => {
                self.load_slot(X0, *cond)?;
                self.cbz_label(X0, f_idx, *label)?;
            }
            IrInstr::Label(id) => {
                self.labels.insert((f_idx, *id), self.pos());
            }
            IrInstr::Return { src } => {
                match src {
                    Some(t) => self.load_slot(X0, *t)?,
                    None => self.zero_reg(X0),
                }
                self.add_sp(self.cur_frame)?;
                self.enc.ldp_post(true, X29, X30, SP, 16)?;
                self.enc.ret();
            }
            IrInstr::Exit { code } => {
                self.mov_imm(X0, *code as u64);
                self.b_code("ferra_exit")?;
            }
        }
        Ok(())
    }

    /// Print a literal (or the newline): `ferra_write_fd(fd, ptr, len)`
    /// with fd in x0, ptr in x1, len in x2.
    fn emit_print_lit(&mut self, label: &str, len: usize, fd: u64) -> Result<(), String> {
        self.mov_imm(X0, fd);
        self.lea_data(X1, label)?;
        self.mov_imm(X2, len as u64);
        self.bl_code("ferra_write_fd")?;
        Ok(())
    }

    /// Integer / float binary operation. Integer ops work on x0/x1;
    /// float ops move the f64 bit patterns through d0/d1. Results land
    /// in x0 and are stored to `dest`.
    fn emit_bin(
        &mut self,
        dest: Temp,
        op: IrBinOp,
        lhs: Temp,
        rhs: Temp,
    ) -> Result<(), String> {
        match op {
            IrBinOp::Add => {
                self.load_slot(X0, lhs)?;
                self.load_slot(X1, rhs)?;
                self.enc.add_reg(true, X0, X0, X1, Shift::Lsl, 0)?;
            }
            IrBinOp::Sub => {
                self.load_slot(X0, lhs)?;
                self.load_slot(X1, rhs)?;
                self.enc.sub_reg(true, X0, X0, X1, Shift::Lsl, 0)?;
            }
            IrBinOp::Mul => {
                self.load_slot(X0, lhs)?;
                self.load_slot(X1, rhs)?;
                self.enc.mul(true, X0, X0, X1);
            }
            IrBinOp::Div => {
                // SDIV by zero returns 0 on ARM, so check first.
                self.load_slot(X1, rhs)?;
                self.cbz_code(X1, "ferra_panic_divzero")?;
                self.load_slot(X0, lhs)?;
                self.enc.sdiv(true, X0, X0, X1);
            }
            IrBinOp::Mod => {
                self.load_slot(X1, rhs)?;
                self.cbz_code(X1, "ferra_panic_divzero")?;
                self.load_slot(X0, lhs)?;
                self.enc.sdiv(true, X10, X0, X1);
                // x0 = lhs - (lhs/rhs)*rhs
                self.enc.msub(true, X0, X1, X10, X0);
            }
            IrBinOp::Shl => {
                self.load_slot(X0, lhs)?;
                self.load_slot(X1, rhs)?;
                self.enc.lsl_reg(true, X0, X0, X1);
            }
            IrBinOp::Shr => {
                // Signed shift (matches the x86 `sar`).
                self.load_slot(X0, lhs)?;
                self.load_slot(X1, rhs)?;
                self.enc.asr_reg(true, X0, X0, X1);
            }
            IrBinOp::BitAnd => {
                self.load_slot(X0, lhs)?;
                self.load_slot(X1, rhs)?;
                self.enc.and_reg(true, X0, X0, X1, Shift::Lsl, 0)?;
            }
            IrBinOp::BitOr => {
                self.load_slot(X0, lhs)?;
                self.load_slot(X1, rhs)?;
                self.enc.orr_reg(true, X0, X0, X1, Shift::Lsl, 0)?;
            }
            IrBinOp::BitXor => {
                self.load_slot(X0, lhs)?;
                self.load_slot(X1, rhs)?;
                self.enc.eor_reg(true, X0, X0, X1, Shift::Lsl, 0)?;
            }
            IrBinOp::Eq
            | IrBinOp::Ne
            | IrBinOp::Lt
            | IrBinOp::Le
            | IrBinOp::Gt
            | IrBinOp::Ge => {
                let cond = match op {
                    IrBinOp::Eq => Cond::Eq,
                    IrBinOp::Ne => Cond::Ne,
                    IrBinOp::Lt => Cond::Lt,
                    IrBinOp::Le => Cond::Le,
                    IrBinOp::Gt => Cond::Gt,
                    IrBinOp::Ge => Cond::Ge,
                    _ => unreachable!(),
                };
                self.load_slot(X0, lhs)?;
                self.load_slot(X1, rhs)?;
                self.enc.cmp_reg(true, X0, X1, Shift::Lsl, 0)?;
                self.cset(X0, cond);
            }
            IrBinOp::StrEq => {
                self.load_slot(X0, lhs)?;
                self.load_slot(X1, rhs)?;
                self.bl_code("ferra_str_eq")?;
            }
            IrBinOp::StrNe => {
                self.load_slot(X0, lhs)?;
                self.load_slot(X1, rhs)?;
                self.bl_code("ferra_str_eq")?;
                self.enc.eor_imm(true, X0, X0, 1)?;
            }
            IrBinOp::StrCmp => {
                self.load_slot(X0, lhs)?;
                self.load_slot(X1, rhs)?;
                self.bl_code("ferra_str_cmp")?;
            }
            IrBinOp::FAdd | IrBinOp::FSub | IrBinOp::FMul | IrBinOp::FDiv => {
                self.load_slot(X0, lhs)?;
                self.enc.fmov_gpr_to_fp(X0, X0, true, true);
                self.load_slot(X1, rhs)?;
                self.enc.fmov_gpr_to_fp(X1, X1, true, true);
                match op {
                    IrBinOp::FAdd => self.enc.fadd(X0, X0, X1, true),
                    IrBinOp::FSub => self.enc.fsub(X0, X0, X1, true),
                    IrBinOp::FMul => self.enc.fmul(X0, X0, X1, true),
                    IrBinOp::FDiv => self.enc.fdiv(X0, X0, X1, true),
                    _ => unreachable!(),
                }
                self.enc.fmov_fp_to_gpr(X0, X0, true, true);
            }
            IrBinOp::FEq | IrBinOp::FNe | IrBinOp::FLt | IrBinOp::FLe | IrBinOp::FGt
            | IrBinOp::FGe => {
                self.load_slot(X0, lhs)?;
                self.enc.fmov_gpr_to_fp(X0, X0, true, true);
                self.load_slot(X1, rhs)?;
                self.enc.fmov_gpr_to_fp(X1, X1, true, true);
                self.enc.fcmp(X0, X1, true);
                // FCMP unordered sets NZCV = 0,0,1,1, which would satisfy
                // Lt/Le; the extra `cset vc` + `and` excludes NaN.
                match op {
                    IrBinOp::FEq => self.cset(X0, Cond::Eq),
                    IrBinOp::FNe => self.cset(X0, Cond::Ne),
                    IrBinOp::FLt => {
                        self.cset(X0, Cond::Lt);
                        self.cset(X1, Cond::Vc);
                        self.enc.and_reg(true, X0, X0, X1, Shift::Lsl, 0)?;
                    }
                    IrBinOp::FLe => {
                        self.cset(X0, Cond::Le);
                        self.cset(X1, Cond::Vc);
                        self.enc.and_reg(true, X0, X0, X1, Shift::Lsl, 0)?;
                    }
                    IrBinOp::FGt => {
                        self.cset(X0, Cond::Gt);
                        self.cset(X1, Cond::Vc);
                        self.enc.and_reg(true, X0, X0, X1, Shift::Lsl, 0)?;
                    }
                    IrBinOp::FGe => {
                        self.cset(X0, Cond::Ge);
                        self.cset(X1, Cond::Vc);
                        self.enc.and_reg(true, X0, X0, X1, Shift::Lsl, 0)?;
                    }
                    _ => unreachable!(),
                }
            }
        }
        self.store_slot(X0, dest)?;
        Ok(())
    }

    /// AAPCS64 call: first 8 args in x0-x7, extras on the stack at
    /// `[sp, #8*j]` (j=0 is args[8]), total stack space rounded up to a
    /// multiple of 16. If the callee returns a struct/tuple, the last
    /// element of `args` is the out-pointer and goes in x8 (it does not
    /// consume an argument slot). Float args travel as f64 bit patterns
    /// in the general registers (same as the x86-64 emitter).
    fn emit_call(&mut self, prog: &IrProgram, name: &str, args: &[Temp]) -> Result<(), String> {
        let has_out = prog
            .fns
            .iter()
            .find(|f| f.name == name)
            .map(|f| f.ret_ptr_temp.is_some())
            .unwrap_or(false);
        let (reg_args, out_ptr) = if has_out && !args.is_empty() {
            (&args[..args.len() - 1], Some(args[args.len() - 1]))
        } else {
            (args, None)
        };
        let n_stack = reg_args.len().saturating_sub(8);
        let total = (n_stack * 8).next_multiple_of(16);
        if total > 0 {
            self.sub_sp(total)?;
        }
        for (j, arg) in reg_args.iter().skip(8).enumerate() {
            self.load_slot(X10, *arg)?;
            self.enc.str_uoff(MemSize::X64, X10, SP, (j * 8) as u32)?;
        }
        for (i, arg) in reg_args.iter().take(8).enumerate() {
            self.load_slot(i as u8, *arg)?;
        }
        if let Some(op) = out_ptr {
            self.load_slot(X8, op)?;
        }
        self.bl_code(name)?;
        if total > 0 {
            self.add_sp(total)?;
        }
        Ok(())
    }

    /// v4.0: an indirect call through the function pointer in
    /// the `fn_ptr` temp (`dyn Trait` dispatch, §8.2) — the same
    /// argument passing and stack discipline as `emit_call`, but
    /// the target is loaded into x9 after the arguments are
    /// placed (`blr x9`). x9 is a caller-saved scratch register,
    /// never an argument register (x0–x7) or the out-pointer
    /// register (x8). A trait method never returns a struct /
    /// tuple, so there is no out-pointer case here.
    fn emit_dyn_call(
        &mut self,
        fn_ptr: Temp,
        args: &[Temp],
    ) -> Result<(), String> {
        let n_stack = args.len().saturating_sub(8);
        let total = (n_stack * 8).next_multiple_of(16);
        if total > 0 {
            self.sub_sp(total)?;
        }
        for (j, arg) in args.iter().skip(8).enumerate() {
            self.load_slot(X10, *arg)?;
            self.enc.str_uoff(MemSize::X64, X10, SP, (j * 8) as u32)?;
        }
        for (i, arg) in args.iter().take(8).enumerate() {
            self.load_slot(i as u8, *arg)?;
        }
        self.load_slot(X9, fn_ptr)?;
        self.enc.blr(X9);
        if total > 0 {
            self.add_sp(total)?;
        }
        Ok(())
    }
}

/// Whether the program uses `std::net` (Linux-only): any call to a
/// `ferra_net_*` helper, `ferra_string_from_utf8` / `ferra_utf8_validate`,
/// or a `DropKind::NetSocket` drop.
fn prog_uses_net(prog: &IrProgram) -> bool {
    prog.fns.iter().any(|f| {
        f.instrs.iter().any(|i| match i {
            IrInstr::Call { name, .. } => {
                name.starts_with("ferra_net_")
                    || name == "ferra_string_from_utf8"
                    || name == "ferra_utf8_validate"
            }
            IrInstr::Drop { kind, .. } => matches!(kind, DropKind::NetSocket),
            _ => false,
        })
    })
}

/// v3.2: whether the program uses an x86-64-only runtime helper
/// (see `ir_uses_v32_x86_only` in `main.rs`): atomics, `sleep` /
/// `yield`, or `select`. The ARM64 emitter has no such helpers.
fn prog_uses_v32_x86_only(prog: &IrProgram) -> bool {
    prog.fns.iter().any(|f| {
        f.instrs.iter().any(|i| match i {
            IrInstr::Call { name, .. } => {
                name.starts_with("ferra_atomic_")
                    || name == "ferra_thread_sleep"
                    || name == "ferra_thread_yield"
                    || name == "ferra_channel_select2"
            }
            _ => false,
        })
    })
}

/// v4.0: whether the program uses `std::sync::Condvar` — any call
/// to a `ferra_condvar_*` helper. The ARM64 emitter has no such
/// helpers (docs/design/V4.0.md §6.4).
fn prog_uses_condvar(prog: &IrProgram) -> bool {
    prog.fns.iter().any(|f| {
        f.instrs.iter().any(|i| match i {
            IrInstr::Call { name, .. } => name.starts_with("ferra_condvar_"),
            _ => false,
        })
    })
}

/// Emit a whole program: entry, all user functions, then the runtime
/// helpers. Returns the code, rodata, symbols, imports and fixups;
/// all fixups are resolved against the provisional layout and none
/// may remain unresolved.
pub fn emit_arm64_program(prog: &IrProgram) -> Result<Arm64Output, String> {
    if prog_uses_net(prog) {
        return Err("arm64: std::net is not supported on macOS aarch64".to_string());
    }
    // v3.2: atomics / sleep / yield / select have no ARM64 helpers yet.
    if prog_uses_v32_x86_only(prog) {
        return Err(
            "arm64: atomics, std::thread::sleep / yield_now and std::sync::mpsc::select are not supported on macOS aarch64"
                .to_string(),
        );
    }
    // v4.0: `Condvar` has no ARM64 helper yet (docs/design/V4.0.md
    // §6.4): the macOS `pthread_cond_*` runtime is x86-64-only in
    // this milestone.
    // v4.11: `std::time` (`_clock_gettime`) and the `std::io`
    // fd/buffered/stdin helpers (`_read`/`_write`/`_open`/
    // `_close`) are implemented below; `std::process` still
    // has no ARM64 helpers (consistent with the main.rs gate).
    if prog.fns.iter().any(|f| {
        f.instrs.iter().any(|i| match i {
            IrInstr::Call { name, .. } => name.starts_with("ferra_process_"),
            _ => false,
        })
    }) {
        return Err(
            "arm64: std::process is not supported on macOS aarch64".to_string(),
        );
    }
    if prog_uses_condvar(prog) {
        return Err(
            "arm64: std::sync::Condvar is not supported on macOS aarch64"
                .to_string(),
        );
    }
    let mut e = Arm64Emitter::new();
    let quads = e.build_rodata(prog);
    e.emit_macos_entry(prog)?;
    for i in 0..prog.fns.len() {
        e.emit_fn(prog, i)?;
    }
    e.emit_runtime(prog)?;
    let (stubs_vaddr, rodata_vaddr) = e.resolve_fixups()?;
    Ok(Arm64Output {
        code: e.enc.bytes().to_vec(),
        rodata: e.rodata,
        data_quads: quads,
        symbols: e.syms,
        labels: e.labels,
        locals: e.locals,
        data: e.data,
        imports: MAC64_IMPORTS.iter().map(|s| s.to_string()).collect(),
        fixups: e.fixups,
        text_vaddr: MAC64_TEXT_VADDR + MAC64_TEXT_OFF,
        rodata_vaddr,
        stubs_vaddr,
    })
}

impl Arm64Emitter {
    // -- runtime -----------------------------------------------------------

    /// Emit every runtime helper, in the same order as the x86
    /// `emit_runtime` (minus the Linux-only `std::net` helpers).
    fn emit_runtime(&mut self, prog: &IrProgram) -> Result<(), String> {
        self.emit_alloc()?;
        self.emit_free()?;
        self.emit_realloc()?;
        self.emit_write_fd()?;
        self.emit_exit()?;
        self.emit_futex_wait()?;
        self.emit_futex_wake()?;
        self.emit_write_i64()?;
        self.emit_write_bool()?;
        self.emit_write_str()?;
        self.emit_str_eq()?;
        self.emit_str_cmp()?;
        self.emit_str_case(true)?;
        self.emit_str_case(false)?;
        self.emit_char_case(true)?;
        self.emit_char_case(false)?;
        self.emit_string_from()?;
        self.emit_box_new()?;
        self.emit_drop_string()?;
        self.emit_drop("ferra_drop_box", "db_done")?;
        self.emit_drop("ferra_drop_vec", "dv_done")?;
        self.emit_drop("ferra_drop_slice", "dsl_done")?;
        self.emit_vec_new()?;
        self.emit_vec_push()?;
        self.emit_slice_new()?;
        self.emit_slice_of_array()?;
        self.emit_enum_new()?;
        self.emit_drop_vec_string()?;
        self.emit_string_from_cstr()?;
        self.emit_string_from_bytes()?;
        self.emit_str_concat()?;
        self.emit_str_slice()?;
        self.emit_stdlib_batch()?;
        self.emit_string_from_char()?;
        self.emit_int_to_string()?;
        self.emit_bool_to_string()?;
        self.emit_str_contains()?;
        self.emit_str_find()?;
        self.emit_path_to_cstr()?;
        self.emit_write_to_string(false)?;
        self.emit_write_bytes(false)?;
        // v4.6: `std::fs::append` / `append_bytes`.
        self.emit_write_to_string(true)?;
        self.emit_write_bytes(true)?;
        self.emit_set_executable()?;
        self.emit_args()?;
        self.emit_read_to_string()?;
        // v4.11: `std::time` via libSystem `_clock_gettime`.
        self.emit_unix_now()?;
        self.emit_clock_nanos()?;
        self.emit_create_dir_all()?;
        self.emit_read_dir()?;
        self.emit_current_dir()?;
        self.emit_remove_file()?;
        self.emit_remove_dir()?;
        self.emit_read_stdin_line()?;
        self.emit_read_stdin_bytes()?;
        // v4.11: real `std::io` fd helpers; `std::process`
        // stays Err/-1 stubs (gated in emit_arm64_program).
        self.emit_io_read_fd()?;
        self.emit_io_write_fd()?;
        self.emit_io_close_fd()?;
        self.emit_io_open()?;
        self.emit_process_stubs()?;
        self.emit_mutex_new()?;
        self.emit_mutex_lock()?;
        self.emit_mutex_unlock()?;
        self.emit_mutex_lock_poisoned()?;
        self.emit_mutex_try_lock()?;
        self.emit_mutex_is_poisoned()?;
        self.emit_thread_spawn()?;
        self.emit_thread_join()?;
        self.emit_channel_new()?;
        self.emit_channel_send()?;
        self.emit_channel_recv()?;
        self.emit_channel_new_unbounded()?;
        self.emit_channel_try_send()?;
        self.emit_channel_try_recv()?;
        self.emit_channel_clone_sender()?;
        self.emit_channel_sender_drop()?;
        self.emit_channel_receiver_drop()?;
        self.emit_init_args()?;
        self.emit_thread_trampoline()?;
        // Panics (each writes its message to stderr, then exits 101).
        self.emit_panic(
            "ferra_panic_divzero",
            ".Lferra_divzero",
            "error: division by zero\n".len(),
        )?;
        self.emit_panic(
            "ferra_panic_index",
            ".Lferra_index",
            "error: index out of bounds\n".len(),
        )?;
        self.emit_panic("ferra_panic_oom", ".Lferra_oom", "error: out of memory\n".len())?;
        self.emit_panic(
            "ferra_panic_chan_closed",
            ".Lferra_chan_closed",
            "error: channel closed\n".len(),
        )?;
        self.emit_panic(
            "ferra_panic_chan_cap",
            ".Lferra_chan_cap",
            "error: channel capacity must be > 0\n".len(),
        )?;
        // v3.2: `Mutex` poisoning (docs/design/V3.2.md §5.2).
        self.emit_panic(
            "ferra_panic_mutex_poisoned",
            ".Lferra_mutex_poisoned",
            "error: mutex is poisoned\n".len(),
        )?;
        // v4.0: `dyn Trait` (§8.2) — the vtable initializer (only
        // when the program has vtables) and the drop helper.
        if !prog.dyn_vtables.is_empty() {
            self.emit_dyn_vtables_init(prog)?;
        }
        self.emit_dyn_drop()?;
        // v4.11: closure environment drop helper.
        self.emit_closure_drop()?;
        Ok(())
    }

    /// A panic helper: write `len` bytes of rodata `data` to stderr,
    /// then exit 101 via `ferra_exit`.
    fn emit_panic(&mut self, sym: &str, data: &str, len: usize) -> Result<(), String> {
        self.sym(sym);
        self.mov_imm(X0, 2);
        self.lea_data(X1, data)?;
        self.mov_imm(X2, len as u64);
        self.bl_code("ferra_write_fd")?;
        self.mov_imm(X0, 101);
        self.b_code("ferra_exit")?;
        Ok(())
    }

    /// The allocator lock: one word (`ferra_alloc_lock`, 0 =
    /// free) guarding `ferra_alloc` / `ferra_free` — the arena
    /// bump pointer, the freelist, and the `_mmap`/`_munmap`
    /// paths — so two threads allocating at once cannot hand
    /// out overlapping blocks (docs/design/NET.md §7 Q16). A plain
    /// spinlock, mirroring the macOS x86-64 arm in `elf.rs`:
    /// the `pthread_mutex_t` used by `Mutex` needs a heap
    /// object and one-time init, which cannot run before the
    /// first allocation; hold times are a few instructions
    /// (one `_mmap` at most), so spinning is acceptable.
    /// Acquire is an `LDAXR`/`STXR` exclusive-monitor loop
    /// (`yield` while contended — the AArch64 counterpart of
    /// x86 `pause`); release is a single `STLR` of zero.
    /// Both sequences preserve x0 (the caller's size /
    /// pointer / return value); the acquire clobbers only
    /// x9–x12. `spin` / `done` are this site's local labels —
    /// `alloc` and `free` each emit their own copy, so the
    /// labels must differ per site.
    fn emit_alloc_lock_acquire(&mut self, spin: &str, done: &str) -> Result<(), String> {
        let try_label = format!("{spin}_try");
        self.lea_data(X9, "ferra_alloc_lock")?;
        self.mov_imm(X10, 1); // new value
        self.local(spin);
        self.enc.ldaxr(X11, X9); // ldaxr x11, [x9] (acquire)
        self.cbz_local(X11, &try_label)?; // 0 = free: try to claim
        // Contended: yield and retry.
        self.enc.yield_hint();
        self.b_local(spin)?;
        self.local(&try_label);
        self.enc.stxr(X12, X10, X9); // stxr w12, x10, [x9]
        // A 32-bit write zeroes the top half of x12, so the
        // 64-bit CBNZ below sees exactly the 0/1 status.
        self.cbnz_local(X12, spin)?; // store failed: retry
        self.local(done);
        Ok(())
    }

    /// Release the allocator lock (see
    /// `emit_alloc_lock_acquire`): a single release store of
    /// zero. Preserves every register — `STLR` writes memory
    /// only — so it can run on the return path of
    /// `ferra_alloc` with x0 already holding the result.
    fn emit_alloc_lock_release(&mut self) -> Result<(), String> {
        self.lea_data(X9, "ferra_alloc_lock")?;
        self.enc.stlr(XZR, X9); // stlr xzr, [x9]
        Ok(())
    }

    /// Allocator v2 (docs/design/ALLOC-V2.md): push a freed
    /// small block (base in x13, total in x11, `total <= 4096`
    /// — larger blocks are `_munmap`ped, so exact size classes
    /// `total / 8` suffice here) onto its free list, marking
    /// the header's freed bit. Clobbers x12, x14, x15 (and x9
    /// via `and_const`'s fallback).
    fn emit_bucket_insert(&mut self) -> Result<(), String> {
        self.mov_imm(X14, 1u64 << 63);
        self.enc.orr_reg(true, X14, X11, X14, Shift::Lsl, 0)?;
        self.enc.str_uoff(MemSize::X64, X14, X13, 0)?; // marked header
        self.enc.lsr_imm(true, X12, X11, 3)?; // class = total / 8
        self.lea_data(X14, "ferra_buckets")?;
        self.enc.add_reg(true, X14, X14, X12, Shift::Lsl, 3)?;
        self.enc.ldr_uoff(MemSize::X64, X15, X14, 0)?; // old head
        self.enc.str_uoff(MemSize::X64, X15, X13, 8)?; // next at payload+0
        self.enc.str_uoff(MemSize::X64, X13, X14, 0)?; // head = base
        Ok(())
    }

    /// Allocator v2 quarantine enqueue (docs/design/ALLOC-V2.md):
    /// block base in x13, total in x11. The payload is left
    /// untouched (the external ring holds the pointer). The
    /// ring (262144 entries, 2 MiB) is lazily `_mmap`ped on
    /// first use; eviction to the free lists happens while the
    /// count would reach 262144 or quarantined bytes would
    /// exceed 24 MiB. `tag` prefixes the local labels.
    /// Clobbers x9, x10, x12, x14-x16 and (on the lazy-mmap
    /// path) x0-x5; preserves x13/x11.
    fn emit_quarantine(&mut self, tag: &str) -> Result<(), String> {
        let have = format!("{tag}_have");
        let evcheck = format!("{tag}_evcheck");
        let evict = format!("{tag}_evict");
        let evtail = format!("{tag}_evtail");
        let enqueue = format!("{tag}_enqueue");
        let qdone = format!("{tag}_qdone");
        // Mark the header freed (payload untouched).
        self.mov_imm(X14, 1u64 << 63);
        self.enc.orr_reg(true, X14, X11, X14, Shift::Lsl, 0)?;
        self.enc.str_uoff(MemSize::X64, X14, X13, 0)?;
        self.load_quad(X14, "ferra_q_ring")?;
        self.cbnz_local(X14, &have)?;
        self.push2(X13, X11)?;
        self.zero_reg(X0);
        self.mov_imm(X1, 2097152);
        self.mov_imm(X2, 3); // PROT_READ|PROT_WRITE
        self.mov_imm(X3, 0x1002); // MAP_PRIVATE|MAP_ANON
        self.mov_imm(X4, u64::MAX); // fd = -1
        self.zero_reg(X5);
        self.bl_import("mmap")?;
        self.enc.cmn_imm(true, X0, 1, false)?; // MAP_FAILED == -1
        self.bcond_code(Cond::Eq, "ferra_panic_oom")?;
        self.store_quad("ferra_q_ring", X0)?;
        self.pop2(X13, X11)?;
        self.local(&have);
        self.local(&evcheck);
        self.load_quad(X14, "ferra_q_count")?;
        self.enc.cmp_imm(true, X14, 64, true)?; // 262144 = 64 << 12
        self.bcond_local(Cond::Hs, &evict)?;
        self.load_quad(X14, "ferra_q_bytes")?;
        self.enc.add_reg(true, X14, X14, X11, Shift::Lsl, 0)?;
        self.mov_imm(X15, 25165824); // 24 MiB byte cap
        self.enc.cmp_reg(true, X14, X15, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Ls, &enqueue)?;
        self.load_quad(X14, "ferra_q_count")?;
        self.cbz_local(X14, &enqueue)?;
        self.local(&evict);
        self.push2(X13, X11)?;
        self.load_quad(X14, "ferra_q_ring")?;
        self.load_quad(X15, "ferra_q_head")?;
        self.enc.add_reg(true, X16, X14, X15, Shift::Lsl, 3)?;
        self.enc.ldr_uoff(MemSize::X64, X13, X16, 0)?; // evicted base
        self.enc.add_imm(true, X15, X15, 1, false)?;
        self.enc.cmp_imm(true, X15, 64, true)?;
        self.bcond_local(Cond::Lo, &evtail)?;
        self.zero_reg(X15);
        self.local(&evtail);
        self.store_quad("ferra_q_head", X15)?;
        self.load_quad(X14, "ferra_q_count")?;
        self.enc.sub_imm(true, X14, X14, 1, false)?;
        self.store_quad("ferra_q_count", X14)?;
        self.enc.ldr_uoff(MemSize::X64, X11, X13, 0)?;
        self.and_const(X11, X11, !(1u64 << 63))?; // total
        self.load_quad(X14, "ferra_q_bytes")?;
        self.enc.sub_reg(true, X14, X14, X11, Shift::Lsl, 0)?;
        self.store_quad("ferra_q_bytes", X14)?;
        self.emit_bucket_insert()?;
        self.pop2(X13, X11)?;
        self.b_local(&evcheck)?;
        self.local(&enqueue);
        self.load_quad(X14, "ferra_q_ring")?;
        self.load_quad(X15, "ferra_q_tail")?;
        self.enc.add_reg(true, X16, X14, X15, Shift::Lsl, 3)?;
        self.enc.str_uoff(MemSize::X64, X13, X16, 0)?;
        self.enc.add_imm(true, X15, X15, 1, false)?;
        self.enc.cmp_imm(true, X15, 64, true)?;
        self.bcond_local(Cond::Lo, &qdone)?;
        self.zero_reg(X15);
        self.local(&qdone);
        self.store_quad("ferra_q_tail", X15)?;
        self.load_quad(X14, "ferra_q_count")?;
        self.enc.add_imm(true, X14, X14, 1, false)?;
        self.store_quad("ferra_q_count", X14)?;
        self.load_quad(X14, "ferra_q_bytes")?;
        self.enc.add_reg(true, X14, X14, X11, Shift::Lsl, 0)?;
        self.store_quad("ferra_q_bytes", X14)?;
        Ok(())
    }

    /// `ferra_alloc(size in x0) -> x0`: allocator v2
    /// (docs/design/ALLOC-V2.md), mirroring the x86-64 hosted
    /// allocator. Small blocks (`total <= 4096`) come from
    /// exact size-class free lists (first fit upward, 64-node
    /// scan cap, split when the remainder is >= 32) or bump
    /// allocation in 256 KiB `_mmap` chunks (chunk tail
    /// recycled); larger blocks are page-rounded `_mmap`s.
    /// Panics OOM on failure. Thread-safe under the allocator
    /// lock. Preserves x19-x24 (saved/restored).
    fn emit_alloc(&mut self) -> Result<(), String> {
        self.sym("ferra_alloc");
        self.emit_alloc_lock_acquire("al_spin", "al_done")?;
        self.push2(X19, X20)?;
        self.push2(X21, X22)?;
        self.push2(X23, X24)?;
        // total = max(16, align8(size + 8)) in x19.
        self.enc.add_imm(true, X19, X0, 15, false)?;
        self.and_const(X19, X19, !7u64)?;
        self.enc.cmp_imm(true, X19, 16, false)?;
        self.bcond_local(Cond::Hs, "al_sz")?;
        self.mov_imm(X19, 16);
        self.local("al_sz");
        self.mov_imm(X11, 4096);
        self.enc.cmp_reg(true, X19, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hi, "alloc_mmap")?;
        self.enc.lsr_imm(true, X20, X19, 3)?; // class
        self.local("al_class");
        self.enc.cmp_imm(true, X20, 513, false)?;
        self.bcond_local(Cond::Hs, "al_bump")?;
        self.lea_data(X23, "ferra_buckets")?;
        self.enc.add_reg(true, X23, X23, X20, Shift::Lsl, 3)?; // bucket slot
        self.enc.ldr_uoff(MemSize::X64, X21, X23, 0)?; // node
        self.mov_imm(X22, 64); // scan cap
        self.local("al_scan");
        self.cbz_local(X21, "al_next")?;
        self.enc.ldr_uoff(MemSize::X64, X11, X21, 0)?;
        self.and_const(X11, X11, !(1u64 << 63))?; // block total
        self.enc.cmp_reg(true, X11, X19, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hs, "al_found")?;
        self.enc.sub_imm(true, X22, X22, 1, false)?;
        self.cbz_local(X22, "al_next")?;
        self.enc.add_imm(true, X23, X21, 8, false)?; // prev slot = &next
        self.enc.ldr_uoff(MemSize::X64, X21, X21, 8)?;
        self.b_local("al_scan")?;
        self.local("al_next");
        self.enc.add_imm(true, X20, X20, 1, false)?;
        self.b_local("al_class")?;
        self.local("al_found");
        self.enc.ldr_uoff(MemSize::X64, X12, X21, 8)?; // next
        self.enc.str_uoff(MemSize::X64, X12, X23, 0)?; // unlink
        self.enc.ldr_uoff(MemSize::X64, X11, X21, 0)?;
        self.and_const(X11, X11, !(1u64 << 63))?;
        self.enc.sub_reg(true, X24, X11, X19, Shift::Lsl, 0)?; // remainder
        self.enc.cmp_imm(true, X24, 32, false)?;
        self.bcond_local(Cond::Lo, "al_whole")?;
        self.enc.str_uoff(MemSize::X64, X19, X21, 0)?; // header = total
        self.enc.add_reg(true, X13, X21, X19, Shift::Lsl, 0)?; // remainder base
        self.mov_reg(X11, X24);
        self.emit_bucket_insert()?;
        self.enc.add_imm(true, X0, X21, 8, false)?;
        self.b_local("alloc_done")?;
        self.local("al_whole");
        self.enc.add_reg(true, X11, X24, X19, Shift::Lsl, 0)?;
        self.enc.str_uoff(MemSize::X64, X11, X21, 0)?; // real total
        self.enc.add_imm(true, X0, X21, 8, false)?;
        self.b_local("alloc_done")?;
        self.local("al_bump");
        self.load_quad(X11, "ferra_arena_cur")?;
        self.load_quad(X12, "ferra_arena_end")?;
        self.enc.sub_reg(true, X14, X12, X11, Shift::Lsl, 0)?; // remaining
        self.enc.cmp_reg(true, X19, X14, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hi, "arena_refill")?;
        self.enc.str_uoff(MemSize::X64, X19, X11, 0)?;
        self.enc.add_reg(true, X13, X11, X19, Shift::Lsl, 0)?;
        self.store_quad("ferra_arena_cur", X13)?;
        self.enc.add_imm(true, X0, X11, 8, false)?;
        self.b_local("alloc_done")?;
        self.local("arena_refill");
        // Recycle the chunk tail (>= 32 bytes) onto its free list.
        self.load_quad(X13, "ferra_arena_cur")?;
        self.cbz_local(X13, "arena_map")?;
        self.load_quad(X11, "ferra_arena_end")?;
        self.enc.sub_reg(true, X11, X11, X13, Shift::Lsl, 0)?;
        self.enc.cmp_imm(true, X11, 32, false)?;
        self.bcond_local(Cond::Lo, "arena_map")?;
        self.emit_bucket_insert()?;
        self.local("arena_map");
        self.zero_reg(X0);
        self.mov_imm(X1, 262144);
        self.mov_imm(X2, 3);
        self.mov_imm(X3, 0x1002);
        self.mov_imm(X4, u64::MAX);
        self.zero_reg(X5);
        self.bl_import("mmap")?;
        self.enc.cmn_imm(true, X0, 1, false)?;
        self.bcond_code(Cond::Eq, "ferra_panic_oom")?;
        self.store_quad("ferra_arena_cur", X0)?;
        self.enc.add_imm(true, X11, X0, 64, true)?; // +262144
        self.store_quad("ferra_arena_end", X11)?;
        self.b_local("al_bump")?;
        self.local("alloc_mmap");
        self.enc.add_imm(true, X11, X19, 4095, false)?;
        self.and_const(X11, X11, !4095u64)?; // page-rounded total
        self.mov_reg(X24, X11); // mapped size (callee-saved)
        self.zero_reg(X0);
        self.mov_reg(X1, X11);
        self.mov_imm(X2, 3);
        self.mov_imm(X3, 0x1002);
        self.mov_imm(X4, u64::MAX);
        self.zero_reg(X5);
        self.bl_import("mmap")?;
        self.enc.cmn_imm(true, X0, 1, false)?;
        self.bcond_code(Cond::Eq, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, X24, X0, 0)?;
        self.enc.add_imm(true, X0, X0, 8, false)?;
        self.local("alloc_done");
        self.emit_alloc_lock_release()?;
        self.pop2(X23, X24)?;
        self.pop2(X21, X22)?;
        self.pop2(X19, X20)?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_free(ptr in x0)`: allocator v2. Null, already
    /// freed (header bit 63) and bogus small totals are
    /// no-ops; small blocks enter the quarantine ring;
    /// larger blocks are `_munmap`ped. Thread-safe under the
    /// allocator lock (taken after the cheap checks, with a
    /// re-check under the lock).
    fn emit_free(&mut self) -> Result<(), String> {
        self.sym("ferra_free");
        self.cbz_local(X0, "free_done")?;
        self.enc.ldur(MemSize::X64, X11, X0, -8)?;
        self.and_const(X12, X11, 1u64 << 63)?;
        self.cbnz_local(X12, "free_done")?; // double free
        self.enc.cmp_imm(true, X11, 16, false)?;
        self.bcond_local(Cond::Lo, "free_done")?;
        self.emit_alloc_lock_acquire("fl_spin", "fl_done")?;
        self.enc.ldur(MemSize::X64, X11, X0, -8)?;
        self.and_const(X12, X11, 1u64 << 63)?;
        self.cbnz_local(X12, "free_unlock")?;
        self.enc.cmp_imm(true, X11, 16, false)?;
        self.bcond_local(Cond::Lo, "free_unlock")?;
        self.mov_imm(X12, 4096);
        self.enc.cmp_reg(true, X11, X12, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hi, "free_munmap")?;
        self.enc.sub_imm(true, X13, X0, 8, false)?; // base
        self.emit_quarantine("f_q")?;
        self.b_local("free_unlock")?;
        self.local("free_munmap");
        self.mov_reg(X1, X11); // size
        self.enc.sub_imm(true, X0, X0, 8, false)?; // base
        self.bl_import_sxtw("munmap")?; // result ignored
        self.local("free_unlock");
        self.emit_alloc_lock_release()?;
        self.local("free_done");
        self.enc.ret();
        Ok(())
    }

    /// `ferra_realloc(ptr in x0, size in x1) -> x0`: in place
    /// when the new size fits the old usable size, else
    /// allocate-copy-free. A null pointer behaves like
    /// `ferra_alloc` (tail call).
    fn emit_realloc(&mut self) -> Result<(), String> {
        self.sym("ferra_realloc");
        self.cbnz_local(X0, "re_grow")?;
        self.mov_reg(X0, X1);
        self.b_code("ferra_alloc")?; // tail call
        self.local("re_grow");
        self.enc.ldur(MemSize::X64, X10, X0, -8)?;
        self.and_const(X10, X10, !(1u64 << 63))?;
        self.enc.sub_imm(true, X10, X10, 8, false)?; // old usable
        self.enc.cmp_reg(true, X1, X10, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Ls, "re_done")?; // fits: same block
        self.push1(X0)?; // old ptr
        self.push1(X1)?; // new size
        self.mov_reg(X0, X1);
        self.bl_code("ferra_alloc")?;
        self.push1(X0)?; // new ptr
        // Stack: [sp] = new ptr, [sp+8] = new size, [sp+16] = old ptr.
        self.enc.ldr_uoff(MemSize::X64, X10, SP, 16)?; // old ptr
        self.enc.ldur(MemSize::X64, X11, X10, -8)?;
        self.and_const(X11, X11, !(1u64 << 63))?;
        self.enc.sub_imm(true, X11, X11, 8, false)?; // old usable size
        self.enc.ldr_uoff(MemSize::X64, X12, SP, 8)?; // new size
        self.enc.cmp_reg(true, X11, X12, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Ls, "re_copy")?; // old usable <= new size
        self.mov_reg(X11, X12); // copy new size
        self.local("re_copy");
        self.enc.ldr_uoff(MemSize::X64, X0, SP, 0)?; // dst = new ptr
        self.enc.ldr_uoff(MemSize::X64, X1, SP, 16)?; // src = old ptr
        self.mov_reg(X2, X11); // count
        let tag = self.fresh_tag("realloc");
        self.emit_memcpy(X0, X1, X2, &tag)?;
        self.enc.ldr_uoff(MemSize::X64, X0, SP, 16)?; // old ptr
        self.bl_code("ferra_free")?;
        self.enc.ldr_uoff(MemSize::X64, X0, SP, 0)?; // new ptr
        self.add_sp(48)?;
        self.local("re_done");
        self.enc.ret();
        Ok(())
    }

    /// `ferra_write_fd(fd in x0, buf in x1, len in x2)`: one
    /// `_write` call; the return value is ignored (fire-and-forget).
    fn emit_write_fd(&mut self) -> Result<(), String> {
        self.sym("ferra_write_fd");
        self.bl_import("write")?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_exit(code in x0)`: end the whole process. Never
    /// returns; the self-branch is the `ud2` equivalent.
    fn emit_exit(&mut self) -> Result<(), String> {
        self.sym("ferra_exit");
        self.bl_import("exit")?;
        self.enc.b(0)?;
        Ok(())
    }

    /// `ferra_futex_wait(box in x0, offset in x1, expected in x2)`:
    /// `_pthread_cond_wait` on the `pthread_cond_t` whose pointer
    /// is at `box + offset`, with the `pthread_mutex_t` whose
    /// pointer is at `box + 0` (§4.5.3: both are dereferenced —
    /// the lock is held on entry and re-acquired on wake).
    /// `expected` is ignored. The return value is ignored.
    fn emit_futex_wait(&mut self) -> Result<(), String> {
        self.sym("ferra_futex_wait");
        self.mov_reg(X10, X1); // offset
        self.enc.ldr_uoff(MemSize::X64, X1, X0, 0)?; // mutex = [box]
        self.enc.add_reg(true, X10, X0, X10, Shift::Lsl, 0)?; // box + off
        self.enc.ldr_uoff(MemSize::X64, X0, X10, 0)?; // cond = [box+off]
        self.bl_import_sxtw("pthread_cond_wait")?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_futex_wake(box in x0, offset in x1, count in x2)`:
    /// `_pthread_cond_signal` when count == 1,
    /// `_pthread_cond_broadcast` otherwise (count 0: nothing).
    /// The cond pointer is dereferenced from `box + offset`.
    fn emit_futex_wake(&mut self) -> Result<(), String> {
        self.sym("ferra_futex_wake");
        self.enc.add_reg(true, X10, X0, X1, Shift::Lsl, 0)?; // box + off
        self.enc.ldr_uoff(MemSize::X64, X0, X10, 0)?; // cond = [box+off]
        self.cbz_local(X2, "fw_done")?;
        self.enc.mov_imm64(X10, 1);
        self.enc.cmp_reg(true, X2, X10, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Eq, "fw_one")?;
        self.bl_import_sxtw("pthread_cond_broadcast")?;
        self.enc.ret();
        self.local("fw_one");
        self.bl_import_sxtw("pthread_cond_signal")?;
        self.enc.ret();
        self.local("fw_done");
        self.enc.ret();
        Ok(())
    }

    /// `ferra_write_i64(value in x0, fd in x1)`: signed decimal
    /// rendering (including INT64_MIN) into a 32-byte stack
    /// buffer, then one `ferra_write_fd`.
    fn emit_write_i64(&mut self) -> Result<(), String> {
        self.sym("ferra_write_i64");
        self.mov_reg(X10, X1); // fd
        self.sub_sp(32)?;
        self.enc.add_imm(true, X11, SP, 32, false)?; // end
        self.mov_reg(X12, X0); // original, for the sign
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Ge, "wi64_mag")?;
        self.enc.neg(true, X0, X0); // unsigned magnitude
        self.local("wi64_mag");
        self.mov_imm(X2, 10);
        self.local("wi64_loop");
        self.enc.udiv(true, X13, X0, X2);
        self.enc.msub(true, X14, X13, X2, X0); // rem = x0 - quot*10
        self.enc.add_imm(true, X14, X14, 48, false)?; // '0' + digit
        self.enc.sub_imm(true, X11, X11, 1, false)?;
        self.enc.strb(X14, X11, 0)?;
        self.mov_reg(X0, X13); // quot
        self.cbnz_local(X0, "wi64_loop")?;
        self.enc.cmp_imm(true, X12, 0, false)?;
        self.bcond_local(Cond::Ge, "wi64_write")?;
        self.enc.sub_imm(true, X11, X11, 1, false)?;
        self.mov_imm(X14, 45); // '-'
        self.enc.strb(X14, X11, 0)?;
        self.local("wi64_write");
        self.mov_reg(X0, X10); // fd
        self.mov_reg(X1, X11); // ptr
        self.enc.add_imm(true, X2, SP, 32, false)?; // end
        self.enc.sub_reg(true, X2, X2, X11, Shift::Lsl, 0)?; // len
        self.bl_code("ferra_write_fd")?;
        self.add_sp(32)?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_write_bool(value in x0, fd in x1)`: "true"/"false".
    fn emit_write_bool(&mut self) -> Result<(), String> {
        self.sym("ferra_write_bool");
        self.mov_reg(X10, X1); // fd
        self.cbz_local(X0, "wb_false")?;
        self.lea_data(X1, ".Lferra_true")?;
        self.mov_imm(X2, 4);
        self.b_local("wb_write")?;
        self.local("wb_false");
        self.lea_data(X1, ".Lferra_false")?;
        self.mov_imm(X2, 5);
        self.local("wb_write");
        self.mov_reg(X0, X10);
        self.bl_code("ferra_write_fd")?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_write_str(ptr in x0, fd in x1)`: length is `*(ptr - 8)`.
    fn emit_write_str(&mut self) -> Result<(), String> {
        self.sym("ferra_write_str");
        self.mov_reg(X10, X1); // fd
        self.enc.ldur(MemSize::X64, X2, X0, -8)?; // len
        self.mov_reg(X1, X0); // ptr
        self.mov_reg(X0, X10); // fd
        self.bl_code("ferra_write_fd")?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_str_eq(ptr1 in x0, ptr2 in x1)`: 1 if the contents
    /// are equal, 0 otherwise.
    fn emit_str_eq(&mut self) -> Result<(), String> {
        self.sym("ferra_str_eq");
        self.enc.ldur(MemSize::X64, X2, X0, -8)?; // len1
        self.enc.ldur(MemSize::X64, X3, X1, -8)?; // len2
        self.enc.cmp_reg(true, X2, X3, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Ne, "seq_false")?;
        self.zero_reg(X10); // i = 0
        self.local("seq_loop");
        self.enc.cmp_reg(true, X10, X2, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Eq, "seq_true")?;
        self.enc.add_reg(true, X11, X0, X10, Shift::Lsl, 0)?;
        self.enc.ldrb(X12, X11, 0)?;
        self.enc.add_reg(true, X13, X1, X10, Shift::Lsl, 0)?;
        self.enc.ldrb(X14, X13, 0)?;
        self.enc.cmp_reg(true, X12, X14, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Ne, "seq_false")?;
        self.enc.add_imm(true, X10, X10, 1, false)?;
        self.b_local("seq_loop")?;
        self.local("seq_true");
        self.mov_imm(X0, 1);
        self.enc.ret();
        self.local("seq_false");
        self.zero_reg(X0);
        self.enc.ret();
        Ok(())
    }

    /// `ferra_str_cmp(ptr1 in x0, ptr2 in x1)`: -1/0/1,
    /// lexicographic (byte-wise, shorter-is-less on a common prefix).
    fn emit_str_cmp(&mut self) -> Result<(), String> {
        self.sym("ferra_str_cmp");
        self.enc.ldur(MemSize::X64, X2, X0, -8)?; // len1
        self.enc.ldur(MemSize::X64, X3, X1, -8)?; // len2
        self.mov_reg(X10, X2); // min = len1
        self.enc.cmp_reg(true, X10, X3, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Ls, "sc_min")?; // len1 <= len2: keep
        self.mov_reg(X10, X3); // min = len2
        self.local("sc_min");
        self.zero_reg(X11); // i = 0
        self.local("sc_loop");
        self.enc.cmp_reg(true, X11, X10, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Eq, "sc_len")?;
        self.enc.add_reg(true, X12, X0, X11, Shift::Lsl, 0)?;
        self.enc.ldrb(X13, X12, 0)?;
        self.enc.add_reg(true, X14, X1, X11, Shift::Lsl, 0)?;
        self.enc.ldrb(X15, X14, 0)?;
        self.enc.cmp_reg(true, X13, X15, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Ne, "sc_diff")?;
        self.enc.add_imm(true, X11, X11, 1, false)?;
        self.b_local("sc_loop")?;
        self.local("sc_diff");
        self.mov_imm(X0, 1);
        self.enc.cmp_reg(true, X13, X15, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hi, "sc_ret")?; // byte1 > byte2 -> 1
        self.mov_imm(X0, u64::MAX); // -1
        self.enc.ret();
        self.local("sc_len");
        self.enc.cmp_reg(true, X2, X3, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Eq, "sc_eq")?;
        self.mov_imm(X0, 1);
        self.enc.cmp_reg(true, X2, X3, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hi, "sc_ret")?; // len1 > len2 -> 1
        self.mov_imm(X0, u64::MAX); // -1
        self.enc.ret();
        self.local("sc_eq");
        self.zero_reg(X0);
        self.local("sc_ret");
        self.enc.ret();
        Ok(())
    }

    /// `ferra_str_lower` / `ferra_str_upper` (src ptr in x0): a
    /// fresh `String` with ASCII letters mapped to lower/upper
    /// case; non-ASCII bytes pass through unchanged.
    fn emit_str_case(&mut self, lower: bool) -> Result<(), String> {
        let (name, lo, hi, loop_l, store_l, done_l): (&str, u32, u32, &str, &str, &str) =
            if lower {
                ("ferra_str_lower", 65, 90, "sl_loop", "sl_store", "sl_done")
            } else {
                ("ferra_str_upper", 97, 122, "su_loop", "su_store", "su_done")
            };
        self.sym(name);
        self.enc.ldur(MemSize::X64, X10, X0, -8)?; // len
        self.push1(X0)?; // src
        self.push1(X10)?; // len
        self.enc.add_imm(true, X0, X10, 8, false)?; // alloc len+8
        self.bl_code("ferra_alloc")?;
        self.pop1(X11)?; // len
        self.pop1(X1)?; // src
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, X11, X0, 0)?; // length prefix
        self.enc.add_imm(true, X12, X0, 8, false)?; // dst
        self.zero_reg(X13); // i = 0
        self.local(loop_l);
        self.enc.cmp_reg(true, X13, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hs, done_l)?;
        self.enc.add_reg(true, X14, X1, X13, Shift::Lsl, 0)?;
        self.enc.ldrb(X15, X14, 0)?;
        self.enc.cmp_imm(true, X15, lo, false)?;
        self.bcond_local(Cond::Lo, store_l)?;
        self.enc.cmp_imm(true, X15, hi, false)?;
        self.bcond_local(Cond::Hi, store_l)?;
        if lower {
            self.enc.add_imm(true, X15, X15, 32, false)?;
        } else {
            self.enc.sub_imm(true, X15, X15, 32, false)?;
        }
        self.local(store_l);
        self.enc.add_reg(true, X10, X12, X13, Shift::Lsl, 0)?;
        self.enc.strb(X15, X10, 0)?;
        self.enc.add_imm(true, X13, X13, 1, false)?;
        self.b_local(loop_l)?;
        self.local(done_l);
        self.mov_reg(X0, X12); // data pointer
        self.enc.ret();
        Ok(())
    }

    /// `ferra_char_lower` / `ferra_char_upper` (code point in x0):
    /// the ASCII case mapping, or the input unchanged.
    fn emit_char_case(&mut self, lower: bool) -> Result<(), String> {
        let (name, lo, hi, done_l): (&str, u32, u32, &str) = if lower {
            ("ferra_char_lower", 65, 90, "cl_done")
        } else {
            ("ferra_char_upper", 97, 122, "cu_done")
        };
        self.sym(name);
        self.enc.cmp_imm(true, X0, lo, false)?;
        self.bcond_local(Cond::Lo, done_l)?;
        self.enc.cmp_imm(true, X0, hi, false)?;
        self.bcond_local(Cond::Hi, done_l)?;
        if lower {
            self.enc.add_imm(true, X0, X0, 32, false)?;
        } else {
            self.enc.sub_imm(true, X0, X0, 32, false)?;
        }
        self.local(done_l);
        self.enc.ret();
        Ok(())
    }

    /// `ferra_string_from(src ptr in x0)`: heap-allocate a copy of
    /// a `&str`/`String` — length prefix + copied bytes — and
    /// return the data pointer (same layout as a literal).
    fn emit_string_from(&mut self) -> Result<(), String> {
        self.sym("ferra_string_from");
        self.enc.ldur(MemSize::X64, X10, X0, -8)?; // len
        self.push1(X0)?; // src
        self.push1(X10)?; // len
        self.enc.add_imm(true, X0, X10, 8, false)?; // alloc len+8
        self.bl_code("ferra_alloc")?;
        self.pop1(X11)?; // len
        self.pop1(X1)?; // src
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, X11, X0, 0)?; // length prefix
        self.enc.add_imm(true, X12, X0, 8, false)?; // dst
        self.push1(X12)?; // save data pointer
        self.mov_reg(X0, X12);
        self.mov_reg(X2, X11); // count
        let tag = self.fresh_tag("string_from");
        self.emit_memcpy(X0, X1, X2, &tag)?;
        self.pop1(X0)?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_box_new(value in x0)`: allocate one 8-byte slot,
    /// store the value, return the pointer.
    fn emit_box_new(&mut self) -> Result<(), String> {
        self.sym("ferra_box_new");
        self.push1(X0)?; // value
        self.mov_imm(X0, 8);
        self.bl_code("ferra_alloc")?;
        self.pop1(X10)?; // value
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, X10, X0, 0)?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_drop_string(ptr in x0)`: free(ptr - 8). A null
    /// pointer is a no-op.
    fn emit_drop_string(&mut self) -> Result<(), String> {
        self.sym("ferra_drop_string");
        self.cbz_local(X0, "ds_done")?;
        self.enc.sub_imm(true, X0, X0, 8, false)?; // base = ptr - 8
        self.bl_code("ferra_free")?;
        self.local("ds_done");
        self.enc.ret();
        Ok(())
    }

    /// `ferra_drop_box` / `ferra_drop_vec` / `ferra_drop_slice`
    /// (ptr in x0): free(ptr). A null pointer is a no-op. The
    /// slice helper frees only the `[ptr, len]` box, never the
    /// data it views.
    fn emit_drop(&mut self, sym: &'static str, done: &'static str) -> Result<(), String> {
        self.sym(sym);
        self.cbz_local(X0, done)?;
        self.bl_code("ferra_free")?;
        self.local(done);
        self.enc.ret();
        Ok(())
    }

    /// `ferra_vec_new()`: allocate a 16-byte header, len = cap = 0.
    fn emit_vec_new(&mut self) -> Result<(), String> {
        self.sym("ferra_vec_new");
        self.mov_imm(X0, 16);
        self.bl_code("ferra_alloc")?;
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, XZR, X0, 0)?;
        self.enc.str_uoff(MemSize::X64, XZR, X0, 8)?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_vec_push(vec in x0, elem in x1)`: append `elem`,
    /// growing with `ferra_realloc` (doubling capacity, first
    /// growth to 4) when full. Returns the (possibly moved) Vec.
    fn emit_vec_push(&mut self) -> Result<(), String> {
        self.sym("ferra_vec_push");
        self.enc.ldr_uoff(MemSize::X64, X10, X0, 0)?; // len
        self.enc.ldr_uoff(MemSize::X64, X11, X0, 8)?; // cap
        self.enc.cmp_reg(true, X10, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Lo, "vp_store")?; // len < cap: no growth
        self.cbnz_local(X11, "vp_double")?;
        self.mov_imm(X11, 4); // first growth: cap 4
        self.b_local("vp_gotcap")?;
        self.local("vp_double");
        self.enc.add_reg(true, X11, X11, X11, Shift::Lsl, 0)?; // cap *= 2
        self.local("vp_gotcap");
        self.push1(X1)?; // elem
        self.push1(X11)?; // new cap
        self.push1(X0)?; // vec
        self.enc.lsl_imm(true, X10, X11, 3)?; // new_cap * 8
        self.enc.add_imm(true, X10, X10, 16, false)?; // + header
        self.mov_reg(X1, X10); // realloc size
        self.bl_code("ferra_realloc")?;
        self.pop1(X12)?; // old vec (discard)
        self.pop1(X11)?; // new cap
        self.pop1(X1)?; // elem
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, X11, X0, 8)?; // cap
        self.local("vp_store");
        self.enc.ldr_uoff(MemSize::X64, X10, X0, 0)?; // len
        self.enc.lsl_imm(true, X12, X10, 3)?; // len * 8
        self.enc.add_imm(true, X11, X0, 16, false)?;
        self.enc.add_reg(true, X11, X11, X12, Shift::Lsl, 0)?;
        self.enc.str_uoff(MemSize::X64, X1, X11, 0)?; // data[len] = elem
        self.enc.add_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X0, 0)?; // len += 1
        self.enc.ret(); // x0 = vec
        Ok(())
    }

    /// `ferra_slice_new(data in x0, len in x1, start in x2,
    /// end in x3)`: allocate a 16-byte box `[data + start*8,
    /// end - start]` and return it. Panics unless
    /// `start <= end <= len`.
    fn emit_slice_new(&mut self) -> Result<(), String> {
        self.sym("ferra_slice_new");
        self.enc.cmp_reg(true, X1, X3, Shift::Lsl, 0)?; // len vs end
        self.bcond_code(Cond::Lo, "ferra_panic_index")?; // end > len
        self.enc.cmp_reg(true, X2, X3, Shift::Lsl, 0)?; // start vs end
        self.bcond_code(Cond::Hi, "ferra_panic_index")?; // start > end
        self.push1(X0)?; // data
        self.push1(X1)?; // len
        self.push1(X2)?; // start
        self.push1(X3)?; // end
        self.mov_imm(X0, 16);
        self.bl_code("ferra_alloc")?;
        self.pop1(X3)?; // end
        self.pop1(X2)?; // start
        self.pop1(X1)?; // len
        self.pop1(X10)?; // data (box stays in x0)
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.enc.lsl_imm(true, X11, X2, 3)?; // start * 8
        self.enc.add_reg(true, X11, X10, X11, Shift::Lsl, 0)?;
        self.enc.str_uoff(MemSize::X64, X11, X0, 0)?; // box[0]
        self.enc.sub_reg(true, X11, X3, X2, Shift::Lsl, 0)?; // end - start
        self.enc.str_uoff(MemSize::X64, X11, X0, 8)?; // box[1]
        self.enc.ret();
        Ok(())
    }

    /// `ferra_slice_of_array(data in x0, len in x1, start in x2,
    /// end in x3)`: copy elements `[start, end)` of a stack array
    /// into a heap box `[data_ptr:8][len:8][elems...]` and return
    /// it. A stack array's elements live in temps *below* the base
    /// slot, so element `i` is at `data - i*8` and is copied in
    /// ascending order. Panics unless `start <= end <= len`.
    fn emit_slice_of_array(&mut self) -> Result<(), String> {
        self.sym("ferra_slice_of_array");
        self.enc.cmp_reg(true, X1, X3, Shift::Lsl, 0)?;
        self.bcond_code(Cond::Lo, "ferra_panic_index")?;
        self.enc.cmp_reg(true, X2, X3, Shift::Lsl, 0)?;
        self.bcond_code(Cond::Hi, "ferra_panic_index")?;
        self.enc.sub_reg(true, X10, X3, X2, Shift::Lsl, 0)?; // count
        self.push1(X0)?; // data
        self.push1(X2)?; // start
        self.push1(X10)?; // count
        self.enc.lsl_imm(true, X0, X10, 3)?; // count * 8
        self.enc.add_imm(true, X0, X0, 16, false)?; // + header
        self.bl_code("ferra_alloc")?;
        self.pop1(X11)?; // count
        self.pop1(X2)?; // start
        self.pop1(X1)?; // data (box stays in x0)
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.enc.add_imm(true, X12, X0, 16, false)?; // dst
        self.enc.str_uoff(MemSize::X64, X12, X0, 0)?; // box[0]
        self.enc.str_uoff(MemSize::X64, X11, X0, 8)?; // box[1]
        self.enc.lsl_imm(true, X13, X2, 3)?; // start * 8
        self.enc.sub_reg(true, X1, X1, X13, Shift::Lsl, 0)?; // src = &elem[start]
        self.cbz_local(X11, "soa_done")?;
        self.local("soa_loop");
        self.enc.ldr_uoff(MemSize::X64, X10, X1, 0)?;
        self.enc.str_uoff(MemSize::X64, X10, X12, 0)?;
        self.enc.sub_imm(true, X1, X1, 8, false)?; // next stack slot down
        self.enc.add_imm(true, X12, X12, 8, false)?; // next heap slot up
        self.enc.sub_imm(true, X11, X11, 1, false)?;
        self.cbnz_local(X11, "soa_loop")?;
        self.local("soa_done");
        self.enc.ret();
        Ok(())
    }

    /// `ferra_enum_new(tag in x0, payload in x1) -> x0`: allocate
    /// a 16-byte box `[tag:8][payload:8]`.
    fn emit_enum_new(&mut self) -> Result<(), String> {
        self.sym("ferra_enum_new");
        self.push1(X0)?; // tag
        self.push1(X1)?; // payload
        self.mov_imm(X0, 16);
        self.bl_code("ferra_alloc")?;
        self.pop1(X10)?; // payload
        self.pop1(X11)?; // tag
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, X11, X0, 0)?; // tag
        self.enc.str_uoff(MemSize::X64, X10, X0, 8)?; // payload
        self.enc.ret();
        Ok(())
    }

    /// `ferra_drop_vec_string(vec in x0)`: drop every element
    /// `String`, then free the Vec header (tail-jump). A null
    /// pointer is a no-op.
    fn emit_drop_vec_string(&mut self) -> Result<(), String> {
        self.sym("ferra_drop_vec_string");
        self.cbz_local(X0, "dvs_done")?;
        self.push1(X0)?; // vec
        self.enc.ldr_uoff(MemSize::X64, X11, X0, 0)?; // len
        self.enc.add_imm(true, X12, X0, 16, false)?; // data
        self.cbz_local(X11, "dvs_free")?;
        self.local("dvs_loop");
        self.enc.ldr_uoff(MemSize::X64, X0, X12, 0)?; // elem
        self.push1(X11)?;
        self.push1(X12)?;
        self.bl_code("ferra_drop_string")?;
        self.pop1(X12)?;
        self.pop1(X11)?;
        self.enc.add_imm(true, X12, X12, 8, false)?; // next element
        self.enc.sub_imm(true, X11, X11, 1, false)?;
        self.cbnz_local(X11, "dvs_loop")?;
        self.local("dvs_free");
        self.pop1(X0)?; // vec
        self.b_code("ferra_drop_vec")?; // tail jump: free the header
        self.local("dvs_done");
        self.enc.ret();
        Ok(())
    }
}

impl Arm64Emitter {
    /// `mov rd, sp` (ADD-immediate form; `mov_reg` is ORR-based
    /// and cannot take SP as a source).
    fn mov_from_sp(&mut self, rd: u8) -> Result<(), String> {
        self.enc.add_imm(true, rd, SP, 0, false)?;
        Ok(())
    }

    /// `ferra_string_from_cstr(ptr in x0) -> x0`: like
    /// `ferra_string_from`, but the source is a NUL-terminated C
    /// string: measure it first, then allocate len + 8 and copy.
    fn emit_string_from_cstr(&mut self) -> Result<(), String> {
        self.sym("ferra_string_from_cstr");
        self.zero_reg(X10); // len = 0
        self.local("fsc_loop");
        self.enc.add_reg(true, X11, X0, X10, Shift::Lsl, 0)?;
        self.enc.ldrb(X12, X11, 0)?;
        self.cbz_w_local(X12, "fsc_got")?;
        self.enc.add_imm(true, X10, X10, 1, false)?;
        self.b_local("fsc_loop")?;
        self.local("fsc_got");
        self.push1(X0)?; // src
        self.push1(X10)?; // len
        self.enc.add_imm(true, X0, X10, 8, false)?; // alloc len+8
        self.bl_code("ferra_alloc")?;
        self.pop1(X11)?; // len
        self.pop1(X1)?; // src
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, X11, X0, 0)?; // length prefix
        self.enc.add_imm(true, X12, X0, 8, false)?; // dst
        self.push1(X12)?;
        self.mov_reg(X0, X12);
        self.mov_reg(X2, X11); // count
        let tag = self.fresh_tag("string_from_cstr");
        self.emit_memcpy(X0, X1, X2, &tag)?;
        self.pop1(X0)?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_string_from_bytes(src ptr in x0, len in x1) -> x0`:
    /// heap-allocate a length-prefixed copy of `len` bytes at
    /// `src` and return the data pointer.
    fn emit_string_from_bytes(&mut self) -> Result<(), String> {
        self.sym("ferra_string_from_bytes");
        self.push1(X0)?; // src
        self.push1(X1)?; // len
        self.enc.add_imm(true, X0, X1, 8, false)?; // alloc len+8
        self.bl_code("ferra_alloc")?;
        self.pop1(X11)?; // len
        self.pop1(X1)?; // src
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, X11, X0, 0)?; // length prefix
        self.enc.add_imm(true, X12, X0, 8, false)?; // dst
        self.push1(X12)?;
        self.mov_reg(X0, X12);
        self.mov_reg(X2, X11); // count
        let tag = self.fresh_tag("string_from_bytes");
        self.emit_memcpy(X0, X1, X2, &tag)?;
        self.pop1(X0)?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_str_concat(a in x0, b in x1) -> x0`: a fresh
    /// `String` holding `a` followed by `b`. Neither input is
    /// freed (both are only borrowed).
    fn emit_str_concat(&mut self) -> Result<(), String> {
        self.sym("ferra_str_concat");
        self.enc.ldur(MemSize::X64, X10, X0, -8)?; // len_a
        self.enc.ldur(MemSize::X64, X11, X1, -8)?; // len_b
        self.enc.add_reg(true, X12, X10, X11, Shift::Lsl, 0)?; // total
        self.push1(X0)?; // a
        self.push1(X1)?; // b
        self.push1(X12)?; // total
        self.enc.add_imm(true, X0, X12, 8, false)?; // alloc total+8
        self.bl_code("ferra_alloc")?;
        self.pop1(X13)?; // total
        self.pop1(X1)?; // b
        self.pop1(X10)?; // a (base stays in x0)
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, X13, X0, 0)?; // length prefix
        self.push1(X0)?; // save base
        self.push1(X1)?; // save b
        self.enc.add_imm(true, X12, X0, 8, false)?; // dst
        self.enc.ldur(MemSize::X64, X11, X10, -8)?; // len_a
        self.enc.ldur(MemSize::X64, X13, X1, -8)?; // len_b
        self.push1(X13)?; // save len_b (memcpy clobbers x10-x13)
        self.enc.add_reg(true, X14, X12, X11, Shift::Lsl, 0)?; // dst for b
        self.mov_reg(X0, X12);
        self.mov_reg(X1, X10); // src = a
        self.mov_reg(X2, X11); // count = len_a
        let tag_a = self.fresh_tag("str_concat_a");
        self.emit_memcpy(X0, X1, X2, &tag_a)?;
        self.pop1(X2)?; // len_b
        self.pop1(X1)?; // b
        self.mov_reg(X0, X14);
        // x1 is b (restored above).
        let tag_b = self.fresh_tag("str_concat_b");
        self.emit_memcpy(X0, X1, X2, &tag_b)?;
        self.pop1(X0)?; // base
        self.enc.ret();
        Ok(())
    }

    /// `ferra_str_slice(s in x0, start in x1, end in x2) -> x0`:
    /// a fresh `String` holding `s[start..end]`. The caller
    /// guarantees `start <= end <= len(s)`.
    fn emit_str_slice(&mut self) -> Result<(), String> {
        self.sym("ferra_str_slice");
        self.enc.sub_reg(true, X10, X2, X1, Shift::Lsl, 0)?; // n = end - start
        self.push1(X0)?; // s
        self.push1(X1)?; // start
        self.push1(X10)?; // n
        self.enc.add_imm(true, X0, X10, 8, false)?; // alloc n+8
        self.bl_code("ferra_alloc")?;
        self.pop1(X11)?; // n
        self.pop1(X1)?; // start
        self.pop1(X10)?; // s (base stays in x0)
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, X11, X0, 0)?; // length prefix
        self.push1(X0)?; // save base
        self.enc.add_imm(true, X12, X0, 8, false)?; // dst
        self.enc.add_reg(true, X10, X10, X1, Shift::Lsl, 0)?; // src = s + start
        self.mov_reg(X0, X12);
        self.mov_reg(X1, X10);
        self.mov_reg(X2, X11); // count = n
        let tag = self.fresh_tag("str_slice");
        self.emit_memcpy(X0, X1, X2, &tag)?;
        self.pop1(X0)?; // base
        self.enc.ret();
        Ok(())
    }


    /// v4.10 stdlib batch (docs/design/V4.10.md), mirroring
    /// `elf.rs` emit_stdlib_batch. String capacity is derived
    /// from the allocator block size at `[data - 16]`.
    fn emit_stdlib_batch(&mut self) -> Result<(), String> {
        // ferra_str_capacity(s in x0) -> x0
        self.sym("ferra_str_capacity");
        self.enc.ldur(MemSize::X64, X0, X0, -16)?;
        self.enc.sub_imm(true, X0, X0, 16, false)?;
        self.enc.ret();
        // ferra_string_with_capacity(n in x0) -> x0
        self.sym("ferra_string_with_capacity");
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_code(Cond::Lt, "ferra_panic_index")?;
        self.enc.add_imm(true, X0, X0, 8, false)?;
        self.bl_code("ferra_alloc")?;
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, XZR, X0, 0)?;
        self.enc.add_imm(true, X0, X0, 8, false)?;
        self.enc.ret();
        // ferra_str_reserve(s in x0, additional in x1) -> x0
        self.sym("ferra_str_reserve");
        self.enc.cmp_imm(true, X1, 0, false)?;
        self.bcond_code(Cond::Lt, "ferra_panic_index")?;
        self.enc.ldur(MemSize::X64, X10, X0, -8)?; // len
        self.enc.add_reg(true, X11, X10, X1, Shift::Lsl, 0)?; // need
        self.enc.ldur(MemSize::X64, X12, X0, -16)?;
        self.enc.sub_imm(true, X12, X12, 16, false)?; // cap
        self.enc.cmp_reg(true, X11, X12, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Ls, "sres_done")?; // need <= cap
        self.enc.add_reg(true, X13, X10, X10, Shift::Lsl, 0)?; // 2*len
        self.enc.cmp_reg(true, X13, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hs, "sres_got")?;
        self.mov_reg(X13, X11);
        self.local("sres_got");
        self.enc.cmp_imm(true, X13, 16, false)?;
        self.bcond_local(Cond::Hs, "sres_got2")?;
        self.mov_imm(X13, 16);
        self.local("sres_got2");
        self.push1(X0)?; // s
        self.push1(X10)?; // len
        self.enc.add_imm(true, X0, X13, 8, false)?;
        self.bl_code("ferra_alloc")?;
        self.pop1(X10)?; // len
        self.pop1(X9)?; // s
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, X10, X0, 0)?; // len prefix
        self.enc.add_imm(true, X14, X0, 8, false)?; // new data
        self.push1(X14)?;
        self.push1(X9)?;
        self.mov_reg(X0, X14);
        self.mov_reg(X1, X9);
        self.mov_reg(X2, X10);
        let tag = self.fresh_tag("str_reserve");
        self.emit_memcpy(X0, X1, X2, &tag)?;
        self.pop1(X0)?; // old s
        self.bl_code("ferra_drop_string")?;
        self.pop1(X0)?; // new data
        self.enc.ret();
        self.local("sres_done");
        self.enc.ret();
        // ferra_str_append(s in x0, x in x1) -> x0
        self.sym("ferra_str_append");
        self.enc.ldur(MemSize::X64, X10, X0, -8)?; // len
        self.enc.ldur(MemSize::X64, X11, X1, -8)?; // addlen
        self.enc.add_reg(true, X12, X10, X11, Shift::Lsl, 0)?; // need
        self.enc.ldur(MemSize::X64, X13, X0, -16)?;
        self.enc.sub_imm(true, X13, X13, 16, false)?; // cap
        self.enc.cmp_reg(true, X12, X13, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Ls, "sapp_inplace")?;
        self.push1(X1)?; // x
        self.mov_reg(X1, X11); // additional
        self.bl_code("ferra_str_reserve")?;
        self.pop1(X1)?; // x
        self.local("sapp_inplace");
        self.enc.ldur(MemSize::X64, X10, X0, -8)?; // len
        self.enc.ldur(MemSize::X64, X11, X1, -8)?; // addlen
        self.enc.add_reg(true, X14, X0, X10, Shift::Lsl, 0)?; // dst
        self.enc.add_reg(true, X15, X10, X11, Shift::Lsl, 0)?;
        self.enc.stur(MemSize::X64, X15, X0, -8)?; // new len
        self.push1(X0)?; // s
        self.mov_reg(X2, X11);
        self.mov_reg(X0, X14);
        let tag = self.fresh_tag("str_append");
        self.emit_memcpy(X0, X1, X2, &tag)?;
        self.pop1(X0)?;
        self.enc.ret();
        // ferra_str_append_byte(s in x0, b in x1) -> x0
        self.sym("ferra_str_append_byte");
        self.enc.ldur(MemSize::X64, X10, X0, -8)?;
        self.enc.add_imm(true, X12, X10, 1, false)?;
        self.enc.ldur(MemSize::X64, X13, X0, -16)?;
        self.enc.sub_imm(true, X13, X13, 16, false)?;
        self.enc.cmp_reg(true, X12, X13, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Ls, "sab_inplace")?;
        self.push1(X1)?;
        self.mov_imm(X1, 1);
        self.bl_code("ferra_str_reserve")?;
        self.pop1(X1)?;
        self.local("sab_inplace");
        self.enc.ldur(MemSize::X64, X10, X0, -8)?;
        self.enc.add_reg(true, X11, X0, X10, Shift::Lsl, 0)?;
        self.enc.strb(X1, X11, 0)?;
        self.enc.add_imm(true, X10, X10, 1, false)?;
        self.enc.stur(MemSize::X64, X10, X0, -8)?;
        self.enc.ret();
        // ferra_str_slice_checked(s, a, b)
        self.sym("ferra_str_slice_checked");
        self.enc.ldur(MemSize::X64, X10, X0, -8)?;
        self.enc.cmp_reg(true, X2, X10, Shift::Lsl, 0)?;
        self.bcond_code(Cond::Hi, "ferra_panic_index")?;
        self.enc.cmp_reg(true, X1, X2, Shift::Lsl, 0)?;
        self.bcond_code(Cond::Hi, "ferra_panic_index")?;
        self.b_code("ferra_str_slice")?;
        // ferra_vec_pop(vec in x0) -> x0 Option box
        self.sym("ferra_vec_pop");
        self.enc.ldr_uoff(MemSize::X64, X10, X0, 0)?;
        self.cbz_local(X10, "vpop_none")?;
        self.enc.sub_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X0, 0)?;
        self.enc.add_imm(true, X11, X0, 16, false)?;
        self.enc.lsl_imm(true, X12, X10, 3)?;
        self.enc.add_reg(true, X11, X11, X12, Shift::Lsl, 0)?;
        self.enc.ldr_uoff(MemSize::X64, X1, X11, 0)?;
        self.mov_imm(X0, 1);
        self.b_code("ferra_enum_new")?;
        self.local("vpop_none");
        self.mov_imm(X0, 0);
        self.mov_imm(X1, 0);
        self.b_code("ferra_enum_new")?;
        // ferra_vec_insert(vec, idx, elem) -> x0 vec
        self.sym("ferra_vec_insert");
        self.enc.ldr_uoff(MemSize::X64, X10, X0, 0)?; // len
        self.enc.cmp_reg(true, X1, X10, Shift::Lsl, 0)?;
        self.bcond_code(Cond::Hi, "ferra_panic_index")?;
        self.enc.ldr_uoff(MemSize::X64, X11, X0, 8)?; // cap
        self.enc.cmp_reg(true, X10, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Lo, "vins_shift")?;
        self.cbnz_local(X11, "vins_double")?;
        self.mov_imm(X11, 4);
        self.b_local("vins_gotcap")?;
        self.local("vins_double");
        self.enc.add_reg(true, X11, X11, X11, Shift::Lsl, 0)?;
        self.local("vins_gotcap");
        self.push1(X1)?;
        self.push1(X2)?;
        self.push1(X11)?;
        self.enc.lsl_imm(true, X10, X11, 3)?;
        self.enc.add_imm(true, X1, X10, 16, false)?;
        self.bl_code("ferra_realloc")?;
        self.pop1(X11)?;
        self.pop1(X2)?;
        self.pop1(X1)?;
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, X11, X0, 8)?;
        self.local("vins_shift");
        self.enc.ldr_uoff(MemSize::X64, X10, X0, 0)?; // i = len
        self.local("vins_loop");
        self.enc.cmp_reg(true, X10, X1, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Ls, "vins_done")?; // i <= idx
        self.enc.add_imm(true, X12, X0, 16, false)?;
        self.enc.lsl_imm(true, X13, X10, 3)?;
        self.enc.add_reg(true, X12, X12, X13, Shift::Lsl, 0)?;
        self.enc.ldur(MemSize::X64, X14, X12, -8)?;
        self.enc.str_uoff(MemSize::X64, X14, X12, 0)?;
        self.enc.sub_imm(true, X10, X10, 1, false)?;
        self.b_local("vins_loop")?;
        self.local("vins_done");
        self.enc.add_imm(true, X12, X0, 16, false)?;
        self.enc.lsl_imm(true, X13, X1, 3)?;
        self.enc.add_reg(true, X12, X12, X13, Shift::Lsl, 0)?;
        self.enc.str_uoff(MemSize::X64, X2, X12, 0)?;
        self.enc.ldr_uoff(MemSize::X64, X10, X0, 0)?;
        self.enc.add_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X0, 0)?;
        self.enc.ret();
        // ferra_vec_remove(vec, idx) -> x0 elem
        self.sym("ferra_vec_remove");
        self.enc.ldr_uoff(MemSize::X64, X10, X0, 0)?;
        self.enc.cmp_reg(true, X1, X10, Shift::Lsl, 0)?;
        self.bcond_code(Cond::Hs, "ferra_panic_index")?;
        self.enc.add_imm(true, X12, X0, 16, false)?;
        self.enc.lsl_imm(true, X13, X1, 3)?;
        self.enc.add_reg(true, X12, X12, X13, Shift::Lsl, 0)?;
        self.enc.ldr_uoff(MemSize::X64, X14, X12, 0)?; // elem
        self.mov_reg(X11, X1); // i
        self.local("vrem_loop");
        self.enc.add_imm(true, X13, X11, 1, false)?;
        self.enc.cmp_reg(true, X13, X10, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hs, "vrem_done")?;
        self.enc.add_imm(true, X12, X0, 24, false)?;
        self.enc.lsl_imm(true, X13, X11, 3)?;
        self.enc.add_reg(true, X12, X12, X13, Shift::Lsl, 0)?;
        self.enc.ldr_uoff(MemSize::X64, X15, X12, 0)?;
        self.enc.sub_imm(true, X12, X12, 8, false)?;
        self.enc.str_uoff(MemSize::X64, X15, X12, 0)?;
        self.enc.add_imm(true, X11, X11, 1, false)?;
        self.b_local("vrem_loop")?;
        self.local("vrem_done");
        self.enc.sub_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X0, 0)?;
        self.mov_reg(X0, X14);
        self.enc.ret();
        // ferra_vec_swap_remove(vec, idx) -> x0 elem
        self.sym("ferra_vec_swap_remove");
        self.enc.ldr_uoff(MemSize::X64, X10, X0, 0)?;
        self.enc.cmp_reg(true, X1, X10, Shift::Lsl, 0)?;
        self.bcond_code(Cond::Hs, "ferra_panic_index")?;
        self.enc.add_imm(true, X12, X0, 16, false)?;
        self.enc.lsl_imm(true, X13, X1, 3)?;
        self.enc.add_reg(true, X12, X12, X13, Shift::Lsl, 0)?;
        self.enc.ldr_uoff(MemSize::X64, X14, X12, 0)?; // elem
        self.enc.sub_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X0, 0)?;
        self.enc.add_imm(true, X11, X0, 16, false)?;
        self.enc.lsl_imm(true, X13, X10, 3)?;
        self.enc.add_reg(true, X11, X11, X13, Shift::Lsl, 0)?;
        self.enc.ldr_uoff(MemSize::X64, X15, X11, 0)?; // last
        self.enc.str_uoff(MemSize::X64, X15, X12, 0)?;
        self.mov_reg(X0, X14);
        self.enc.ret();
        // ferra_vec_truncate(vec, n, drop_kind)
        self.sym("ferra_vec_truncate");
        self.enc.cmp_imm(true, X1, 0, false)?;
        self.bcond_code(Cond::Lt, "ferra_panic_index")?;
        self.enc.ldr_uoff(MemSize::X64, X10, X0, 0)?;
        self.enc.cmp_reg(true, X1, X10, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hs, "vtr_done")?;
        self.cbz_local(X2, "vtr_setlen")?;
        self.mov_reg(X11, X1); // i
        self.local("vtr_loop");
        self.enc.cmp_reg(true, X11, X10, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hs, "vtr_setlen")?;
        self.enc.add_imm(true, X12, X0, 16, false)?;
        self.enc.lsl_imm(true, X13, X11, 3)?;
        self.enc.add_reg(true, X12, X12, X13, Shift::Lsl, 0)?;
        self.enc.ldr_uoff(MemSize::X64, X14, X12, 0)?;
        self.push1(X0)?;
        self.push1(X1)?;
        self.push1(X10)?;
        self.push1(X11)?;
        self.mov_reg(X0, X14);
        self.bl_code("ferra_drop_string")?;
        self.pop1(X11)?;
        self.pop1(X10)?;
        self.pop1(X1)?;
        self.pop1(X0)?;
        self.enc.add_imm(true, X11, X11, 1, false)?;
        self.b_local("vtr_loop")?;
        self.local("vtr_setlen");
        self.enc.str_uoff(MemSize::X64, X1, X0, 0)?;
        self.local("vtr_done");
        self.enc.ret();
        // ferra_vec_reserve(vec, additional) -> x0 vec
        self.sym("ferra_vec_reserve");
        self.enc.cmp_imm(true, X1, 0, false)?;
        self.bcond_code(Cond::Lt, "ferra_panic_index")?;
        self.enc.ldr_uoff(MemSize::X64, X10, X0, 0)?;
        self.enc.add_reg(true, X11, X10, X1, Shift::Lsl, 0)?; // need
        self.enc.ldr_uoff(MemSize::X64, X12, X0, 8)?; // cap
        self.enc.cmp_reg(true, X11, X12, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Ls, "vres_done")?;
        self.enc.add_reg(true, X13, X12, X12, Shift::Lsl, 0)?;
        self.enc.cmp_reg(true, X13, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hs, "vres_got")?;
        self.mov_reg(X13, X11);
        self.local("vres_got");
        self.enc.cmp_imm(true, X13, 4, false)?;
        self.bcond_local(Cond::Hs, "vres_got2")?;
        self.mov_imm(X13, 4);
        self.local("vres_got2");
        self.push1(X13)?;
        self.enc.lsl_imm(true, X10, X13, 3)?;
        self.enc.add_imm(true, X1, X10, 16, false)?;
        self.bl_code("ferra_realloc")?;
        self.pop1(X13)?;
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, X13, X0, 8)?;
        self.enc.ret();
        self.local("vres_done");
        self.enc.ret();
        Ok(())
    }

    /// `ferra_string_from_char(c in x0) -> x0`: a one-byte
    /// `String` holding the low byte of `c`.
    fn emit_string_from_char(&mut self) -> Result<(), String> {
        self.sym("ferra_string_from_char");
        self.sub_sp(16)?; // 1-byte buffer (16 for alignment)
        self.enc.strb(X0, SP, 0)?;
        self.mov_from_sp(X0)?;
        self.mov_imm(X1, 1);
        self.bl_code("ferra_string_from_bytes")?;
        self.add_sp(16)?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_int_to_string(value in x0) -> x0`: the signed
    /// decimal rendering of the value as a fresh `String` (same
    /// digits as `ferra_write_i64`, including INT64_MIN). The
    /// digit buffer is `sub #48` (not 40 — 40 would misalign SP).
    fn emit_int_to_string(&mut self) -> Result<(), String> {
        self.sym("ferra_int_to_string");
        self.sub_sp(48)?;
        self.enc.add_imm(true, X11, SP, 32, false)?; // end
        self.mov_reg(X12, X0); // original, for the sign
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Ge, "its_mag")?;
        self.enc.neg(true, X0, X0); // unsigned magnitude
        self.local("its_mag");
        self.mov_imm(X2, 10);
        self.local("its_loop");
        self.enc.udiv(true, X13, X0, X2);
        self.enc.msub(true, X14, X13, X2, X0); // rem = x0 - quot*10
        self.enc.add_imm(true, X14, X14, 48, false)?; // '0' + digit
        self.enc.sub_imm(true, X11, X11, 1, false)?;
        self.enc.strb(X14, X11, 0)?;
        self.mov_reg(X0, X13); // quot
        self.cbnz_local(X0, "its_loop")?;
        self.enc.cmp_imm(true, X12, 0, false)?;
        self.bcond_local(Cond::Ge, "its_write")?;
        self.enc.sub_imm(true, X11, X11, 1, false)?;
        self.mov_imm(X14, 45); // '-'
        self.enc.strb(X14, X11, 0)?;
        self.local("its_write");
        self.mov_reg(X0, X11); // ptr
        self.enc.add_imm(true, X1, SP, 32, false)?; // end
        self.enc.sub_reg(true, X1, X1, X11, Shift::Lsl, 0)?; // len
        self.bl_code("ferra_string_from_bytes")?;
        self.add_sp(48)?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_bool_to_string(value in x0) -> x0`: `"true"` /
    /// `"false"` as a fresh `String` (tail-jumps to
    /// `ferra_string_from_bytes`).
    fn emit_bool_to_string(&mut self) -> Result<(), String> {
        self.sym("ferra_bool_to_string");
        self.cbz_local(X0, "bts_false")?;
        self.lea_data(X0, ".Lferra_true")?;
        self.mov_imm(X1, 4);
        self.b_code("ferra_string_from_bytes")?;
        self.local("bts_false");
        self.lea_data(X0, ".Lferra_false")?;
        self.mov_imm(X1, 5);
        self.b_code("ferra_string_from_bytes")?;
        Ok(())
    }

    /// Shared naive scan for `ferra_str_contains` /
    /// `ferra_str_find` (s in x0, needle in x1). `find` is true
    /// for `find` (returns the index or -1); false for `contains`
    /// (returns 1/0). An empty needle is contained everywhere
    /// (contains: 1, find: 0). The scan limit lives in x19.
    fn emit_str_search(&mut self, find: bool) -> Result<(), String> {
        let (name, outer, inner, next, done_t, done_f): (&str, &str, &str, &str, &str, &str) =
            if find {
                (
                    "ferra_str_find",
                    "sf_outer",
                    "sf_inner",
                    "sf_next",
                    "sf_found",
                    "sf_neg",
                )
            } else {
                (
                    "ferra_str_contains",
                    "sc_outer",
                    "sc_inner",
                    "sc_next",
                    "sc_true",
                    "sc_false",
                )
            };
        self.sym(name);
        self.push1(X19)?; // limit register
        self.enc.ldur(MemSize::X64, X10, X0, -8)?; // s_len
        self.enc.ldur(MemSize::X64, X11, X1, -8)?; // n_len
        self.cbz_local(X11, if find { "sf_zero" } else { done_t })?;
        self.enc.cmp_reg(true, X11, X10, Shift::Lsl, 0)?; // n_len vs s_len
        self.bcond_local(Cond::Hi, done_f)?; // needle longer than s
        self.mov_reg(X19, X10);
        self.enc.sub_reg(true, X19, X19, X11, Shift::Lsl, 0)?; // limit
        self.zero_reg(X12); // i = 0
        self.local(outer);
        self.enc.cmp_reg(true, X12, X19, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hi, done_f)?; // i > limit
        self.zero_reg(X13); // j = 0
        self.local(inner);
        self.enc.cmp_reg(true, X13, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Eq, done_t)?; // j == n_len: found
        self.enc.add_reg(true, X14, X12, X13, Shift::Lsl, 0)?; // i + j
        self.enc.add_reg(true, X14, X0, X14, Shift::Lsl, 0)?;
        self.enc.ldrb(X15, X14, 0)?; // s byte
        self.enc.add_reg(true, X14, X1, X13, Shift::Lsl, 0)?;
        self.enc.ldrb(X14, X14, 0)?; // needle byte
        self.enc.cmp_reg(true, X15, X14, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Ne, next)?;
        self.enc.add_imm(true, X13, X13, 1, false)?;
        self.b_local(inner)?;
        self.local(next);
        self.enc.add_imm(true, X12, X12, 1, false)?; // i += 1
        self.b_local(outer)?;
        self.local(done_t);
        if find {
            self.mov_reg(X0, X12); // index
        } else {
            self.mov_imm(X0, 1);
        }
        self.pop1(X19)?;
        self.enc.ret();
        if find {
            self.local("sf_zero");
            self.zero_reg(X0);
            self.pop1(X19)?;
            self.enc.ret();
        }
        self.local(done_f);
        if find {
            self.mov_imm(X0, u64::MAX); // -1
        } else {
            self.zero_reg(X0);
        }
        self.pop1(X19)?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_str_contains(s in x0, needle in x1) -> x0`: 1 if
    /// `needle` occurs in `s`, else 0.
    fn emit_str_contains(&mut self) -> Result<(), String> {
        self.emit_str_search(false)
    }

    /// `ferra_str_find(s in x0, needle in x1) -> x0`: the byte
    /// index of the first occurrence of `needle` in `s`, or -1.
    fn emit_str_find(&mut self) -> Result<(), String> {
        self.emit_str_search(true)
    }

    /// `ferra_path_to_cstr(path in x0) -> x0`: an internal
    /// helper — an allocated NUL-terminated copy of a `&str` /
    /// `String`, which the caller frees with `ferra_free`.
    fn emit_path_to_cstr(&mut self) -> Result<(), String> {
        self.sym("ferra_path_to_cstr");
        self.enc.ldur(MemSize::X64, X10, X0, -8)?; // len
        self.push1(X0)?; // path
        self.push1(X10)?; // len
        self.enc.add_imm(true, X0, X10, 1, false)?; // alloc len+1
        self.bl_code("ferra_alloc")?;
        self.pop1(X11)?; // len
        self.pop1(X1)?; // src
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.mov_reg(X12, X0); // dst = base
        self.push1(X12)?; // save base
        self.mov_reg(X0, X12);
        self.mov_reg(X2, X11); // count
        let tag = self.fresh_tag("path_to_cstr");
        self.emit_memcpy(X0, X1, X2, &tag)?;
        // The memcpy leaves the dst cursor (x12) at base + len.
        self.enc.strb(XZR, X12, 0)?; // NUL terminator
        self.pop1(X0)?; // base
        self.enc.ret();
        Ok(())
    }

    /// `ferra_write_to_string(path in x0, content in x1) -> x0`:
    /// create or truncate the file and write the whole content
    /// (looping over partial writes). Frame slots: 0 fd, 1
    /// pathbuf, 2 content, 3 len, 4 written. Returns a
    /// `Result<(), String>` box.
    fn emit_write_to_string(&mut self, append: bool) -> Result<(), String> {
        // v4.6: `append` emits `ferra_append_to_string`
        // (O_APPEND 0x209 instead of O_TRUNC 0x601).
        let (l_loop, l_done, l_open, l_write) = if append {
            ("ats_loop", "ats_done", "ats_open_err", "ats_write_err")
        } else {
            ("wts_loop", "wts_done", "wts_open_err", "wts_write_err")
        };
        self.sym(if append {
            "ferra_append_to_string"
        } else {
            "ferra_write_to_string"
        });
        self.frame_prologue(48)?;
        self.fstore(X1, 2)?; // content
        self.enc.ldur(MemSize::X64, X10, X1, -8)?; // len
        self.fstore(X10, 3)?;
        self.bl_code("ferra_path_to_cstr")?;
        self.fstore(X0, 1)?; // pathbuf
        self.fload(X0, 1)?;
        self.mov_imm(X1, if append { 0x209 } else { 0x601 });
        self.mov_imm(X2, 420); // mode 0644
        self.call_open()?;
        self.enc.cmn_imm(true, X0, 1, false)?; // -1?
        self.bcond_local(Cond::Eq, l_open)?;
        self.fstore(X0, 0)?; // fd
        self.fstore(XZR, 4)?; // written = 0
        self.local(l_loop);
        self.fload(X10, 4)?;
        self.fload(X11, 3)?;
        self.enc.cmp_reg(true, X10, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hs, l_done)?; // written >= len
        self.fload(X0, 0)?; // fd
        self.fload(X1, 2)?; // content
        self.enc.add_reg(true, X1, X1, X10, Shift::Lsl, 0)?; // content + written
        self.fload(X2, 3)?;
        self.enc.sub_reg(true, X2, X2, X10, Shift::Lsl, 0)?; // len - written
        self.bl_import("write")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Le, l_write)?;
        self.fload(X10, 4)?;
        self.enc.add_reg(true, X10, X10, X0, Shift::Lsl, 0)?; // written += n
        self.fstore(X10, 4)?;
        self.b_local(l_loop)?;
        self.local(l_done);
        self.fload(X0, 0)?;
        self.bl_import_sxtw("close")?;
        self.fload(X0, 1)?;
        self.bl_code("ferra_free")?;
        self.zero_reg(X0); // tag 0 = Ok
        self.zero_reg(X1); // payload unused
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(48)?;
        self.local(l_open);
        self.fload(X0, 1)?;
        self.bl_code("ferra_free")?;
        self.lea_data(X0, ".Lferra_open_err")?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0); // Err payload
        self.mov_imm(X0, 1); // tag 1 = Err
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(48)?;
        self.local(l_write);
        self.fload(X0, 0)?;
        self.bl_import_sxtw("close")?;
        self.fload(X0, 1)?;
        self.bl_code("ferra_free")?;
        self.lea_data(X0, ".Lferra_write_err")?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0);
        self.mov_imm(X0, 1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(48)?;
        Ok(())
    }

    /// `ferra_write_bytes(path in x0, data in x1, len in x2) ->
    /// x0`: like `ferra_write_to_string`, but `data` points at
    /// `len` 8-byte slots and the low byte of each slot is
    /// written, one byte per `_write`. Frame slots: 0 fd, 1
    /// pathbuf, 2 data, 3 len, 4 i.
    fn emit_write_bytes(&mut self, append: bool) -> Result<(), String> {
        let (l_loop, l_done, l_open, l_write) = if append {
            ("ab_loop", "ab_done", "ab_open_err", "ab_write_err")
        } else {
            ("wb_loop", "wb_done", "wb_open_err", "wb_write_err")
        };
        self.sym(if append {
            "ferra_append_bytes"
        } else {
            "ferra_write_bytes"
        });
        self.frame_prologue(48)?;
        self.fstore(X1, 2)?; // data
        self.fstore(X2, 3)?; // len
        self.bl_code("ferra_path_to_cstr")?;
        self.fstore(X0, 1)?; // pathbuf
        self.fload(X0, 1)?;
        self.mov_imm(X1, if append { 0x209 } else { 0x601 });
        self.mov_imm(X2, 420);
        self.call_open()?;
        self.enc.cmn_imm(true, X0, 1, false)?;
        self.bcond_local(Cond::Eq, l_open)?;
        self.fstore(X0, 0)?; // fd
        self.fstore(XZR, 4)?; // i = 0
        self.local(l_loop);
        self.fload(X10, 4)?;
        self.fload(X11, 3)?;
        self.enc.cmp_reg(true, X10, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hs, l_done)?; // i >= len
        self.fload(X0, 0)?; // fd
        self.fload(X1, 2)?; // data
        self.enc.lsl_imm(true, X10, X10, 3)?; // i * 8
        self.enc.add_reg(true, X1, X1, X10, Shift::Lsl, 0)?; // data + i*8
        self.mov_imm(X2, 1); // count = 1
        self.bl_import("write")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Le, l_write)?;
        self.fload(X10, 4)?;
        self.enc.add_imm(true, X10, X10, 1, false)?; // i += 1
        self.fstore(X10, 4)?;
        self.b_local(l_loop)?;
        self.local(l_done);
        self.fload(X0, 0)?;
        self.bl_import_sxtw("close")?;
        self.fload(X0, 1)?;
        self.bl_code("ferra_free")?;
        self.zero_reg(X0);
        self.zero_reg(X1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(48)?;
        self.local(l_open);
        self.fload(X0, 1)?;
        self.bl_code("ferra_free")?;
        self.lea_data(X0, ".Lferra_open_err")?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0);
        self.mov_imm(X0, 1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(48)?;
        self.local(l_write);
        self.fload(X0, 0)?;
        self.bl_import_sxtw("close")?;
        self.fload(X0, 1)?;
        self.bl_code("ferra_free")?;
        self.lea_data(X0, ".Lferra_write_err")?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0);
        self.mov_imm(X0, 1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(48)?;
        Ok(())
    }

    /// `ferra_set_executable(path in x0) -> x0`: `_chmod` the
    /// file to 0o755. Frame slots: 0 pathbuf, 1 chmod result.
    fn emit_set_executable(&mut self) -> Result<(), String> {
        self.sym("ferra_set_executable");
        self.frame_prologue(16)?;
        self.bl_code("ferra_path_to_cstr")?;
        self.fstore(X0, 0)?; // pathbuf
        self.fload(X0, 0)?;
        self.mov_imm(X1, 493); // mode 0o755
        self.bl_import_sxtw("chmod")?;
        self.fstore(X0, 1)?; // result
        self.fload(X0, 0)?;
        self.bl_code("ferra_free")?;
        self.fload(X0, 1)?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Lt, "fse_err")?;
        self.zero_reg(X0);
        self.zero_reg(X1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(16)?;
        self.local("fse_err");
        self.lea_data(X0, ".Lferra_chmod_err")?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0);
        self.mov_imm(X0, 1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(16)?;
        Ok(())
    }

    /// `ferra_args() -> x0`: build a `Vec<String>` from the
    /// argc/argv saved by `ferra_macos_entry_arm64`. The loop state
    /// lives in callee-saved registers (vec in x19, argc in x20,
    /// argv in x21, counter in x22).
    fn emit_args(&mut self) -> Result<(), String> {
        self.sym("ferra_args");
        self.push2(X19, X20)?;
        self.push2(X21, X22)?;
        self.bl_code("ferra_vec_new")?;
        self.mov_reg(X19, X0); // vec
        self.load_quad(X20, "ferra_argc")?;
        self.load_quad(X21, "ferra_argv")?;
        self.zero_reg(X22); // i = 0
        self.local("fa_loop");
        self.enc.cmp_reg(true, X22, X20, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hs, "fa_done")?;
        self.enc.lsl_imm(true, X10, X22, 3)?; // i * 8
        self.enc.add_reg(true, X10, X21, X10, Shift::Lsl, 0)?; // argv + i*8
        self.enc.ldr_uoff(MemSize::X64, X0, X10, 0)?; // argv[i]
        self.bl_code("ferra_string_from_cstr")?;
        self.mov_reg(X1, X0); // elem = String
        self.mov_reg(X0, X19); // vec
        self.bl_code("ferra_vec_push")?;
        self.mov_reg(X19, X0); // vec (may have moved)
        self.enc.add_imm(true, X22, X22, 1, false)?;
        self.b_local("fa_loop")?;
        self.local("fa_done");
        self.mov_reg(X0, X19);
        self.pop2(X21, X22)?;
        self.pop2(X19, X20)?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_read_to_string(path in x0) -> x0`: read a whole
    /// file into a `Result<String, String>` box — `Ok` (tag 0)
    /// with the contents, `Err` (tag 1) with "cannot open file" /
    /// "cannot read file". Frame slots: 0 fd, 1 buf, 2 cap, 3 len,
    /// 4 path_len, 5 pathbuf, 6 path. The file buffer has an
    /// 8-byte length-prefix room at its front and grows by
    /// doubling from a 4096-byte capacity.
    fn emit_read_to_string(&mut self) -> Result<(), String> {
        self.sym("ferra_read_to_string");
        self.frame_prologue(64)?;
        self.fstore(X0, 6)?; // path
        self.enc.ldur(MemSize::X64, X10, X0, -8)?; // path len
        self.fstore(X10, 4)?;
        self.enc.add_imm(true, X0, X10, 1, false)?; // alloc len+1
        self.bl_code("ferra_alloc")?;
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.fstore(X0, 5)?; // pathbuf
        self.fload(X1, 6)?; // src = path
        self.fload(X2, 4)?; // count = path_len
        let tag = self.fresh_tag("read_to_string_path");
        self.emit_memcpy(X0, X1, X2, &tag)?;
        self.enc.add_reg(true, X10, X0, X2, Shift::Lsl, 0)?; // pathbuf + len
        self.enc.strb(XZR, X10, 0)?; // NUL
        self.fload(X0, 5)?; // pathbuf
        self.mov_imm(X1, 0); // O_RDONLY
        self.mov_imm(X2, 0); // mode (ignored for O_RDONLY)
        self.call_open()?;
        self.enc.cmn_imm(true, X0, 1, false)?;
        self.bcond_local(Cond::Eq, "frs_open_err")?;
        self.fstore(X0, 0)?; // fd
        self.mov_imm(X0, 4104); // alloc(4096 + 8)
        self.bl_code("ferra_alloc")?;
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.fstore(X0, 1)?; // buf
        self.mov_imm(X10, 4096);
        self.fstore(X10, 2)?; // cap
        self.fstore(XZR, 3)?; // len = 0
        self.local("frs_loop");
        self.fload(X10, 3)?;
        self.fload(X11, 2)?;
        self.enc.cmp_reg(true, X10, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Ne, "frs_read")?;
        // Grow: cap *= 2, realloc(buf, cap+8).
        self.fload(X0, 1)?; // buf
        self.fload(X10, 2)?; // cap
        self.enc.add_reg(true, X10, X10, X10, Shift::Lsl, 0)?; // cap *= 2
        self.fstore(X10, 2)?;
        self.enc.add_imm(true, X1, X10, 8, false)?; // size
        self.bl_code("ferra_realloc")?;
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.fstore(X0, 1)?; // buf
        self.local("frs_read");
        self.fload(X0, 0)?; // fd
        self.fload(X1, 1)?; // buf
        self.enc.add_imm(true, X1, X1, 8, false)?;
        self.fload(X10, 3)?; // len
        self.enc.add_reg(true, X1, X1, X10, Shift::Lsl, 0)?; // buf+8+len
        self.fload(X2, 2)?; // cap
        self.enc.sub_reg(true, X2, X2, X10, Shift::Lsl, 0)?; // cap - len
        self.bl_import("read")?;
        self.cbz_local(X0, "frs_done")?; // EOF
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Lt, "frs_read_err")?;
        self.fload(X10, 3)?;
        self.enc.add_reg(true, X10, X10, X0, Shift::Lsl, 0)?; // len += n
        self.fstore(X10, 3)?;
        self.b_local("frs_loop")?;
        self.local("frs_done");
        self.fload(X0, 0)?;
        self.bl_import_sxtw("close")?;
        self.fload(X0, 5)?;
        self.bl_code("ferra_free")?;
        self.fload(X0, 1)?; // buf
        self.fload(X10, 3)?; // len
        self.enc.str_uoff(MemSize::X64, X10, X0, 0)?; // [buf] = len
        self.enc.add_imm(true, X1, X0, 8, false)?; // payload
        self.zero_reg(X0); // tag 0 = Ok
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(64)?;
        self.local("frs_open_err");
        self.fload(X0, 5)?;
        self.bl_code("ferra_free")?;
        self.lea_data(X0, ".Lferra_open_err")?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0);
        self.mov_imm(X0, 1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(64)?;
        self.local("frs_read_err");
        self.fload(X0, 0)?;
        self.bl_import_sxtw("close")?;
        self.fload(X0, 1)?;
        self.bl_code("ferra_free")?;
        self.fload(X0, 5)?;
        self.bl_code("ferra_free")?;
        self.lea_data(X0, ".Lferra_read_err")?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0);
        self.mov_imm(X0, 1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(64)?;
        Ok(())
    }


    /// v4.11: `ferra_unix_now() -> x0` — `std::time::unix_now`:
    /// `_clock_gettime(CLOCK_REALTIME=0, &timespec)`, returning
    /// `tv_sec`, or 0 on failure (the x86-64 convention).
    /// Frame 32: timespec at x29-16 (sec slot 1, nsec slot 0).
    fn emit_unix_now(&mut self) -> Result<(), String> {
        self.sym("ferra_unix_now");
        self.frame_prologue(32)?;
        self.zero_reg(X0); // CLOCK_REALTIME
        self.enc.sub_imm(true, X1, X29, 16, false)?; // &timespec
        self.bl_import_sxtw("clock_gettime")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Ne, "un_zero")?;
        self.fload(X0, 1)?; // tv_sec
        self.frame_epilogue(32)?;
        self.local("un_zero");
        self.zero_reg(X0);
        self.frame_epilogue(32)?;
        Ok(())
    }

    /// v4.11: `ferra_clock_nanos(kind in x0) -> x0` — total
    /// nanoseconds from one `_clock_gettime` read: kind 0 =
    /// wall clock (`CLOCK_REALTIME` = 0), kind 1 = monotonic
    /// (Darwin `CLOCK_MONOTONIC` = 6). Returns
    /// `sec * 1000000000 + nsec`, or 0 on failure. Frame 32:
    /// timespec at x29-16 (sec slot 1, nsec slot 0).
    fn emit_clock_nanos(&mut self) -> Result<(), String> {
        self.sym("ferra_clock_nanos");
        self.frame_prologue(32)?;
        self.enc.cmp_imm(true, X0, 0, false)?; // kind
        self.bcond_local(Cond::Eq, "clk_have_clock")?; // kind 0: x0 = 0
        self.mov_imm(X0, 6); // Darwin CLOCK_MONOTONIC
        self.local("clk_have_clock");
        self.enc.sub_imm(true, X1, X29, 16, false)?; // &timespec
        self.bl_import_sxtw("clock_gettime")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Ne, "clk_zero")?;
        self.fload(X0, 1)?; // tv_sec
        self.mov_imm(X10, 1_000_000_000);
        self.enc.mul(true, X0, X0, X10);
        self.fload(X10, 0)?; // tv_nsec
        self.enc.add_reg(true, X0, X0, X10, Shift::Lsl, 0)?;
        self.frame_epilogue(32)?;
        self.local("clk_zero");
        self.zero_reg(X0);
        self.frame_epilogue(32)?;
        Ok(())
    }

    /// Helpers that return `Err` on macOS (the needed libSystem
    /// calls are not in the v1 import list — see
    /// docs/design/WINDOWS-MACOS.md §4.5.1).
    fn emit_err_only(&mut self, sym: &str, label: &str) -> Result<(), String> {
        self.sym(sym);
        self.lea_data(X0, label)?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0); // Err payload
        self.mov_imm(X0, 1); // tag 1 = Err
        self.bl_code("ferra_enum_new")?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_create_dir_all` — `Err` on macOS.
    fn emit_create_dir_all(&mut self) -> Result<(), String> {
        self.emit_err_only("ferra_create_dir_all", ".Lferra_mkdir_err")
    }

    /// `ferra_read_dir` — `Err` on macOS.
    fn emit_read_dir(&mut self) -> Result<(), String> {
        self.emit_err_only("ferra_read_dir", ".Lferra_readdir_err")
    }

    /// `ferra_current_dir` — `Err` on macOS.
    fn emit_current_dir(&mut self) -> Result<(), String> {
        self.emit_err_only("ferra_current_dir", ".Lferra_getcwd_err")
    }

    /// `ferra_remove_file` — `Err` on macOS.
    fn emit_remove_file(&mut self) -> Result<(), String> {
        self.emit_err_only("ferra_remove_file", ".Lferra_remove_err")
    }

    /// `ferra_remove_dir` — `Err` on macOS.
    fn emit_remove_dir(&mut self) -> Result<(), String> {
        self.emit_err_only("ferra_remove_dir", ".Lferra_rmdir_err")
    }

    /// v4.11: `ferra_read_stdin_line() -> x0`: read one line
    /// from stdin (fd 0), one byte per `_read`, returning a
    /// `Result<String, String>` box without the trailing
    /// `\n` (and without a trailing `\r`); a final partial
    /// line is `Ok`, EOF before any byte is `Err("eof")`, a
    /// read failure is `Err("cannot read stdin")`. Mirrors
    /// the x86-64 helper. Frame slots: 0 buf, 1 cap, 2 len.
    fn emit_read_stdin_line(&mut self) -> Result<(), String> {
        self.sym("ferra_read_stdin_line");
        self.frame_prologue(32)?;
        self.mov_imm(X0, 4104); // alloc(4096 + 8)
        self.bl_code("ferra_alloc")?;
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.fstore(X0, 0)?; // buf
        self.mov_imm(X10, 4096);
        self.fstore(X10, 1)?; // cap
        self.fstore(XZR, 2)?; // len = 0
        self.local("frsl_loop");
        self.fload(X10, 2)?; // len
        self.fload(X11, 1)?; // cap
        self.enc.cmp_reg(true, X10, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Ne, "frsl_read")?;
        // Grow: cap *= 2, realloc(buf, cap+8).
        self.fload(X0, 0)?; // buf
        self.fload(X10, 1)?; // cap
        self.enc.add_reg(true, X10, X10, X10, Shift::Lsl, 0)?;
        self.fstore(X10, 1)?;
        self.enc.add_imm(true, X1, X10, 8, false)?; // size
        self.bl_code("ferra_realloc")?;
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.fstore(X0, 0)?; // buf
        self.local("frsl_read");
        self.zero_reg(X0); // fd 0
        self.fload(X1, 0)?; // buf
        self.enc.add_imm(true, X1, X1, 8, false)?;
        self.fload(X10, 2)?; // len
        self.enc.add_reg(true, X1, X1, X10, Shift::Lsl, 0)?; // buf+8+len
        self.mov_imm(X2, 1); // one byte
        self.bl_import("read")?;
        self.cbz_local(X0, "frsl_eof")?; // 0 bytes: EOF
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Lt, "frsl_read_err")?;
        self.fload(X10, 2)?;
        self.enc.add_reg(true, X10, X10, X0, Shift::Lsl, 0)?; // len += 1
        self.fstore(X10, 2)?;
        // Byte just read: buf+8+len-1.
        self.fload(X1, 0)?;
        self.enc.add_imm(true, X1, X1, 7, false)?;
        self.enc.add_reg(true, X1, X1, X10, Shift::Lsl, 0)?;
        self.enc.ldrb(X0, X1, 0)?;
        self.enc.cmp_imm(true, X0, 10, false)?; // '\n'
        self.bcond_local(Cond::Eq, "frsl_done")?;
        self.b_local("frsl_loop")?;
        self.local("frsl_eof");
        self.fload(X10, 2)?; // len
        self.cbnz_local(X10, "frsl_ok")?; // partial line is Ok
        self.fload(X0, 0)?; // free(buf)
        self.bl_code("ferra_free")?;
        self.lea_data(X0, ".Lferra_stdin_eof")?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0); // Err payload
        self.mov_imm(X0, 1); // tag 1 = Err
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(32)?;
        self.local("frsl_done");
        // Drop the '\n', then a trailing '\r' if present.
        self.fload(X10, 2)?;
        self.enc.sub_imm(true, X10, X10, 1, false)?; // len -= 1
        self.fstore(X10, 2)?;
        self.cbz_local(X10, "frsl_ok")?;
        self.fload(X1, 0)?; // buf
        self.enc.add_imm(true, X1, X1, 7, false)?;
        self.enc.add_reg(true, X1, X1, X10, Shift::Lsl, 0)?; // buf+8+len-1
        self.enc.ldrb(X0, X1, 0)?;
        self.enc.cmp_imm(true, X0, 13, false)?; // '\r'
        self.bcond_local(Cond::Ne, "frsl_ok")?;
        self.fload(X10, 2)?;
        self.enc.sub_imm(true, X10, X10, 1, false)?; // len -= 1
        self.fstore(X10, 2)?;
        self.local("frsl_ok");
        self.fload(X0, 0)?; // buf
        self.fload(X10, 2)?; // len
        self.enc.str_uoff(MemSize::X64, X10, X0, 0)?; // [buf] = len
        self.enc.add_imm(true, X1, X0, 8, false)?; // payload
        self.zero_reg(X0); // tag 0 = Ok
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(32)?;
        self.local("frsl_read_err");
        self.fload(X0, 0)?; // free(buf)
        self.bl_code("ferra_free")?;
        self.lea_data(X0, ".Lferra_stdin_read_err")?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0);
        self.mov_imm(X0, 1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(32)?;
        Ok(())
    }

    /// v4.11: `ferra_read_stdin_bytes(n: i32 in x0) -> x0`:
    /// read exactly `n` bytes from stdin, looping over short
    /// reads. EOF before `n` bytes is `Err("eof")`; a
    /// negative `n` is `Err("invalid read size")`. Frame
    /// slots: 0 n, 1 buf, 2 len.
    fn emit_read_stdin_bytes(&mut self) -> Result<(), String> {
        self.sym("ferra_read_stdin_bytes");
        self.frame_prologue(32)?;
        self.enc.sxtw(X0, X0); // sign-extend i32 n
        self.fstore(X0, 0)?; // n
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Lt, "frsb_size_err")?;
        self.enc.add_imm(true, X0, X0, 8, false)?; // alloc(n+8)
        self.bl_code("ferra_alloc")?;
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.fstore(X0, 1)?; // buf
        self.fstore(XZR, 2)?; // len = 0
        self.local("frsb_loop");
        self.fload(X10, 2)?; // len
        self.fload(X11, 0)?; // n
        self.enc.cmp_reg(true, X10, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Eq, "frsb_done")?;
        self.zero_reg(X0); // fd 0
        self.fload(X1, 1)?; // buf
        self.enc.add_imm(true, X1, X1, 8, false)?;
        self.enc.add_reg(true, X1, X1, X10, Shift::Lsl, 0)?; // buf+8+len
        self.enc.sub_reg(true, X2, X11, X10, Shift::Lsl, 0)?; // n-len
        self.bl_import("read")?;
        self.cbz_local(X0, "frsb_eof")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Lt, "frsb_read_err")?;
        self.fload(X10, 2)?;
        self.enc.add_reg(true, X10, X10, X0, Shift::Lsl, 0)?; // len += n
        self.fstore(X10, 2)?;
        self.b_local("frsb_loop")?;
        self.local("frsb_done");
        self.fload(X0, 1)?; // buf
        self.fload(X10, 2)?; // len
        self.enc.str_uoff(MemSize::X64, X10, X0, 0)?; // [buf] = len
        self.enc.add_imm(true, X1, X0, 8, false)?; // payload
        self.zero_reg(X0); // tag 0 = Ok
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(32)?;
        self.local("frsb_eof");
        self.fload(X0, 1)?; // free(buf)
        self.bl_code("ferra_free")?;
        self.lea_data(X0, ".Lferra_stdin_eof")?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0);
        self.mov_imm(X0, 1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(32)?;
        self.local("frsb_read_err");
        self.fload(X0, 1)?; // free(buf)
        self.bl_code("ferra_free")?;
        self.lea_data(X0, ".Lferra_stdin_read_err")?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0);
        self.mov_imm(X0, 1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(32)?;
        self.local("frsb_size_err");
        self.lea_data(X0, ".Lferra_stdin_size_err")?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0);
        self.mov_imm(X0, 1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(32)?;
        Ok(())
    }

    /// v4.11: `ferra_io_read_fd(fd in x0, n in x1) -> x0`:
    /// one `_read` of up to `n` bytes (`Ok("")` at EOF, short
    /// reads returned as-is), mirroring the x86-64 helper.
    /// Frame slots: 0 fd, 1 n, 2 buf, 3 len.
    fn emit_io_read_fd(&mut self) -> Result<(), String> {
        self.sym("ferra_io_read_fd");
        self.frame_prologue(48)?;
        self.enc.sxtw(X0, X0);
        self.fstore(X0, 0)?; // fd
        self.enc.sxtw(X1, X1);
        self.fstore(X1, 1)?; // n
        self.enc.cmp_imm(true, X1, 0, false)?;
        self.bcond_local(Cond::Lt, "fio_r_size_err")?;
        self.enc.add_imm(true, X0, X1, 8, false)?; // alloc(n+8)
        self.bl_code("ferra_alloc")?;
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.fstore(X0, 2)?; // buf
        self.fload(X0, 0)?; // fd
        self.fload(X1, 2)?; // buf
        self.enc.add_imm(true, X1, X1, 8, false)?; // buf+8
        self.fload(X2, 1)?; // n
        self.bl_import("read")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Lt, "fio_r_err")?;
        self.fstore(X0, 3)?; // len
        self.fload(X0, 2)?; // buf
        self.fload(X10, 3)?; // len
        self.enc.str_uoff(MemSize::X64, X10, X0, 0)?; // [buf] = len
        self.enc.add_imm(true, X1, X0, 8, false)?; // payload
        self.zero_reg(X0); // tag 0 = Ok
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(48)?;
        self.local("fio_r_err");
        self.fload(X0, 2)?; // free(buf)
        self.bl_code("ferra_free")?;
        self.lea_data(X0, ".Lferra_io_read_err")?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0);
        self.mov_imm(X0, 1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(48)?;
        self.local("fio_r_size_err");
        self.lea_data(X0, ".Lferra_stdin_size_err")?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0);
        self.mov_imm(X0, 1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(48)?;
        Ok(())
    }

    /// v4.11: `ferra_io_write_fd(fd in x0, s in x1) -> x0`:
    /// write all bytes via `_write`, looping over short
    /// writes. Frame slots: 0 fd, 1 ptr, 2 len, 3 written.
    fn emit_io_write_fd(&mut self) -> Result<(), String> {
        self.sym("ferra_io_write_fd");
        self.frame_prologue(48)?;
        self.enc.sxtw(X0, X0);
        self.fstore(X0, 0)?; // fd
        self.fstore(X1, 1)?; // ptr
        self.enc.ldur(MemSize::X64, X10, X1, -8)?; // len
        self.fstore(X10, 2)?;
        self.fstore(XZR, 3)?; // written = 0
        self.local("fio_w_loop");
        self.fload(X10, 3)?; // written
        self.fload(X11, 2)?; // len
        self.enc.cmp_reg(true, X10, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hs, "fio_w_ok")?; // written >= len
        self.fload(X0, 0)?; // fd
        self.fload(X1, 1)?; // ptr
        self.enc.add_reg(true, X1, X1, X10, Shift::Lsl, 0)?; // ptr+written
        self.enc.sub_reg(true, X2, X11, X10, Shift::Lsl, 0)?; // len-written
        self.bl_import("write")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Le, "fio_w_err")?;
        self.fload(X10, 3)?;
        self.enc.add_reg(true, X10, X10, X0, Shift::Lsl, 0)?; // written += n
        self.fstore(X10, 3)?;
        self.b_local("fio_w_loop")?;
        self.local("fio_w_ok");
        self.zero_reg(X0); // tag 0 = Ok
        self.zero_reg(X1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(48)?;
        self.local("fio_w_err");
        self.lea_data(X0, ".Lferra_io_write_err")?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0);
        self.mov_imm(X0, 1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(48)?;
        Ok(())
    }

    /// v4.11: `ferra_io_close_fd(fd in x0) -> x0`: `_close`.
    fn emit_io_close_fd(&mut self) -> Result<(), String> {
        self.sym("ferra_io_close_fd");
        self.frame_prologue(16)?;
        self.enc.sxtw(X0, X0);
        self.bl_import_sxtw("close")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Ne, "fio_c_err")?;
        self.zero_reg(X0); // tag 0 = Ok
        self.zero_reg(X1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(16)?;
        self.local("fio_c_err");
        self.lea_data(X0, ".Lferra_io_close_err")?;
        self.bl_code("ferra_string_from")?;
        self.mov_reg(X1, X0);
        self.mov_imm(X0, 1);
        self.bl_code("ferra_enum_new")?;
        self.frame_epilogue(16)?;
        Ok(())
    }

    /// v4.11 internal: `ferra_io_open(path in x0, mode in x1)
    /// -> x0` fd or -1 (mode 0 read, 1 write/truncate, 2
    /// append; 0644; Darwin flag values as in
    /// `emit_write_to_string`). Frame slots: 0 mode,
    /// 1 pathbuf, 2 fd.
    fn emit_io_open(&mut self) -> Result<(), String> {
        self.sym("ferra_io_open");
        self.frame_prologue(32)?;
        self.fstore(X1, 0)?; // mode
        self.bl_code("ferra_path_to_cstr")?; // path in x0
        self.fstore(X0, 1)?; // pathbuf
        self.fload(X10, 0)?; // mode
        self.enc.cmp_imm(true, X10, 1, false)?;
        self.bcond_local(Cond::Eq, "fio_o_write")?;
        self.enc.cmp_imm(true, X10, 2, false)?;
        self.bcond_local(Cond::Eq, "fio_o_append")?;
        self.zero_reg(X11); // O_RDONLY
        self.b_local("fio_o_do")?;
        self.local("fio_o_write");
        self.mov_imm(X11, 0x601); // O_WRONLY|O_CREAT|O_TRUNC (Darwin)
        self.b_local("fio_o_do")?;
        self.local("fio_o_append");
        self.mov_imm(X11, 0x209); // O_WRONLY|O_CREAT|O_APPEND (Darwin)
        self.local("fio_o_do");
        self.fload(X0, 1)?; // pathbuf
        self.mov_reg(X1, X11); // flags
        self.mov_imm(X2, 420); // mode 0644
        self.call_open()?;
        self.fstore(X0, 2)?; // fd / -1
        self.fload(X0, 1)?; // free(pathbuf)
        self.bl_code("ferra_free")?;
        self.fload(X0, 2)?;
        self.frame_epilogue(32)?;
        Ok(())
    }

    /// `std::process` helpers — -1 stubs on macOS ARM64
    /// (programs using them are rejected in
    /// `emit_arm64_program` / main.rs).
    fn emit_process_stubs(&mut self) -> Result<(), String> {
        for sym in [
            "ferra_process_spawn",
            "ferra_process_wait",
            "ferra_process_id",
            "ferra_process_exit",
            "ferra_process_run_capture",
        ] {
            self.sym(sym);
            self.mov_imm(X0, u64::MAX);
            self.enc.ret();
        }
        Ok(())
    }
}

impl Arm64Emitter {
    /// `ferra_mutex_new(value in x0) -> x0`: allocate a mutex box
    /// `[lock:8][value:8][poisoned:8]` (v3.2, the poisoned word at
    /// offset 16) where the lock word holds a pointer to a
    /// 128-byte arena block holding an initialised
    /// `pthread_mutex_t` (§4.5.3). Failure panics OOM.
    fn emit_mutex_new(&mut self) -> Result<(), String> {
        self.sym("ferra_mutex_new");
        self.push2(X19, X20)?;
        self.push2(X21, X22)?;
        self.mov_reg(X19, X0); // value
        self.mov_imm(X0, 24);
        self.bl_code("ferra_alloc")?;
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.mov_reg(X20, X0); // box
        self.mov_imm(X0, 128);
        self.bl_code("ferra_alloc")?;
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.mov_reg(X21, X0); // mutex ptr
        self.mov_reg(X0, X21);
        self.zero_reg(X1); // attr = NULL
        self.bl_import_sxtw("pthread_mutex_init")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_code(Cond::Ne, "ferra_panic_oom")?; // non-zero = failure
        self.enc.str_uoff(MemSize::X64, X21, X20, 0)?; // lock = mutex
        self.enc.str_uoff(MemSize::X64, X19, X20, 8)?; // value
        self.enc.str_uoff(MemSize::X64, XZR, X20, 16)?; // poisoned = 0
        self.mov_reg(X0, X20);
        self.pop2(X21, X22)?;
        self.pop2(X19, X20)?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_mutex_lock(box in x0) -> x0`: acquire the lock and
    /// return the box (the guard IS the box pointer; the caller
    /// reads the protected value at offset 8).
    fn emit_mutex_lock(&mut self) -> Result<(), String> {
        self.sym("ferra_mutex_lock");
        self.push1(X0)?; // save box
        self.enc.ldr_uoff(MemSize::X64, X0, X0, 0)?; // mutex ptr
        self.bl_import_sxtw("pthread_mutex_lock")?;
        self.pop1(X0)?; // box
        self.enc.ret();
        Ok(())
    }

    /// `ferra_mutex_unlock(box in x0)`: release the lock. A null
    /// pointer is a no-op (a moved-from guard slot is zeroed by
    /// its `Drop`, so a repeated drop is harmless).
    fn emit_mutex_unlock(&mut self) -> Result<(), String> {
        self.sym("ferra_mutex_unlock");
        self.cbz_local(X0, "mu_done")?;
        self.push1(X0)?; // save box
        self.enc.ldr_uoff(MemSize::X64, X0, X0, 0)?; // mutex ptr
        self.bl_import_sxtw("pthread_mutex_unlock")?;
        self.pop1(X0)?;
        self.local("mu_done");
        self.enc.ret();
        Ok(())
    }

    /// v3.2: `ferra_mutex_lock_poisoned(box in x0) -> x0` — the
    /// `Mutex::lock` entry point: panic when the poisoned word at
    /// offset 16 is non-zero, else tail-call `ferra_mutex_lock`.
    fn emit_mutex_lock_poisoned(&mut self) -> Result<(), String> {
        self.sym("ferra_mutex_lock_poisoned");
        self.enc.ldr_uoff(MemSize::X64, X10, X0, 16)?; // poisoned
        self.enc.cmp_imm(true, X10, 0, false)?;
        self.bcond_code(Cond::Ne, "ferra_panic_mutex_poisoned")?;
        self.b_code("ferra_mutex_lock")?;
        Ok(())
    }

    /// v3.2: `ferra_mutex_try_lock(box in x0) -> x0` — one
    /// `pthread_mutex_trylock` attempt: the box on success
    /// (return 0), 0 on failure (busy, or a null box).
    fn emit_mutex_try_lock(&mut self) -> Result<(), String> {
        self.sym("ferra_mutex_try_lock");
        self.cbz_local(X0, "mtl_null")?;
        self.push1(X19)?;
        self.mov_reg(X19, X0); // box
        self.enc.ldr_uoff(MemSize::X64, X0, X0, 0)?; // mutex ptr
        self.bl_import_sxtw("pthread_mutex_trylock")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Ne, "mtl_fail")?;
        self.mov_reg(X0, X19); // box
        self.pop1(X19)?;
        self.enc.ret();
        self.local("mtl_fail");
        self.zero_reg(X0);
        self.pop1(X19)?;
        self.enc.ret();
        self.local("mtl_null");
        self.zero_reg(X0);
        self.enc.ret();
        Ok(())
    }

    /// v3.2: `ferra_mutex_is_poisoned(box in x0) -> x0 (0/1)` —
    /// the poisoned word at offset 16. Null-safe.
    fn emit_mutex_is_poisoned(&mut self) -> Result<(), String> {
        self.sym("ferra_mutex_is_poisoned");
        self.cbz_local(X0, "mip_zero")?;
        self.enc.ldr_uoff(MemSize::X64, X0, X0, 16)?;
        self.enc.ret();
        self.local("mip_zero");
        self.zero_reg(X0);
        self.enc.ret();
        Ok(())
    }

    /// `ferra_thread_spawn(fn_ptr in x0, arg in x1) -> x0`:
    /// `_pthread_create` with an explicit 8 MiB stack (§4.5.2),
    /// returning a handle box `[done:8][pthread_t:8][result:8]`.
    /// The param block `[fn_ptr][arg][handle]` is freed by the
    /// trampoline. Any failure (attr_init / setstacksize /
    /// create) frees the param block and the handle box and
    /// panics OOM — there is no silent fallback to the default
    /// stack. Preserves x19-x22.
    fn emit_thread_spawn(&mut self) -> Result<(), String> {
        self.sym("ferra_thread_spawn");
        self.push2(X19, X20)?;
        self.push2(X21, X22)?;
        self.mov_reg(X20, X0); // fn_ptr
        self.mov_reg(X21, X1); // arg
        self.mov_imm(X0, 24);
        self.bl_code("ferra_alloc")?; // handle box
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.mov_reg(X22, X0); // handle
        self.enc.str_uoff(MemSize::X64, XZR, X22, 0)?; // done = 0
        self.enc.str_uoff(MemSize::X64, XZR, X22, 16)?; // result = 0
        self.mov_imm(X0, 24);
        self.bl_code("ferra_alloc")?; // param block
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.mov_reg(X19, X0); // param block
        self.enc.str_uoff(MemSize::X64, X20, X19, 0)?; // fn_ptr
        self.enc.str_uoff(MemSize::X64, X21, X19, 8)?; // arg
        self.enc.str_uoff(MemSize::X64, X22, X19, 16)?; // handle
        self.sub_sp(80)?; // pthread_attr_t space (64 bytes + slack)
        self.mov_from_sp(X0)?;
        self.bl_import_sxtw("pthread_attr_init")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Ne, "ts_mac_fail_noattr")?;
        self.mov_from_sp(X0)?;
        self.mov_imm(X1, 8 * 1024 * 1024); // 8 MiB stack
        self.bl_import_sxtw("pthread_attr_setstacksize")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Ne, "ts_mac_fail")?;
        self.enc.add_imm(true, X0, X22, 8, false)?; // &handle+8
        self.mov_from_sp(X1)?; // attr
        self.lea_code(X2, "ferra_thread_trampoline")?;
        self.mov_reg(X3, X19); // param block
        self.bl_import_sxtw("pthread_create")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_local(Cond::Ne, "ts_mac_fail")?;
        self.mov_from_sp(X0)?;
        self.bl_import_sxtw("pthread_attr_destroy")?;
        self.add_sp(80)?;
        self.mov_reg(X0, X22); // return the handle
        self.pop2(X21, X22)?;
        self.pop2(X19, X20)?;
        self.enc.ret();
        // Failure path (attr initialised, stack still subtracted):
        // destroy the attr, free the param block and the handle
        // box, restore the stack, panic OOM.
        self.local("ts_mac_fail");
        self.mov_from_sp(X0)?;
        self.bl_import_sxtw("pthread_attr_destroy")?;
        // Failure path when `_pthread_attr_init` itself failed:
        // the attr was never initialised, so there is nothing to
        // destroy — just free and panic.
        self.local("ts_mac_fail_noattr");
        self.mov_reg(X0, X19);
        self.bl_code("ferra_free")?; // param block
        self.mov_reg(X0, X22);
        self.bl_code("ferra_free")?; // handle box
        self.add_sp(80)?;
        self.b_code("ferra_panic_oom")?;
        Ok(())
    }

    /// `ferra_thread_join(handle in x0) -> x0`: `_pthread_join`
    /// on the `pthread_t` at handle+8, with the result coming back
    /// in a 16-byte stack retval slot (the trampoline exits with
    /// `_pthread_exit(result)`). Then free the handle box and
    /// return the result. The join's own return value is ignored.
    fn emit_thread_join(&mut self) -> Result<(), String> {
        self.sym("ferra_thread_join");
        self.push2(X19, X20)?;
        self.mov_reg(X19, X0); // handle box
        self.sub_sp(16)?; // retval slot
        self.enc.ldr_uoff(MemSize::X64, X0, X19, 8)?; // pthread_t
        self.mov_from_sp(X1)?; // &retval
        self.bl_import_sxtw("pthread_join")?;
        self.enc.ldr_uoff(MemSize::X64, X20, SP, 0)?; // result
        self.add_sp(16)?;
        self.mov_reg(X0, X19);
        self.bl_code("ferra_free")?; // handle box
        self.mov_reg(X0, X20); // result
        self.pop2(X19, X20)?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_channel_new(cap in x0) -> x0`: allocate one channel
    /// box — `[lock:8][cap:8][head:8][tail:8][len:8][senders:8]
    /// [closed:8][empty_cond*:8][full_cond*:8][ring: 8*cap]` —
    /// and initialise every word explicitly (`senders = 1`,
    /// everything else 0, ring slots 0). On macOS the words at
    /// offsets 56/64 hold pointers to heap-allocated, initialised
    /// `pthread_cond_t` objects (§4.5.3). `cap <= 0` panics
    /// (`ferra_panic_chan_cap`).
    fn emit_channel_new(&mut self) -> Result<(), String> {
        self.sym("ferra_channel_new");
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_code(Cond::Le, "ferra_panic_chan_cap")?;
        self.push1(X19)?; // cap
        self.mov_reg(X19, X0); // cap
        self.enc.lsl_imm(true, X0, X0, 3)?; // 8 * cap
        self.enc.add_imm(true, X0, X0, 72, false)?; // + header
        self.bl_code("ferra_alloc")?;
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.mov_reg(X10, X0); // box
        self.enc.str_uoff(MemSize::X64, XZR, X10, 0)?; // lock
        self.enc.str_uoff(MemSize::X64, X19, X10, 8)?; // cap
        self.enc.str_uoff(MemSize::X64, XZR, X10, 16)?; // head
        self.enc.str_uoff(MemSize::X64, XZR, X10, 24)?; // tail
        self.enc.str_uoff(MemSize::X64, XZR, X10, 32)?; // len
        self.enc.mov_imm64(X11, 1);
        self.enc.str_uoff(MemSize::X64, X11, X10, 40)?; // senders = 1
        self.enc.str_uoff(MemSize::X64, XZR, X10, 48)?; // closed
        self.enc.str_uoff(MemSize::X64, XZR, X10, 56)?; // empty_cond
        self.enc.str_uoff(MemSize::X64, XZR, X10, 64)?; // full_cond
        // Allocate and initialise the two `pthread_cond_t` objects.
        // Both pointers live in callee-saved registers: the init
        // calls may clobber every caller-saved register.
        self.push2(X20, X21)?;
        self.push1(X22)?;
        self.mov_reg(X20, X10); // box
        self.mov_imm(X0, 128);
        self.bl_code("ferra_alloc")?; // empty cond
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.mov_reg(X21, X0); // empty cond ptr
        self.mov_imm(X0, 128);
        self.bl_code("ferra_alloc")?; // full cond
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.mov_reg(X22, X0); // full cond ptr
        self.mov_reg(X0, X21);
        self.zero_reg(X1); // attr = NULL
        self.bl_import_sxtw("pthread_cond_init")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_code(Cond::Ne, "ferra_panic_oom")?;
        self.mov_reg(X0, X22);
        self.zero_reg(X1);
        self.bl_import_sxtw("pthread_cond_init")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_code(Cond::Ne, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, X21, X20, 56)?; // empty_cond
        self.enc.str_uoff(MemSize::X64, X22, X20, 64)?; // full_cond
        // Zero the ring slots explicitly.
        self.enc.add_imm(true, X11, X20, 72, false)?; // ring
        self.mov_reg(X12, X19); // cap
        self.local("cn_zero");
        self.enc.str_uoff(MemSize::X64, XZR, X11, 0)?;
        self.enc.add_imm(true, X11, X11, 8, false)?;
        self.enc.sub_imm(true, X12, X12, 1, false)?;
        self.cbnz_local(X12, "cn_zero")?;
        self.mov_reg(X0, X20); // box
        self.pop1(X22)?;
        self.pop2(X20, X21)?;
        self.pop1(X19)?;
        self.enc.ret();
        Ok(())
    }

    /// Ring slot address: `box + 72 + (index % cap) * 8` (index
    /// and cap are non-negative, so unsigned division is exact).
    /// `box` in x0, `index` in x10, `cap` in x11; slot address in x12.
    fn channel_slot(&mut self) -> Result<(), String> {
        self.enc.udiv(true, X13, X10, X11); // index / cap
        self.enc.msub(true, X13, X13, X11, X10); // index % cap
        self.enc.lsl_imm(true, X13, X13, 3)?; // * 8
        self.enc.add_imm(true, X12, X0, 72, false)?;
        self.enc.add_reg(true, X12, X12, X13, Shift::Lsl, 0)?;
        Ok(())
    }

    /// `ferra_channel_send(box in x0, value in x1)`: enqueue
    /// `value` (blocking while the queue is full). Check order is
    /// load-bearing: `closed == 1` panics first (even when the
    /// queue has space), then `len < cap` enqueues. The lock is
    /// HELD across the cond wait (pthread_cond_wait releases it
    /// atomically and re-acquires it on wake), so the wait resumes
    /// at `cs_check`. Preserves x19-x21.
    fn emit_channel_send(&mut self) -> Result<(), String> {
        self.sym("ferra_channel_send");
        self.push2(X19, X20)?;
        self.push1(X21)?;
        self.mov_reg(X19, X0); // box
        self.mov_reg(X20, X1); // value
        self.local("cs_loop");
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_lock")?;
        self.local("cs_check"); // re-check point after the wait
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 48)?; // closed
        self.cbnz_local(X10, "cs_closed")?;
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 32)?; // len
        self.enc.ldr_uoff(MemSize::X64, X11, X19, 8)?; // cap
        self.enc.cmp_reg(true, X10, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hs, "cs_full")?; // len >= cap
        // ring[tail % cap] = value.
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 24)?; // tail
        self.enc.ldr_uoff(MemSize::X64, X11, X19, 8)?; // cap
        self.mov_reg(X0, X19); // box (channel_slot uses x0)
        self.channel_slot()?;
        self.enc.str_uoff(MemSize::X64, X20, X12, 0)?;
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 24)?; // tail
        self.enc.add_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X19, 24)?;
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 32)?; // len
        self.enc.add_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X19, 32)?;
        // (No `empty_seq` bump on macOS: offset 56 holds a
        // `pthread_cond_t*`, not a counter.)
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_unlock")?;
        self.mov_reg(X0, X19); // box
        self.mov_imm(X1, 56); // offset of empty_cond
        self.mov_imm(X2, 1); // wake 1 receiver
        self.bl_code("ferra_futex_wake")?;
        self.pop1(X21)?;
        self.pop2(X19, X20)?;
        self.enc.ret();
        // Queue full: wait on the full cond (lock held), then
        // re-check.
        self.local("cs_full");
        self.mov_reg(X0, X19); // box
        self.mov_imm(X1, 64); // offset of full_cond
        self.zero_reg(X2); // expected (ignored)
        self.bl_code("ferra_futex_wait")?;
        self.b_local("cs_check")?;
        // Closed: unlock, then panic (the panic exits the whole
        // process, so the saved registers need no restoring).
        self.local("cs_closed");
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_unlock")?;
        self.b_code("ferra_panic_chan_closed")?;
        Ok(())
    }

    /// `ferra_channel_recv(box in x0) -> x0`: dequeue a value
    /// (blocking while the queue is empty) and return the
    /// `Option<T>` box itself (`[tag:8][payload:8]`, tag 1 =
    /// `Some`, tag 0 = `None`), built by `ferra_enum_new`.
    /// Check order is load-bearing: `len > 0` drains BEFORE the
    /// `senders == 0` close check, so values sent before close
    /// are not lost. Preserves x19-x21.
    fn emit_channel_recv(&mut self) -> Result<(), String> {
        self.sym("ferra_channel_recv");
        self.push2(X19, X20)?;
        self.push1(X21)?;
        self.mov_reg(X19, X0); // box
        self.local("cr_loop");
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_lock")?;
        self.local("cr_check"); // re-check point after the wait
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 32)?; // len
        self.cbnz_local(X10, "cr_dequeue")?;
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 40)?; // senders
        self.cbz_local(X10, "cr_none")?;
        // Queue empty and senders live: wait on the empty cond
        // (lock held), then re-check.
        self.mov_reg(X0, X19); // box
        self.mov_imm(X1, 56); // offset of empty_cond
        self.zero_reg(X2); // expected (ignored)
        self.bl_code("ferra_futex_wait")?;
        self.b_local("cr_check")?;
        // Dequeue: v = ring[head % cap], zero the slot, advance
        // head/len, unlock, wake one sender, return `Some(v)`.
        self.local("cr_dequeue");
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 16)?; // head
        self.enc.ldr_uoff(MemSize::X64, X11, X19, 8)?; // cap
        self.mov_reg(X0, X19); // box (channel_slot uses x0)
        self.channel_slot()?;
        self.enc.ldr_uoff(MemSize::X64, X20, X12, 0)?; // v
        self.enc.str_uoff(MemSize::X64, XZR, X12, 0)?; // zero slot
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 16)?; // head
        self.enc.add_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X19, 16)?;
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 32)?; // len
        self.enc.sub_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X19, 32)?;
        // (No `full_seq` bump on macOS: offset 64 holds a
        // `pthread_cond_t*`.)
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_unlock")?;
        self.mov_reg(X0, X19); // box
        self.mov_imm(X1, 64); // offset of full_cond
        self.mov_imm(X2, 1); // wake 1 sender
        self.bl_code("ferra_futex_wake")?;
        self.mov_reg(X1, X20); // payload = v
        self.mov_imm(X0, 1); // tag = Some
        self.bl_code("ferra_enum_new")?;
        self.pop1(X21)?;
        self.pop2(X19, X20)?;
        self.enc.ret();
        // Closed and drained: return `None`.
        self.local("cr_none");
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_unlock")?;
        self.zero_reg(X1); // payload = 0
        self.zero_reg(X0); // tag = None
        self.bl_code("ferra_enum_new")?;
        self.pop1(X21)?;
        self.pop2(X19, X20)?;
        self.enc.ret();
        Ok(())
    }

    /// v3.2: `ferra_channel_new_unbounded() -> x0` — a 72-byte
    /// header only (no ring buffer), `cap = -1`, `head`/`tail`/
    /// `len`/`closed` 0, `senders` 1, and the two
    /// `pthread_cond_t` objects initialised exactly as in
    /// `ferra_channel_new` (offsets 56/64 hold their pointers).
    fn emit_channel_new_unbounded(&mut self) -> Result<(), String> {
        self.sym("ferra_channel_new_unbounded");
        self.push1(X19)?; // box (saved across the cond allocs)
        self.mov_imm(X0, 72);
        self.bl_code("ferra_alloc")?;
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.mov_reg(X10, X0); // box
        self.enc.str_uoff(MemSize::X64, XZR, X10, 0)?; // lock
        self.enc.mov_imm64(X11, u64::MAX);
        self.enc.str_uoff(MemSize::X64, X11, X10, 8)?; // cap = -1
        self.enc.str_uoff(MemSize::X64, XZR, X10, 16)?; // head
        self.enc.str_uoff(MemSize::X64, XZR, X10, 24)?; // tail
        self.enc.str_uoff(MemSize::X64, XZR, X10, 32)?; // len
        self.enc.mov_imm64(X11, 1);
        self.enc.str_uoff(MemSize::X64, X11, X10, 40)?; // senders = 1
        self.enc.str_uoff(MemSize::X64, XZR, X10, 48)?; // closed
        self.enc.str_uoff(MemSize::X64, XZR, X10, 56)?; // empty_cond
        self.enc.str_uoff(MemSize::X64, XZR, X10, 64)?; // full_cond
        // Allocate and initialise the two `pthread_cond_t` objects
        // (the `ferra_channel_new` block, with the box in x20).
        self.push2(X20, X21)?;
        self.push1(X22)?;
        self.mov_reg(X20, X10); // box
        self.mov_imm(X0, 128);
        self.bl_code("ferra_alloc")?; // empty cond
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.mov_reg(X21, X0); // empty cond ptr
        self.mov_imm(X0, 128);
        self.bl_code("ferra_alloc")?; // full cond
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.mov_reg(X22, X0); // full cond ptr
        self.mov_reg(X0, X21);
        self.zero_reg(X1); // attr = NULL
        self.bl_import_sxtw("pthread_cond_init")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_code(Cond::Ne, "ferra_panic_oom")?;
        self.mov_reg(X0, X22);
        self.zero_reg(X1);
        self.bl_import_sxtw("pthread_cond_init")?;
        self.enc.cmp_imm(true, X0, 0, false)?;
        self.bcond_code(Cond::Ne, "ferra_panic_oom")?;
        self.enc.str_uoff(MemSize::X64, X21, X20, 56)?; // empty_cond
        self.enc.str_uoff(MemSize::X64, X22, X20, 64)?; // full_cond
        self.mov_reg(X0, X20); // box
        self.pop1(X22)?;
        self.pop2(X20, X21)?;
        self.pop1(X19)?;
        self.enc.ret();
        Ok(())
    }

    /// v3.2: `ferra_channel_try_send(box in x0, value in x1) ->
    /// x0 (0/1)` — one non-blocking attempt: `false` when the
    /// bounded queue is full, `true` after enqueueing. Panics on
    /// a closed channel, exactly like `ferra_channel_send`
    /// (Q7/B8). The unbounded path allocates its node before
    /// taking the lock (the `ferra_channel_send` shape).
    /// Preserves x19-x22.
    fn emit_channel_try_send(&mut self) -> Result<(), String> {
        self.sym("ferra_channel_try_send");
        self.push2(X19, X20)?;
        self.push2(X21, X22)?;
        self.mov_reg(X19, X0); // box
        self.mov_reg(X20, X1); // value
        // cap == -1 -> unbounded.
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 8)?; // cap
        self.enc.mov_imm64(X11, u64::MAX);
        self.enc.cmp_reg(true, X10, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Eq, "cts_unbounded")?;
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_lock")?;
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 48)?; // closed
        self.cbnz_local(X10, "cts_closed")?;
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 32)?; // len
        self.enc.ldr_uoff(MemSize::X64, X11, X19, 8)?; // cap
        self.enc.cmp_reg(true, X10, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Hs, "cts_full")?; // len >= cap
        // ring[tail % cap] = value.
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 24)?; // tail
        self.enc.ldr_uoff(MemSize::X64, X11, X19, 8)?; // cap
        self.mov_reg(X0, X19); // box (channel_slot uses x0)
        self.channel_slot()?;
        self.enc.str_uoff(MemSize::X64, X20, X12, 0)?;
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 24)?; // tail
        self.enc.add_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X19, 24)?;
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 32)?; // len
        self.enc.add_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X19, 32)?;
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_unlock")?;
        self.mov_reg(X0, X19); // box
        self.mov_imm(X1, 56); // offset of empty_cond
        self.mov_imm(X2, 1); // wake 1 receiver
        self.bl_code("ferra_futex_wake")?;
        self.mov_imm(X0, 1); // true
        self.pop2(X21, X22)?;
        self.pop2(X19, X20)?;
        self.enc.ret();
        // Queue full: unlock, return false.
        self.local("cts_full");
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_unlock")?;
        self.zero_reg(X0); // false
        self.pop2(X21, X22)?;
        self.pop2(X19, X20)?;
        self.enc.ret();
        // Closed: unlock, then panic.
        self.local("cts_closed");
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_unlock")?;
        self.b_code("ferra_panic_chan_closed")?;
        // Unbounded: allocate the node, link it at the tail.
        self.local("cts_unbounded");
        self.mov_imm(X0, 16); // node size
        self.bl_code("ferra_alloc")?;
        self.cbz_code(X0, "ferra_panic_oom")?;
        self.mov_reg(X21, X0); // node
        self.enc.str_uoff(MemSize::X64, XZR, X21, 0)?; // next = 0
        self.enc.str_uoff(MemSize::X64, X20, X21, 8)?; // value
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_lock")?;
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 48)?; // closed
        self.cbnz_local(X10, "cts_closed")?;
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 24)?; // tail
        self.cbz_local(X10, "ctsu_empty")?;
        self.enc.str_uoff(MemSize::X64, X21, X10, 0)?; // tail->next
        self.b_local("ctsu_link")?;
        self.local("ctsu_empty");
        self.enc.str_uoff(MemSize::X64, X21, X19, 16)?; // head = node
        self.local("ctsu_link");
        self.enc.str_uoff(MemSize::X64, X21, X19, 24)?; // tail = node
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 32)?; // len
        self.enc.add_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X19, 32)?;
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_unlock")?;
        self.mov_reg(X0, X19); // box
        self.mov_imm(X1, 56); // offset of empty_cond
        self.mov_imm(X2, 1); // wake 1 receiver
        self.bl_code("ferra_futex_wake")?;
        self.mov_imm(X0, 1); // true
        self.pop2(X21, X22)?;
        self.pop2(X19, X20)?;
        self.enc.ret();
        Ok(())
    }

    /// v3.2: `ferra_channel_try_recv(box in x0) -> x0` — the
    /// `ferra_channel_recv` shape without the wait: `Some(v)`
    /// when a value is queued, `None` when the queue is empty
    /// (or the channel is closed and drained). The unbounded
    /// path pops the head node and frees it. Preserves x19-x21.
    fn emit_channel_try_recv(&mut self) -> Result<(), String> {
        self.sym("ferra_channel_try_recv");
        self.push2(X19, X20)?;
        self.push1(X21)?;
        self.mov_reg(X19, X0); // box
        // cap == -1 -> unbounded.
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 8)?; // cap
        self.enc.mov_imm64(X11, u64::MAX);
        self.enc.cmp_reg(true, X10, X11, Shift::Lsl, 0)?;
        self.bcond_local(Cond::Eq, "ctr_unbounded")?;
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_lock")?;
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 32)?; // len
        self.cbz_local(X10, "ctr_none")?;
        // Dequeue: v = ring[head % cap], zero the slot, advance
        // head/len, unlock, wake one sender, return `Some(v)`.
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 16)?; // head
        self.enc.ldr_uoff(MemSize::X64, X11, X19, 8)?; // cap
        self.mov_reg(X0, X19); // box (channel_slot uses x0)
        self.channel_slot()?;
        self.enc.ldr_uoff(MemSize::X64, X20, X12, 0)?; // v
        self.enc.str_uoff(MemSize::X64, XZR, X12, 0)?; // zero slot
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 16)?; // head
        self.enc.add_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X19, 16)?;
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 32)?; // len
        self.enc.sub_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X19, 32)?;
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_unlock")?;
        self.mov_reg(X0, X19); // box
        self.mov_imm(X1, 64); // offset of full_cond
        self.mov_imm(X2, 1); // wake 1 sender
        self.bl_code("ferra_futex_wake")?;
        self.mov_reg(X1, X20); // payload = v
        self.mov_imm(X0, 1); // tag = Some
        self.bl_code("ferra_enum_new")?;
        self.pop1(X21)?;
        self.pop2(X19, X20)?;
        self.enc.ret();
        // Empty: unlock, return `None`.
        self.local("ctr_none");
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_unlock")?;
        self.zero_reg(X1); // payload = 0
        self.zero_reg(X0); // tag = None
        self.bl_code("ferra_enum_new")?;
        self.pop1(X21)?;
        self.pop2(X19, X20)?;
        self.enc.ret();
        // Unbounded: pop the head node under the lock.
        self.local("ctr_unbounded");
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_lock")?;
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 32)?; // len
        self.cbz_local(X10, "ctr_none")?;
        self.enc.ldr_uoff(MemSize::X64, X21, X19, 16)?; // head node
        self.enc.ldr_uoff(MemSize::X64, X20, X21, 8)?; // v
        self.enc.ldr_uoff(MemSize::X64, X10, X21, 0)?; // next
        self.enc.str_uoff(MemSize::X64, X10, X19, 16)?; // head = next
        self.cbnz_local(X10, "ctru_len")?;
        self.enc.str_uoff(MemSize::X64, XZR, X19, 24)?; // tail = 0
        self.local("ctru_len");
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 32)?; // len
        self.enc.sub_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X19, 32)?;
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_unlock")?;
        self.mov_reg(X0, X19); // box
        self.mov_imm(X1, 64); // offset of full_cond
        self.mov_imm(X2, 1); // wake 1 sender
        self.bl_code("ferra_futex_wake")?;
        self.mov_reg(X0, X21); // node
        self.bl_code("ferra_free")?;
        self.mov_reg(X1, X20); // payload = v
        self.mov_imm(X0, 1); // tag = Some
        self.bl_code("ferra_enum_new")?;
        self.pop1(X21)?;
        self.pop2(X19, X20)?;
        self.enc.ret();
        Ok(())
    }

    /// `ferra_channel_clone_sender(box in x0) -> x0`: increment
    /// the sender count under the box lock and return the same
    /// box. No closed check: cloning after the receiver dropped
    /// is harmless — the later send panics as usual.
    fn emit_channel_clone_sender(&mut self) -> Result<(), String> {
        self.sym("ferra_channel_clone_sender");
        self.bl_code("ferra_mutex_lock")?; // preserves x0 (the box)
        self.enc.ldr_uoff(MemSize::X64, X10, X0, 40)?; // senders
        self.enc.add_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X0, 40)?;
        self.bl_code("ferra_mutex_unlock")?;
        self.enc.ret(); // x0 = box
        Ok(())
    }

    /// `ferra_channel_sender_drop(box in x0)`: decrement the
    /// sender count under the box lock; when the last sender
    /// drops, wake a blocked receiver; free the box when it also
    /// observes `senders == 0 && closed == 1`. A null pointer is
    /// a no-op.
    fn emit_channel_sender_drop(&mut self) -> Result<(), String> {
        self.sym("ferra_channel_sender_drop");
        self.cbz_local(X0, "csd_done")?;
        self.push1(X19)?;
        self.mov_reg(X19, X0); // box
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_lock")?;
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 40)?; // senders
        self.enc.sub_imm(true, X10, X10, 1, false)?;
        self.enc.str_uoff(MemSize::X64, X10, X19, 40)?;
        self.cbnz_local(X10, "csd_unlock")?;
        // Last sender: if closed, free the box after waking.
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 48)?; // closed
        self.cbnz_local(X10, "csd_free")?;
        // Closed == 0: unlock, wake the receiver, return.
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_unlock")?;
        self.mov_reg(X0, X19); // box
        self.mov_imm(X1, 56); // offset of empty_cond
        self.mov_imm(X2, 1); // wake 1 receiver
        self.bl_code("ferra_futex_wake")?;
        self.pop1(X19)?;
        self.enc.ret();
        // Closed == 1: unlock, wake, then free the box (no live
        // handle can still use it).
        self.local("csd_free");
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_unlock")?;
        self.mov_reg(X0, X19); // box
        self.mov_imm(X1, 56);
        self.mov_imm(X2, 1);
        self.bl_code("ferra_futex_wake")?;
        self.mov_reg(X0, X19);
        self.bl_code("ferra_free")?;
        self.pop1(X19)?;
        self.enc.ret();
        // Not the last sender: just unlock.
        self.local("csd_unlock");
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_unlock")?;
        self.pop1(X19)?;
        self.enc.ret();
        self.local("csd_done");
        self.enc.ret();
        Ok(())
    }

    /// `ferra_channel_receiver_drop(box in x0)`: set the box's
    /// `closed` flag, wake ALL blocked senders (no further
    /// `recv` will ever happen, so waking one would hang the
    /// rest), and free the box when it also observes
    /// `senders == 0`. A null pointer is a no-op.
    fn emit_channel_receiver_drop(&mut self) -> Result<(), String> {
        self.sym("ferra_channel_receiver_drop");
        self.cbz_local(X0, "crd_done")?;
        self.push1(X19)?;
        self.mov_reg(X19, X0); // box
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_lock")?;
        self.enc.mov_imm64(X10, 1);
        self.enc.str_uoff(MemSize::X64, X10, X19, 48)?; // closed = 1
        self.enc.ldr_uoff(MemSize::X64, X10, X19, 40)?; // senders
        self.cbnz_local(X10, "crd_wake")?;
        // No senders left: unlock, wake all, then free the box.
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_unlock")?;
        self.mov_reg(X0, X19); // box
        self.mov_imm(X1, 64); // offset of full_cond
        self.mov_imm(X2, 0x7fff_ffff); // wake all senders
        self.bl_code("ferra_futex_wake")?;
        self.mov_reg(X0, X19);
        self.bl_code("ferra_free")?;
        self.pop1(X19)?;
        self.enc.ret();
        // Senders still live: unlock, wake all, return.
        self.local("crd_wake");
        self.mov_reg(X0, X19);
        self.bl_code("ferra_mutex_unlock")?;
        self.mov_reg(X0, X19); // box
        self.mov_imm(X1, 64);
        self.mov_imm(X2, 0x7fff_ffff);
        self.bl_code("ferra_futex_wake")?;
        self.pop1(X19)?;
        self.enc.ret();
        self.local("crd_done");
        self.enc.ret();
        Ok(())
    }

    /// `ferra_init_args()`: a no-op on macOS — the LC_MAIN entry
    /// shim (`ferra_macos_entry_arm64`) already stored argc and argv
    /// into `ferra_argc` / `ferra_argv` (§4.6).
    fn emit_init_args(&mut self) -> Result<(), String> {
        self.sym("ferra_init_args");
        self.enc.ret();
        Ok(())
    }

    /// v4.0: `ferra_dyn_vtables_init()` — fill every vtable's
    /// slots with the function addresses (docs/design/V4.0.md
    /// §8.2). The vtables live in rodata as zeroed regions (see
    /// `build_rodata`); this runs once from the entry shim before
    /// `main`. Slot 0 is the receiver kind (0/1, §8.2); one
    /// `ADRP`+`ADD` pair per address (`lea_data` for the vtable
    /// base, `lea_code` for each function), the drop function in
    /// slot 1 and the methods in slots 2+.
    fn emit_dyn_vtables_init(&mut self, prog: &IrProgram) -> Result<(), String> {
        self.sym("ferra_dyn_vtables_init");
        for (tr, concrete, kind, fns) in &prog.dyn_vtables {
            let label = format!(
                "__vtable_{tr}_{}",
                crate::ast::type_mangle(concrete)
            );
            self.lea_data(X10, &label)?;
            self.enc.mov_imm64(X11, *kind as u64);
            self.enc.str_uoff(MemSize::X64, X11, X10, 0)?;
            for (i, fname) in fns.iter().enumerate() {
                self.lea_code(X11, fname)?;
                self.enc.str_uoff(MemSize::X64, X11, X10, ((i + 1) * 8) as u32)?;
            }
        }
        self.enc.ret();
        Ok(())
    }

    /// v4.0: `ferra_dyn_drop(box in x0)` — drop a `dyn Trait`
    /// object (§8.2): a null box is a no-op; otherwise call the
    /// drop function in the vtable's slot 1 with the data
    /// pointer (`box + 8`), then free the `[vtable, data]` box.
    /// The box is saved on the stack across the indirect call
    /// (the drop function takes the data in x0).
    fn emit_dyn_drop(&mut self) -> Result<(), String> {
        self.sym("ferra_dyn_drop");
        self.cbz_local(X0, "dd_done")?;
        self.push1(X0)?; // save the box (and keep SP aligned)
        self.enc.ldr_uoff(MemSize::X64, X1, X0, 0)?; // vtable
        self.enc.ldr_uoff(MemSize::X64, X1, X1, 8)?; // drop fn
        self.enc.ldr_uoff(MemSize::X64, X0, X0, 8)?; // data
        self.enc.blr(X1); // call *drop_fn(data)
        self.pop1(X0)?; // restore the box
        self.bl_code("ferra_free")?;
        self.local("dd_done");
        self.enc.ret();
        Ok(())
    }

    /// v4.11: `ferra_closure_drop(env in x0)` — drop a
    /// closure value: a null environment is a no-op;
    /// otherwise tail-call the drop function in slot 1 with
    /// the environment (it drops the move captures and frees
    /// the box — docs/design/V4.11.md §5).
    fn emit_closure_drop(&mut self) -> Result<(), String> {
        self.sym("ferra_closure_drop");
        self.cbz_local(X0, "cd_done")?;
        self.enc.ldr_uoff(MemSize::X64, X1, X0, 8)?; // drop fn
        self.enc.br(X1); // tail-call *drop_fn(env)
        self.local("cd_done");
        self.enc.ret();
        Ok(())
    }

    /// `ferra_thread_trampoline(param in x0)`: the AArch64
    /// System V entry point for a Ferra thread. The param block
    /// is `[fn_ptr][arg][handle]`. Frees the block, calls the
    /// Ferra function with the argument, stores the return value,
    /// sets `done = 1`, and exits the thread with
    /// `_pthread_exit(result)`. Never returns.
    fn emit_thread_trampoline(&mut self) -> Result<(), String> {
        self.sym("ferra_thread_trampoline");
        self.push2(X19, X20)?;
        self.push2(X21, X22)?;
        self.mov_reg(X19, X0); // param block
        self.enc.ldr_uoff(MemSize::X64, X20, X19, 0)?; // fn_ptr
        self.enc.ldr_uoff(MemSize::X64, X21, X19, 8)?; // arg
        self.enc.ldr_uoff(MemSize::X64, X22, X19, 16)?; // handle
        self.mov_reg(X0, X19);
        self.bl_code("ferra_free")?; // free param block
        self.mov_reg(X0, X21); // arg
        self.enc.blr(X20); // call *fn_ptr
        self.enc.str_uoff(MemSize::X64, X0, X22, 16)?; // result
        self.enc.mov_imm64(X10, 1);
        self.enc.str_uoff(MemSize::X64, X10, X22, 0)?; // done = 1
        // x0 already holds the result.
        self.bl_import("pthread_exit")?; // never returns
        self.enc.b(0)?; // unreachable self-branch
        Ok(())
    }

    /// `ferra_macos_entry_arm64`: the LC_MAIN entry point (§2.6.11).
    /// dyld calls it as an AAPCS64 call with x0=argc, x1=argv,
    /// x2=envp, x3=apple and SP already 16-aligned — NO prologue
    /// push. Stores argc/argv to the `ferra_argc`/`ferra_argv`
    /// quads, calls `ferra_init_args`, calls `main`, then exits
    /// with main's return value.
    fn emit_macos_entry(&mut self, prog: &IrProgram) -> Result<(), String> {
        self.sym("ferra_macos_entry_arm64");
        self.store_quad("ferra_argc", X0)?;
        self.store_quad("ferra_argv", X1)?;
        self.bl_code("ferra_init_args")?;
        // v4.0: fill the `dyn Trait` vtables before any user code
        // can coerce a value (§8.2).
        if !prog.dyn_vtables.is_empty() {
            self.bl_code("ferra_dyn_vtables_init")?;
        }
        self.bl_code("main")?;
        self.bl_code("ferra_exit")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// Run the real IR pipeline (parse + typecheck + borrowcheck +
    /// lower) on a fixture, emit ARM64 code for it, and write the
    /// code bytes to `target/arm64_<name>.bin` for the capstone
    /// sweep (`tools/verify_arm64_code.py`).
    fn emit_fixture(path: &str) -> Arm64Output {
        let prog = crate::parse_and_check(path).unwrap();
        let ir_prog = crate::ir::lower(&prog).unwrap();
        let out = emit_arm64_program(&ir_prog).unwrap();
        let name = Path::new(path).file_stem().unwrap().to_string_lossy();
        let bin = format!("target/arm64_{name}.bin");
        std::fs::write(&bin, &out.code).unwrap();
        out
    }

    /// Structural invariants every emitted program must satisfy.
    fn assert_linked(out: &Arm64Output) {
        assert!(!out.code.is_empty(), "empty code");
        assert_eq!(out.code.len() % 4, 0, "code is not a whole number of words");
        assert!(
            out.fixups.iter().all(|f| f.resolved),
            "unresolved fixups remain"
        );
        assert!(out.symbols.contains_key("ferra_macos_entry_arm64"));
        assert!(out.symbols.contains_key("main"));
        assert_eq!(out.imports.len(), MAC64_IMPORTS.len());
        assert_eq!(out.imports, MAC64_IMPORTS);
        assert_eq!(out.data_quads.len(), MAC64_DATA_QUADS.len());
        // The writable tail (allocator v2) is the 5200-byte
        // rodata tail, entries in order at their sizes.
        let mut expect = out.rodata.len() - MAC64_DATA_QUADS_BYTES;
        for (i, (name, off)) in out.data_quads.iter().enumerate() {
            assert_eq!(name, MAC64_DATA_QUADS[i].0);
            assert_eq!(*off as usize, expect);
            expect += MAC64_DATA_QUADS[i].1;
        }
        assert_eq!(expect, out.rodata.len());
        // Provisional layout: code, then 16-aligned stubs, then
        // 16-aligned rodata.
        assert_eq!(out.text_vaddr, MAC64_TEXT_VADDR + MAC64_TEXT_OFF);
        assert_eq!(
            out.stubs_vaddr,
            out.text_vaddr + align16(out.code.len()) as u64
        );
        assert_eq!(
            out.rodata_vaddr,
            out.text_vaddr
                + align16(align16(out.code.len()) + MAC64_IMPORTS.len() * MAC64_STUB_SIZE)
                    as u64
        );
        // Rodata always carries the shared literals.
        assert!(contains(&out.rodata, b"true"));
        assert!(contains(&out.rodata, b"error: division by zero\n"));
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn fib() {
        let out = emit_fixture("tests/fib.fer");
        assert_linked(&out);
        assert!(out.symbols.contains_key("ferra_alloc"));
        assert!(out.symbols.contains_key("ferra_write_i64"));
    }

    #[test]
    fn alloc_lock() {
        // The allocator lock word is in the writable tail,
        // and both `ferra_alloc` and `ferra_free` carry the
        // LDAXR/STXR acquire loop plus the STLR release (exact
        // encoder words — see `enc_ldaxr` / `enc_stxr` /
        // `enc_stlr` / `enc_yield` in `src/arm64.rs`).
        let out = emit_fixture("tests/fib.fer");
        assert_linked(&out);
        assert!(out.data.contains_key("ferra_alloc_lock"));
        assert_eq!(
            out.data_quads.last().unwrap().0,
            "ferra_q_bytes",
            "ferra_q_bytes is not the last writable-tail entry"
        );
        let words = |start: usize, end: usize| -> Vec<u32> {
            out.code[start..end]
                .chunks_exact(4)
                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect()
        };
        let has_lock = |ws: &[u32]| {
            ws.contains(&crate::arm64::enc_ldaxr(11, 9))
                && ws.contains(&crate::arm64::enc_stxr(12, 10, 9))
                && ws.contains(&crate::arm64::enc_stlr(31, 9))
                && ws.contains(&crate::arm64::enc_yield())
        };
        // `emit_runtime` emits alloc, then free, then realloc.
        let alloc = out.symbols["ferra_alloc"];
        let free = out.symbols["ferra_free"];
        let realloc = out.symbols["ferra_realloc"];
        assert!(has_lock(&words(alloc, free)), "ferra_alloc has no allocator lock");
        assert!(has_lock(&words(free, realloc)), "ferra_free has no allocator lock");
    }

    #[test]
    fn hello() {
        let out = emit_fixture("examples/hello.fer");
        assert_linked(&out);
        assert!(contains(&out.rodata, b"hello, ferra"));
    }

    #[test]
    fn wc() {
        let out = emit_fixture("examples/wc.fer");
        assert_linked(&out);
        assert!(out.symbols.contains_key("ferra_read_to_string"));
    }

    #[test]
    fn threads_spawn() {
        let out = emit_fixture("tests/threads_spawn.fer");
        assert_linked(&out);
        assert!(out.symbols.contains_key("ferra_thread_spawn"));
        assert!(out.symbols.contains_key("ferra_thread_join"));
        assert!(out.symbols.contains_key("ferra_thread_trampoline"));
    }

    #[test]
    fn channels_mpsc() {
        let out = emit_fixture("tests/channels_mpsc.fer");
        assert_linked(&out);
        assert!(out.symbols.contains_key("ferra_channel_new"));
        assert!(out.symbols.contains_key("ferra_channel_send"));
        assert!(out.symbols.contains_key("ferra_channel_recv"));
    }

    #[test]
    fn floats() {
        let out = emit_fixture("tests/floats.fer");
        assert_linked(&out);
    }

    #[test]
    fn structs() {
        let out = emit_fixture("tests/structs.fer");
        assert_linked(&out);
    }

    #[test]
    fn heap_string() {
        let out = emit_fixture("tests/heap_string.fer");
        assert_linked(&out);
        assert!(out.symbols.contains_key("ferra_string_from"));
        assert!(out.symbols.contains_key("ferra_drop_string"));
    }

    #[test]
    fn heap_vec() {
        let out = emit_fixture("tests/heap_vec.fer");
        assert_linked(&out);
        assert!(out.symbols.contains_key("ferra_vec_new"));
        assert!(out.symbols.contains_key("ferra_vec_push"));
    }

    #[test]
    fn string_methods() {
        let out = emit_fixture("tests/string_methods.fer");
        assert_linked(&out);
        assert!(out.symbols.contains_key("ferra_str_concat"));
    }

    #[test]
    fn hashmap() {
        let out = emit_fixture("tests/hashmap.fer");
        assert_linked(&out);
    }

    #[test]
    fn tuples() {
        let out = emit_fixture("tests/tuples.fer");
        assert_linked(&out);
    }

    #[test]
    fn net_program_is_rejected() {
        let prog = IrProgram {
            fns: vec![crate::ir::IrFn {
                name: "main".to_string(),
                params: vec![],
                param_temps: vec![],
                ret_ptr_temp: None,
                ret: crate::ir::IrTy::Unit,
                instrs: vec![IrInstr::Call {
                    dest: None,
                    name: "ferra_net_connect".to_string(),
                    args: vec![],
                }],
                ntemps: 0,
                multi: vec![],
            }],
            strings: vec![],
            dyn_vtables: vec![],
        };
        let err = emit_arm64_program(&prog).unwrap_err();
        assert!(err.contains("std::net"), "unexpected error: {err}");
    }
}
