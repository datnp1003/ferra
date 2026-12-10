// AArch64 (ARM64) instruction encoder — macOS aarch64 target.
//
// Pure encoder: it knows nothing about the IR, the emitter that will
// use it (phase 3), or the Mach-O writer. Every instruction is one

// Dead code is expected until phase 4 wires the phase-3 emitter
// (`src/arm64_emit.rs`) into a CLI target: the encoder is public
// API for that emitter, and the emitter itself has no caller yet,
// so the whole graph reads as dead in the non-test build. Remove
// this allow once phase 4 lands.
#![allow(dead_code)]
// 32-bit word, emitted little-endian. Encoding forms follow
// docs/design/WINDOWS-MACOS.md §2.6.3; the bit layouts there are the contract.
// Where a table entry in §2.6.3 disagrees with its own capstone-
// verified example word, the example word wins and the discrepancy
// is flagged in a comment at the site (see `enc_fcmp`,
// `enc_ldr_literal`, `enc_sbfm`/`enc_ubfm`).
//
// Conventions (mirroring the x86-64 `Emitter` in `elf.rs`):
// - `enc_*` free functions build one 32-bit word. Functions whose
//   inputs can be out of range return `Result<u32, String>`;
//   register-only forms return a plain `u32` and assert the
//   register number is < 32.
// - `Arm64Emitter` appends words to a `Vec<u8>` (`word()` is the
//   analogue of `Emitter::u32()`); `emit_*` methods are thin
//   wrappers over the `enc_*` functions. `patch_u32` overwrites a
//   word in place, for the branch fixups phase 3 will need.
// - No `SVC`: Ferra makes no raw syscalls on macOS, it calls
//   libSystem only (docs/design/WINDOWS-MACOS.md §2.6.3).
// - Register numbers follow AAPCS64 (§2.6.2): x0–x30, SP = 31,
//   XZR = 31; v0–v31 for FP. `x18` is Apple-reserved and is never
//   allocated by Ferra code, but the encoder itself places no
//   restriction on it — that is the allocator's job.

// ---------- registers (AAPCS64, docs/design/WINDOWS-MACOS.md §2.6.2) ----------

/// General-purpose registers x0–x30.
pub const X0: u8 = 0;
pub const X1: u8 = 1;
pub const X2: u8 = 2;
pub const X3: u8 = 3;
pub const X4: u8 = 4;
pub const X5: u8 = 5;
pub const X6: u8 = 6;
pub const X7: u8 = 7;
pub const X8: u8 = 8;
pub const X9: u8 = 9;
pub const X10: u8 = 10;
pub const X11: u8 = 11;
pub const X12: u8 = 12;
pub const X13: u8 = 13;
pub const X14: u8 = 14;
pub const X15: u8 = 15;
/// Veneer scratch (dyld stubs use it); never hold a live value here.
pub const X16: u8 = 16;
pub const X17: u8 = 17;
/// Apple platform register — never use it, never allocate it.
pub const X18: u8 = 18;
pub const X19: u8 = 19;
pub const X20: u8 = 20;
pub const X21: u8 = 21;
pub const X22: u8 = 22;
pub const X23: u8 = 23;
pub const X24: u8 = 24;
pub const X25: u8 = 25;
pub const X26: u8 = 26;
pub const X27: u8 = 27;
pub const X28: u8 = 28;
/// Frame pointer.
pub const X29: u8 = 29;
/// Link register.
pub const X30: u8 = 30;
/// Stack pointer (register number 31 in the SP context).
pub const SP: u8 = 31;
/// Zero register (register number 31 in the XZR context).
pub const XZR: u8 = 31;
/// 32-bit view of SP.
pub const WSP: u8 = 31;
/// 32-bit zero register.
pub const WZR: u8 = 31;

/// FP/SIMD registers v0–v31 (s0–s31 / d0–d31 views).
pub const V0: u8 = 0;
pub const V1: u8 = 1;
pub const V2: u8 = 2;
pub const V3: u8 = 3;
pub const V4: u8 = 4;
pub const V5: u8 = 5;
pub const V6: u8 = 6;
pub const V7: u8 = 7;
pub const V8: u8 = 8;
pub const V9: u8 = 9;
pub const V10: u8 = 10;
pub const V11: u8 = 11;
pub const V12: u8 = 12;
pub const V13: u8 = 13;
pub const V14: u8 = 14;
pub const V15: u8 = 15;
pub const V16: u8 = 16;
pub const V17: u8 = 17;
pub const V18: u8 = 18;
pub const V19: u8 = 19;
pub const V20: u8 = 20;
pub const V21: u8 = 21;
pub const V22: u8 = 22;
pub const V23: u8 = 23;
pub const V24: u8 = 24;
pub const V25: u8 = 25;
pub const V26: u8 = 26;
pub const V27: u8 = 27;
pub const V28: u8 = 28;
pub const V29: u8 = 29;
pub const V30: u8 = 30;
pub const V31: u8 = 31;

// ---------- small enums ----------

/// Condition codes for `B.cond` / `CSEL` (bits 3–0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Cond {
    Eq = 0b0000,
    Ne = 0b0001,
    Hs = 0b0010,
    Lo = 0b0011,
    Mi = 0b0100,
    Pl = 0b0101,
    Vs = 0b0110,
    Vc = 0b0111,
    Hi = 0b1000,
    Ls = 0b1001,
    Ge = 0b1010,
    Lt = 0b1011,
    Gt = 0b1100,
    Le = 0b1101,
    /// Always — equivalent to `B`; prefer `B`.
    Al = 0b1110,
}

/// Shift kinds for shifted-register forms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Shift {
    Lsl = 0b00,
    Lsr = 0b01,
    Asr = 0b10,
    Ror = 0b11,
}

/// Access size for loads/stores (`size` field, bits 31–30).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum MemSize {
    /// 8-bit (`LDRB`/`STRB`).
    B8 = 0b00,
    /// 16-bit (`LDRH`/`STRH`).
    H16 = 0b01,
    /// 32-bit (`LDR`/`STR` on a `w` register).
    W32 = 0b10,
    /// 64-bit (`LDR`/`STR` on an `x` register).
    X64 = 0b11,
}

impl MemSize {
    /// Access size in bytes (1, 2, 4, 8).
    pub fn bytes(self) -> u32 {
        1 << (self as u32)
    }
}

/// Addressing mode for load/store pair (`LDP`/`STP`), bits 24–23.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum PairMode {
    /// Signed offset, no writeback (`[Rn, #imm]`).
    Signed = 0b10,
    /// Pre-index, writeback (`[Rn, #imm]!`).
    Pre = 0b11,
    /// Post-index, writeback (`[Rn], #imm`).
    Post = 0b01,
}

/// Addressing mode for single load/store (bits 11–10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum IndexMode {
    /// Unscaled signed offset (`LDUR`/`STUR`, imm9 -256..255).
    Unscaled = 0b00,
    /// Post-index (`[Rn], #imm`).
    Post = 0b01,
    /// Unprivileged access (`LDTR`/`STTR` — not used by Ferra).
    Unprivileged = 0b10,
    /// Pre-index (`[Rn, #imm]!`).
    Pre = 0b11,
}

// ---------- emitter ----------

/// A `u32`-word emitter: appends one little-endian 32-bit word per
/// instruction to an internal byte buffer.
#[derive(Debug, Default)]
pub struct Arm64Emitter {
    /// Emitted bytes (little-endian words).
    pub buf: Vec<u8>,
}

impl Arm64Emitter {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Current length in bytes (always a multiple of 4).
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// The emitted bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.buf
    }

    /// Append one 32-bit word, little-endian (the analogue of
    /// `Emitter::u32()` in `elf.rs`).
    pub fn word(&mut self, w: u32) {
        self.buf.extend_from_slice(&w.to_le_bytes());
    }

    /// Append raw bytes (for literal-pool words, which are data,
    /// not instructions — e.g. the `__stub_helper` entry's
    /// lazy-bind offset word).
    pub fn bytes_raw(&mut self, bs: &[u8]) {
        self.buf.extend_from_slice(bs);
    }

    /// Overwrite the word at `offset` in place (branch-fixup use).
    pub fn patch(&mut self, offset: usize, w: u32) {
        patch_u32(&mut self.buf, offset, w);
    }

    /// Read back the word at `offset`.
    pub fn word_at(&self, offset: usize) -> u32 {
        u32::from_le_bytes([
            self.buf[offset],
            self.buf[offset + 1],
            self.buf[offset + 2],
            self.buf[offset + 3],
        ])
    }
}

/// Overwrite the 32-bit little-endian word at `offset` in `buf`.
/// Panics if the word would run past the end of the buffer.
pub fn patch_u32(buf: &mut [u8], offset: usize, word: u32) {
    assert!(offset + 4 <= buf.len(), "patch_u32: offset out of range");
    buf[offset..offset + 4].copy_from_slice(&word.to_le_bytes());
}

// ---------- internal helpers ----------

fn reg(r: u8) -> u32 {
    assert!(r < 32, "register number out of range: {r}");
    r as u32
}

fn imm12_range(imm: u32) -> Result<u32, String> {
    if imm > 4095 {
        Err(format!("immediate {imm} out of range for imm12 (0..4095)"))
    } else {
        Ok(imm)
    }
}

/// Check a byte offset is a multiple of 4 and fits a signed
/// N-bit word offset (branch-style fixups). Returns the word
/// offset on success.
fn word_offset(offset: i64, bits: u32, what: &str) -> Result<i32, String> {
    if offset % 4 != 0 {
        return Err(format!("{what}: offset {offset} is not a multiple of 4"));
    }
    let words = offset / 4;
    let min = -(1i64 << (bits - 1));
    let max = (1i64 << (bits - 1)) - 1;
    if words < min || words > max {
        return Err(format!(
            "{what}: offset {offset} out of range (+/-{} bytes)",
            (1i64 << (bits - 1)) * 4
        ));
    }
    Ok(words as i32)
}

// ---------- logical immediates (DecodeBitMasks) ----------

/// Encode a bitmask as an AArch64 logical immediate.
///
/// Returns `(N, immr, imms)` per `DecodeBitMasks(N, imms, immr)`.
/// Only a run of `1` bits, repeated at a power-of-two element size
/// and possibly rotated, is representable. All-zeros and all-ones
/// are **not** representable — returns `None`, and the caller falls
/// back to a `MOVZ`/`MOVK` sequence (docs/design/WINDOWS-MACOS.md §2.6.3).
pub fn encode_logical_imm(value: u64, sf64: bool) -> Option<(u32, u32, u32)> {
    let width: u32 = if sf64 { 64 } else { 32 };
    let mask: u64 = if sf64 { u64::MAX } else { 0xFFFF_FFFF };
    let v = value & mask;
    if v == 0 || v == mask {
        return None;
    }
    // Smallest element size e in {2,4,8,16,32,64} (<= width) such
    // that v is a repetition of its low-e-bit pattern.
    let mut elem_size: u32 = 0;
    let mut elem: u64 = 0;
    for e in [2u32, 4, 8, 16, 32, 64] {
        if e > width {
            break;
        }
        let emask: u64 = if e == 64 { u64::MAX } else { (1u64 << e) - 1 };
        let low = v & emask;
        if low == 0 {
            continue;
        }
        // Replicate `low` across `width` bits and compare.
        let mut rep: u64 = 0;
        let mut shift = 0;
        while shift < width {
            rep |= low << shift;
            shift += e;
        }
        if rep == v {
            elem_size = e;
            elem = low;
            break;
        }
    }
    if elem_size == 0 {
        return None;
    }
    // The element must be a single circular run of 1 bits.
    let ones = elem.count_ones();
    if ones == 0 || ones == elem_size {
        return None;
    }
    let ones_mask: u64 = if ones == 64 {
        u64::MAX
    } else {
        (1u64 << ones) - 1
    };
    let mut immr: u32 = 0;
    let mut found = false;
    for r in 0..elem_size {
        // ROR(ones_mask, r) within elem_size bits.
        let rot = if r == 0 {
            ones_mask
        } else {
            let emask: u64 = if elem_size == 64 {
                u64::MAX
            } else {
                (1u64 << elem_size) - 1
            };
            ((ones_mask >> r) | (ones_mask << (elem_size - r))) & emask
        };
        if rot == elem {
            immr = r;
            found = true;
            break;
        }
    }
    if !found {
        return None;
    }
    // DecodeBitMasks: imms = (~(2*esize-1) & 0x3f) | (ones-1);
    // bit len=log2(esize) of imms is 0, bits above it are 1, and
    // the low len bits hold ones-1. N = 1 for a 64-bit element
    // size, else 0.
    let imms = (!(elem_size * 2 - 1) & 0x3f) | (ones - 1);
    let n: u32 = if sf64 && elem_size == 64 { 1 } else { 0 };
    Some((n, immr, imms))
}

/// Shared core of AND/ORR/EOR/ANDS (immediate).
fn enc_logical_imm(sf64: bool, opc: u32, rd: u8, rn: u8, value: u64) -> Result<u32, String> {
    let (n, immr, imms) = encode_logical_imm(value, sf64).ok_or_else(|| {
        format!("logical immediate 0x{value:x} is not representable as immr/imms")
    })?;
    Ok(((sf64 as u32) << 31)
        | (opc << 29)
        | (0b100100 << 23)
        | (n << 22)
        | (immr << 16)
        | (imms << 10)
        | (reg(rn) << 5)
        | reg(rd))
}

// ---------- data-processing, immediate ----------

/// `ADD (imm)`: `sf op S 100010 sh imm12 Rn Rd` (§2.6.3).
/// `imm12` is 0–4095; `shift12` selects `#imm` (false) or
/// `#imm LSL #12` (true).
pub fn enc_add_sub_imm(
    sf64: bool,
    is_sub: bool,
    set_flags: bool,
    rd: u8,
    rn: u8,
    imm12: u32,
    shift12: bool,
) -> Result<u32, String> {
    let imm12 = imm12_range(imm12)?;
    Ok(((sf64 as u32) << 31)
        | ((is_sub as u32) << 30)
        | ((set_flags as u32) << 29)
        | (0b100010 << 23)
        | ((shift12 as u32) << 22)
        | (imm12 << 10)
        | (reg(rn) << 5)
        | reg(rd))
}

/// `add rd, rn, #imm12` (64- or 32-bit by `sf64`).
pub fn enc_add_imm(sf64: bool, rd: u8, rn: u8, imm12: u32, shift12: bool) -> Result<u32, String> {
    enc_add_sub_imm(sf64, false, false, rd, rn, imm12, shift12)
}

/// `sub rd, rn, #imm12`.
pub fn enc_sub_imm(sf64: bool, rd: u8, rn: u8, imm12: u32, shift12: bool) -> Result<u32, String> {
    enc_add_sub_imm(sf64, true, false, rd, rn, imm12, shift12)
}

/// `adds rd, rn, #imm12` (sets flags).
pub fn enc_adds_imm(sf64: bool, rd: u8, rn: u8, imm12: u32, shift12: bool) -> Result<u32, String> {
    enc_add_sub_imm(sf64, false, true, rd, rn, imm12, shift12)
}

/// `subs rd, rn, #imm12` (sets flags).
pub fn enc_subs_imm(sf64: bool, rd: u8, rn: u8, imm12: u32, shift12: bool) -> Result<u32, String> {
    enc_add_sub_imm(sf64, true, true, rd, rn, imm12, shift12)
}

/// `cmp rn, #imm12` (alias of `SUBS` with `Rd=31`).
pub fn enc_cmp_imm(sf64: bool, rn: u8, imm12: u32, shift12: bool) -> Result<u32, String> {
    enc_add_sub_imm(sf64, true, true, XZR, rn, imm12, shift12)
}

/// `cmn rn, #imm12` (alias of `ADDS` with `Rd=31`).
pub fn enc_cmn_imm(sf64: bool, rn: u8, imm12: u32, shift12: bool) -> Result<u32, String> {
    enc_add_sub_imm(sf64, false, true, XZR, rn, imm12, shift12)
}

/// `MOVZ` / `MOVK` / `MOVN` shared core: `sf opc 100101 hw imm16 Rd`.
/// `opc`: 0 = MOVN, 2 = MOVZ, 3 = MOVK. `shift` is 0/16/32/48
/// (64-bit) or 0/16 (32-bit); `hw` = shift/16 (bits 22–21).
pub fn enc_movw(sf64: bool, opc: u32, rd: u8, imm16: u16, shift: u32) -> Result<u32, String> {
    if shift % 16 != 0 || shift > if sf64 { 48 } else { 16 } {
        return Err(format!("movw shift {shift} invalid (must be 0/16/32/48)"));
    }
    let hw = shift / 16;
    Ok(((sf64 as u32) << 31)
        | (opc << 29)
        | (0b100101 << 23)
        | (hw << 21)
        | ((imm16 as u32) << 5)
        | reg(rd))
}

/// `movz rd, #imm16, lsl #shift`.
pub fn enc_movz(sf64: bool, rd: u8, imm16: u16, shift: u32) -> Result<u32, String> {
    enc_movw(sf64, 0b10, rd, imm16, shift)
}

/// `movk rd, #imm16, lsl #shift`.
pub fn enc_movk(sf64: bool, rd: u8, imm16: u16, shift: u32) -> Result<u32, String> {
    enc_movw(sf64, 0b11, rd, imm16, shift)
}

/// `movn rd, #imm16, lsl #shift`.
pub fn enc_movn(sf64: bool, rd: u8, imm16: u16, shift: u32) -> Result<u32, String> {
    enc_movw(sf64, 0b00, rd, imm16, shift)
}

/// Build any 64-bit constant in `rd` with one `MOVZ` (lowest
/// nonzero 16-bit chunk, or `MOVZ #0` if all chunks are zero)
/// followed by `MOVK` for each remaining nonzero chunk — up to
/// 4 instructions. There is no `movabs` on AArch64 (§2.6.3).
pub fn mov_imm64_words(rd: u8, value: u64) -> Vec<u32> {
    let chunks = [
        (value & 0xFFFF) as u16,
        ((value >> 16) & 0xFFFF) as u16,
        ((value >> 32) & 0xFFFF) as u16,
        ((value >> 48) & 0xFFFF) as u16,
    ];
    let mut words = Vec::new();
    // First MOVZ: lowest nonzero chunk, else chunk 0 with #0.
    let first = chunks.iter().position(|&c| c != 0).unwrap_or(0);
    words.push(enc_movz(true, rd, chunks[first], (first as u32) * 16).unwrap());
    for (i, &c) in chunks.iter().enumerate() {
        if i != first && c != 0 {
            words.push(enc_movk(true, rd, c, (i as u32) * 16).unwrap());
        }
    }
    words
}

/// Build any 32-bit constant in `rd` (a `w` register) with one
/// `MOVZ` + `MOVK` as needed (at most 2 instructions).
pub fn mov_imm32_words(rd: u8, value: u32) -> Vec<u32> {
    let chunks = [(value & 0xFFFF) as u16, ((value >> 16) & 0xFFFF) as u16];
    let mut words = Vec::new();
    let first = chunks.iter().position(|&c| c != 0).unwrap_or(0);
    words.push(enc_movz(false, rd, chunks[first], (first as u32) * 16).unwrap());
    for (i, &c) in chunks.iter().enumerate() {
        if i != first && c != 0 {
            words.push(enc_movk(false, rd, c, (i as u32) * 16).unwrap());
        }
    }
    words
}

/// `and rd, rn, #imm` (logical immediate; `None` if the mask is
/// not representable — see `encode_logical_imm`).
pub fn enc_and_imm(sf64: bool, rd: u8, rn: u8, value: u64) -> Result<u32, String> {
    enc_logical_imm(sf64, 0b00, rd, rn, value)
}

/// `orr rd, rn, #imm`.
pub fn enc_orr_imm(sf64: bool, rd: u8, rn: u8, value: u64) -> Result<u32, String> {
    enc_logical_imm(sf64, 0b01, rd, rn, value)
}

/// `eor rd, rn, #imm`.
pub fn enc_eor_imm(sf64: bool, rd: u8, rn: u8, value: u64) -> Result<u32, String> {
    enc_logical_imm(sf64, 0b10, rd, rn, value)
}

/// `ands rd, rn, #imm` (sets flags).
pub fn enc_ands_imm(sf64: bool, rd: u8, rn: u8, value: u64) -> Result<u32, String> {
    enc_logical_imm(sf64, 0b11, rd, rn, value)
}

/// `tst rn, #imm` (alias of `ANDS` with `Rd=31`).
pub fn enc_tst_imm(sf64: bool, rn: u8, value: u64) -> Result<u32, String> {
    enc_logical_imm(sf64, 0b11, XZR, rn, value)
}

// ---------- data-processing, register ----------

/// `ADD`/`SUB` (shifted register) shared core:
/// `sf op S 0 1011 shift 0 Rm imm6 Rn Rd`.
pub fn enc_add_sub_reg(
    sf64: bool,
    is_sub: bool,
    set_flags: bool,
    rd: u8,
    rn: u8,
    rm: u8,
    shift: Shift,
    imm6: u32,
) -> Result<u32, String> {
    if imm6 > 63 {
        return Err(format!("shift amount {imm6} out of range (0..63)"));
    }
    Ok(((sf64 as u32) << 31)
        | ((is_sub as u32) << 30)
        | ((set_flags as u32) << 29)
        | (0b01011 << 24)
        | ((shift as u32) << 22)
        | (reg(rm) << 16)
        | (imm6 << 10)
        | (reg(rn) << 5)
        | reg(rd))
}

/// `add rd, rn, rm` (optionally shifted: `shift`/`imm6`).
pub fn enc_add_reg(
    sf64: bool,
    rd: u8,
    rn: u8,
    rm: u8,
    shift: Shift,
    imm6: u32,
) -> Result<u32, String> {
    enc_add_sub_reg(sf64, false, false, rd, rn, rm, shift, imm6)
}

/// `sub rd, rn, rm` (optionally shifted).
pub fn enc_sub_reg(
    sf64: bool,
    rd: u8,
    rn: u8,
    rm: u8,
    shift: Shift,
    imm6: u32,
) -> Result<u32, String> {
    enc_add_sub_reg(sf64, true, false, rd, rn, rm, shift, imm6)
}

/// `adds rd, rn, rm` (sets flags).
pub fn enc_adds_reg(
    sf64: bool,
    rd: u8,
    rn: u8,
    rm: u8,
    shift: Shift,
    imm6: u32,
) -> Result<u32, String> {
    enc_add_sub_reg(sf64, false, true, rd, rn, rm, shift, imm6)
}

/// `subs rd, rn, rm` (sets flags).
pub fn enc_subs_reg(
    sf64: bool,
    rd: u8,
    rn: u8,
    rm: u8,
    shift: Shift,
    imm6: u32,
) -> Result<u32, String> {
    enc_add_sub_reg(sf64, true, true, rd, rn, rm, shift, imm6)
}

/// `cmp rn, rm` (alias of `SUBS` with `Rd=31`).
pub fn enc_cmp_reg(sf64: bool, rn: u8, rm: u8, shift: Shift, imm6: u32) -> Result<u32, String> {
    enc_add_sub_reg(sf64, true, true, XZR, rn, rm, shift, imm6)
}

/// `cmn rn, rm` (alias of `ADDS` with `Rd=31`).
pub fn enc_cmn_reg(sf64: bool, rn: u8, rm: u8, shift: Shift, imm6: u32) -> Result<u32, String> {
    enc_add_sub_reg(sf64, false, true, XZR, rn, rm, shift, imm6)
}

/// `neg rd, rm` (alias of `SUB` with `Rn=31` / XZR).
pub fn enc_neg(sf64: bool, rd: u8, rm: u8) -> u32 {
    enc_add_sub_reg(sf64, true, false, rd, XZR, rm, Shift::Lsl, 0).unwrap()
}

/// `AND`/`ORR`/`EOR`/`ANDS` (shifted register) shared core:
/// `sf opc 0 1010 shift 0 Rm imm6 Rn Rd` (bit 21 `N` = 0).
pub fn enc_logical_reg(
    sf64: bool,
    opc: u32,
    rd: u8,
    rn: u8,
    rm: u8,
    shift: Shift,
    imm6: u32,
) -> Result<u32, String> {
    if imm6 > 63 {
        return Err(format!("shift amount {imm6} out of range (0..63)"));
    }
    Ok(((sf64 as u32) << 31)
        | (opc << 29)
        | (0b01010 << 24)
        | ((shift as u32) << 22)
        | (reg(rm) << 16)
        | (imm6 << 10)
        | (reg(rn) << 5)
        | reg(rd))
}

/// `and rd, rn, rm` (optionally shifted).
pub fn enc_and_reg(
    sf64: bool,
    rd: u8,
    rn: u8,
    rm: u8,
    shift: Shift,
    imm6: u32,
) -> Result<u32, String> {
    enc_logical_reg(sf64, 0b00, rd, rn, rm, shift, imm6)
}

/// `orr rd, rn, rm` (optionally shifted).
pub fn enc_orr_reg(
    sf64: bool,
    rd: u8,
    rn: u8,
    rm: u8,
    shift: Shift,
    imm6: u32,
) -> Result<u32, String> {
    enc_logical_reg(sf64, 0b01, rd, rn, rm, shift, imm6)
}

/// `eor rd, rn, rm` (optionally shifted).
pub fn enc_eor_reg(
    sf64: bool,
    rd: u8,
    rn: u8,
    rm: u8,
    shift: Shift,
    imm6: u32,
) -> Result<u32, String> {
    enc_logical_reg(sf64, 0b10, rd, rn, rm, shift, imm6)
}

/// `ands rd, rn, rm` (sets flags).
pub fn enc_ands_reg(
    sf64: bool,
    rd: u8,
    rn: u8,
    rm: u8,
    shift: Shift,
    imm6: u32,
) -> Result<u32, String> {
    enc_logical_reg(sf64, 0b11, rd, rn, rm, shift, imm6)
}

/// `mov rd, rm` (alias of `ORR` with `Rn=31` / XZR).
pub fn enc_mov_reg(sf64: bool, rd: u8, rm: u8) -> u32 {
    enc_logical_reg(sf64, 0b01, rd, XZR, rm, Shift::Lsl, 0).unwrap()
}

/// `tst rn, rm` (alias of `ANDS` with `Rd=31`).
pub fn enc_tst_reg(sf64: bool, rn: u8, rm: u8) -> u32 {
    enc_logical_reg(sf64, 0b11, XZR, rn, rm, Shift::Lsl, 0).unwrap()
}

/// `CSEL`/`CSINC`/`CSINV`/`CSNEG` shared core:
/// `sf op1 0 11010100 Rm cond op2 Rn Rd` — the selector is bit 30
/// (`op1`) + bit 10 (`op2`), not bits 30–29 (§2.6.3).
pub fn enc_csel(
    sf64: bool,
    op1: bool,
    op2: bool,
    rd: u8,
    rn: u8,
    rm: u8,
    cond: Cond,
) -> u32 {
    ((sf64 as u32) << 31)
        | ((op1 as u32) << 30)
        | (0b11010100 << 21)
        | (reg(rm) << 16)
        | ((cond as u32) << 12)
        | ((op2 as u32) << 10)
        | (reg(rn) << 5)
        | reg(rd)
}

/// `csel rd, rn, rm, cond`.
pub fn enc_csel_op(sf64: bool, rd: u8, rn: u8, rm: u8, cond: Cond) -> u32 {
    enc_csel(sf64, false, false, rd, rn, rm, cond)
}

/// `csinc rd, rn, rm, cond`.
pub fn enc_csinc(sf64: bool, rd: u8, rn: u8, rm: u8, cond: Cond) -> u32 {
    enc_csel(sf64, false, true, rd, rn, rm, cond)
}

/// `csinv rd, rn, rm, cond`.
pub fn enc_csinv(sf64: bool, rd: u8, rn: u8, rm: u8, cond: Cond) -> u32 {
    enc_csel(sf64, true, false, rd, rn, rm, cond)
}

/// `csneg rd, rn, rm, cond`.
pub fn enc_csneg(sf64: bool, rd: u8, rn: u8, rm: u8, cond: Cond) -> u32 {
    enc_csel(sf64, true, true, rd, rn, rm, cond)
}

/// `MADD`/`MSUB` shared core:
/// `sf 0 0 11011 0 00 Rm o0 Ra Rn Rd` (`o0` = bit 15).
pub fn enc_madd(sf64: bool, is_sub: bool, rd: u8, rn: u8, rm: u8, ra: u8) -> u32 {
    ((sf64 as u32) << 31)
        | (0b11011 << 24)
        | (reg(rm) << 16)
        | ((is_sub as u32) << 15)
        | (reg(ra) << 10)
        | (reg(rn) << 5)
        | reg(rd)
}

/// `madd rd, rn, rm, ra` — `rd = ra + rn * rm`.
pub fn enc_madd_op(sf64: bool, rd: u8, rn: u8, rm: u8, ra: u8) -> u32 {
    enc_madd(sf64, false, rd, rn, rm, ra)
}

/// `msub rd, rn, rm, ra` — `rd = ra - rn * rm`.
pub fn enc_msub(sf64: bool, rd: u8, rn: u8, rm: u8, ra: u8) -> u32 {
    enc_madd(sf64, true, rd, rn, rm, ra)
}

/// `mul rd, rn, rm` (alias of `MADD` with `Ra=31` / XZR).
pub fn enc_mul(sf64: bool, rd: u8, rn: u8, rm: u8) -> u32 {
    enc_madd(sf64, false, rd, rn, rm, XZR)
}

/// `SDIV`/`UDIV` shared core:
/// `sf 0 0 11010110 Rm 00001 o0 Rn Rd` (`o0` = bit 10).
pub fn enc_div(sf64: bool, unsigned: bool, rd: u8, rn: u8, rm: u8) -> u32 {
    ((sf64 as u32) << 31)
        | (0b11010110 << 21)
        | (reg(rm) << 16)
        | (0b00001 << 11)
        | ((!unsigned as u32) << 10)
        | (reg(rn) << 5)
        | reg(rd)
}

/// `sdiv rd, rn, rm`.
pub fn enc_sdiv(sf64: bool, rd: u8, rn: u8, rm: u8) -> u32 {
    enc_div(sf64, false, rd, rn, rm)
}

/// `udiv rd, rn, rm`.
pub fn enc_udiv(sf64: bool, rd: u8, rn: u8, rm: u8) -> u32 {
    enc_div(sf64, true, rd, rn, rm)
}

/// `LSLV`/`LSRV`/`ASRV` shared core (register shifts):
/// `sf 0 0 11010110 Rm 0010 op Rn Rd` (`op` = bits 11–10).
pub fn enc_shift_reg(sf64: bool, op: u32, rd: u8, rn: u8, rm: u8) -> u32 {
    ((sf64 as u32) << 31)
        | (0b11010110 << 21)
        | (reg(rm) << 16)
        | (0b0010 << 12)
        | (op << 10)
        | (reg(rn) << 5)
        | reg(rd)
}

/// `lsl rd, rn, rm` (alias of `LSLV`).
pub fn enc_lsl_reg(sf64: bool, rd: u8, rn: u8, rm: u8) -> u32 {
    enc_shift_reg(sf64, 0b00, rd, rn, rm)
}

/// `lsr rd, rn, rm` (alias of `LSRV`).
pub fn enc_lsr_reg(sf64: bool, rd: u8, rn: u8, rm: u8) -> u32 {
    enc_shift_reg(sf64, 0b01, rd, rn, rm)
}

/// `asr rd, rn, rm` (alias of `ASRV`).
pub fn enc_asr_reg(sf64: bool, rd: u8, rn: u8, rm: u8) -> u32 {
    enc_shift_reg(sf64, 0b10, rd, rn, rm)
}

/// `SBFM` / `UBFM` shared core.
///
/// NOTE — §2.6.3 table error: the layout string there reads
/// `sf opc 100100 N immr imms Rn Rd`, but the bitfield class is
/// `100110` (bits 28–23), not `100100` (the logical-immediate
/// class). The table's own bases (`0x93000000` SBFM,
/// `0xD3000000` UBFM) and example words (e.g. `sxtw x0, w1` =
/// `0x93407C20`) use `100110`, and capstone confirms them — so
/// this encoder uses `100110`.
pub fn enc_bitfield(sf64: bool, opc: u32, rd: u8, rn: u8, immr: u32, imms: u32) -> Result<u32, String> {
    if immr > 63 || imms > 63 {
        return Err(format!("bitfield immr/imms out of range: {immr}/{imms}"));
    }
    Ok(((sf64 as u32) << 31)
        | (opc << 29)
        | (0b100110 << 23)
        | ((sf64 as u32) << 22)
        | (immr << 16)
        | (imms << 10)
        | (reg(rn) << 5)
        | reg(rd))
}

/// `sbfm rd, rn, #immr, #imms` (`opc=00`).
pub fn enc_sbfm(sf64: bool, rd: u8, rn: u8, immr: u32, imms: u32) -> Result<u32, String> {
    enc_bitfield(sf64, 0b00, rd, rn, immr, imms)
}

/// `ubfm rd, rn, #immr, #imms` (`opc=10`).
pub fn enc_ubfm(sf64: bool, rd: u8, rn: u8, immr: u32, imms: u32) -> Result<u32, String> {
    enc_bitfield(sf64, 0b10, rd, rn, immr, imms)
}

/// `sxtb rd, rn` — sign-extend a byte (SBFM `immr=0, imms=7`).
pub fn enc_sxtb(sf64: bool, rd: u8, rn: u8) -> u32 {
    enc_sbfm(sf64, rd, rn, 0, 7).unwrap()
}

/// `sxth rd, rn` — sign-extend a halfword (`imms=15`).
pub fn enc_sxth(sf64: bool, rd: u8, rn: u8) -> u32 {
    enc_sbfm(sf64, rd, rn, 0, 15).unwrap()
}

/// `sxtw rd, rn` — sign-extend a word (`imms=31`).
pub fn enc_sxtw(rd: u8, rn: u8) -> u32 {
    enc_sbfm(true, rd, rn, 0, 31).unwrap()
}

/// `uxtb rd, rn` — zero-extend a byte (UBFM `immr=0, imms=7`).
pub fn enc_uxtb(sf64: bool, rd: u8, rn: u8) -> u32 {
    enc_ubfm(sf64, rd, rn, 0, 7).unwrap()
}

/// `uxth rd, rn` — zero-extend a halfword (`imms=15`).
pub fn enc_uxth(sf64: bool, rd: u8, rn: u8) -> u32 {
    enc_ubfm(sf64, rd, rn, 0, 15).unwrap()
}

/// `lsl rd, rn, #shift` (immediate alias of `UBFM`).
/// Element size is 64 (`sf64`) or 32.
pub fn enc_lsl_imm(sf64: bool, rd: u8, rn: u8, shift: u32) -> Result<u32, String> {
    let width: u32 = if sf64 { 64 } else { 32 };
    if shift >= width {
        return Err(format!("lsl shift {shift} out of range for {width}-bit"));
    }
    enc_ubfm(sf64, rd, rn, (width - shift) % width, width - 1 - shift)
}

/// `lsr rd, rn, #shift` (immediate alias of `UBFM`).
pub fn enc_lsr_imm(sf64: bool, rd: u8, rn: u8, shift: u32) -> Result<u32, String> {
    let width: u32 = if sf64 { 64 } else { 32 };
    if shift >= width {
        return Err(format!("lsr shift {shift} out of range for {width}-bit"));
    }
    enc_ubfm(sf64, rd, rn, shift, width - 1)
}

/// `asr rd, rn, #shift` (immediate alias of `SBFM`).
pub fn enc_asr_imm(sf64: bool, rd: u8, rn: u8, shift: u32) -> Result<u32, String> {
    let width: u32 = if sf64 { 64 } else { 32 };
    if shift >= width {
        return Err(format!("asr shift {shift} out of range for {width}-bit"));
    }
    enc_sbfm(sf64, rd, rn, shift, width - 1)
}

// ---------- loads and stores ----------

/// `opc` field (bits 23–22) of the load/store classes:
/// 00 = store, 01 = load, 10 = load-signed (LDRSW).
const OPC_STR: u32 = 0b00;
const OPC_LDR: u32 = 0b01;
const OPC_LDRSW: u32 = 0b10;

/// `LDR`/`STR` (unsigned offset) shared core:
/// `size 111 0 01 opc imm12 Rn Rt`; `imm12` is scaled by the
/// access size, so a 64-bit access reaches `[Rn, #0]`–`[Rn,
/// #32760]` in steps of 8 (§2.6.3).
pub fn enc_ldst_uoff(
    size: MemSize,
    opc: u32,
    rt: u8,
    rn: u8,
    byte_offset: u32,
) -> Result<u32, String> {
    let scale = size.bytes();
    if byte_offset % scale != 0 {
        return Err(format!(
            "unsigned offset {byte_offset} is not a multiple of {scale}"
        ));
    }
    let imm12 = byte_offset / scale;
    if imm12 > 4095 {
        return Err(format!("unsigned offset {byte_offset} out of range (max {})", 4095 * scale));
    }
    Ok(((size as u32) << 30)
        | (0b111 << 27)
        | (0b01 << 24)
        | (opc << 22)
        | (imm12 << 10)
        | (reg(rn) << 5)
        | reg(rt))
}

/// `ldr rt, [rn, #byte_offset]` (unsigned offset).
pub fn enc_ldr_uoff(size: MemSize, rt: u8, rn: u8, byte_offset: u32) -> Result<u32, String> {
    enc_ldst_uoff(size, OPC_LDR, rt, rn, byte_offset)
}

/// `str rt, [rn, #byte_offset]` (unsigned offset).
pub fn enc_str_uoff(size: MemSize, rt: u8, rn: u8, byte_offset: u32) -> Result<u32, String> {
    enc_ldst_uoff(size, OPC_STR, rt, rn, byte_offset)
}

/// `ldrb w-rt, [rn, #byte_offset]`.
pub fn enc_ldrb(rt: u8, rn: u8, byte_offset: u32) -> Result<u32, String> {
    enc_ldst_uoff(MemSize::B8, OPC_LDR, rt, rn, byte_offset)
}

/// `strb w-rt, [rn, #byte_offset]`.
pub fn enc_strb(rt: u8, rn: u8, byte_offset: u32) -> Result<u32, String> {
    enc_ldst_uoff(MemSize::B8, OPC_STR, rt, rn, byte_offset)
}

/// `ldrh w-rt, [rn, #byte_offset]` (offset must be even).
pub fn enc_ldrh(rt: u8, rn: u8, byte_offset: u32) -> Result<u32, String> {
    enc_ldst_uoff(MemSize::H16, OPC_LDR, rt, rn, byte_offset)
}

/// `strh w-rt, [rn, #byte_offset]` (offset must be even).
pub fn enc_strh(rt: u8, rn: u8, byte_offset: u32) -> Result<u32, String> {
    enc_ldst_uoff(MemSize::H16, OPC_STR, rt, rn, byte_offset)
}

/// `ldrsw x-rt, [rn, #byte_offset]` (offset must be a multiple
/// of 4; sign-extends the 32-bit load into the 64-bit register).
pub fn enc_ldrsw(rt: u8, rn: u8, byte_offset: u32) -> Result<u32, String> {
    enc_ldst_uoff(MemSize::W32, OPC_LDRSW, rt, rn, byte_offset)
}

/// `LDR`/`STR` indexed/unscaled shared core:
/// `size 111 0 00 opc imm9 mode Rn Rt`; `imm9` is a signed
/// unscaled offset (-256..255).
pub fn enc_ldst_indexed(
    size: MemSize,
    opc: u32,
    rt: u8,
    rn: u8,
    imm9: i32,
    mode: IndexMode,
) -> Result<u32, String> {
    if !(-256..=255).contains(&imm9) {
        return Err(format!("indexed offset {imm9} out of range (-256..255)"));
    }
    Ok(((size as u32) << 30)
        | (0b111 << 27)
        | (opc << 22)
        | (((imm9 as u32) & 0x1FF) << 12)
        | ((mode as u32) << 10)
        | (reg(rn) << 5)
        | reg(rt))
}

/// `ldur rt, [rn, #imm9]` (unscaled, -256..255).
pub fn enc_ldur(size: MemSize, rt: u8, rn: u8, imm9: i32) -> Result<u32, String> {
    enc_ldst_indexed(size, OPC_LDR, rt, rn, imm9, IndexMode::Unscaled)
}

/// `stur rt, [rn, #imm9]` (unscaled, -256..255).
pub fn enc_stur(size: MemSize, rt: u8, rn: u8, imm9: i32) -> Result<u32, String> {
    enc_ldst_indexed(size, OPC_STR, rt, rn, imm9, IndexMode::Unscaled)
}

/// `ldr rt, [rn, #imm9]!` (pre-index, -256..255).
pub fn enc_ldr_pre(size: MemSize, rt: u8, rn: u8, imm9: i32) -> Result<u32, String> {
    enc_ldst_indexed(size, OPC_LDR, rt, rn, imm9, IndexMode::Pre)
}

/// `str rt, [rn, #imm9]!` (pre-index, -256..255).
pub fn enc_str_pre(size: MemSize, rt: u8, rn: u8, imm9: i32) -> Result<u32, String> {
    enc_ldst_indexed(size, OPC_STR, rt, rn, imm9, IndexMode::Pre)
}

/// `ldr rt, [rn], #imm9` (post-index, -256..255).
pub fn enc_ldr_post(size: MemSize, rt: u8, rn: u8, imm9: i32) -> Result<u32, String> {
    enc_ldst_indexed(size, OPC_LDR, rt, rn, imm9, IndexMode::Post)
}

/// `str rt, [rn], #imm9` (post-index, -256..255).
pub fn enc_str_post(size: MemSize, rt: u8, rn: u8, imm9: i32) -> Result<u32, String> {
    enc_ldst_indexed(size, OPC_STR, rt, rn, imm9, IndexMode::Post)
}

/// `ldtr rt, [rn, #imm9]` — unprivileged (EL0) load; **not
/// used by Ferra** (listed only so it is not mistaken for the
/// pre-index form, §2.6.3).
pub fn enc_ldtr(size: MemSize, rt: u8, rn: u8, imm9: i32) -> Result<u32, String> {
    enc_ldst_indexed(size, OPC_LDR, rt, rn, imm9, IndexMode::Unprivileged)
}

/// `sttr rt, [rn, #imm9]` — unprivileged (EL0) store; not used
/// by Ferra.
pub fn enc_sttr(size: MemSize, rt: u8, rn: u8, imm9: i32) -> Result<u32, String> {
    enc_ldst_indexed(size, OPC_STR, rt, rn, imm9, IndexMode::Unprivileged)
}

/// Load/store exclusive (64-bit only — the allocator lock):
/// `size(11) 001000 o2 L o1 Rs o0 11111 Rn Rt`.
/// `LDAXR` (o2=0, L=1, o1=0, Rs=11111, o0=1) is the acquire
/// load; `STXR` (o2=0, L=0, o1=0, Rs=status, o0=0) is the
/// conditional store, reporting 0 in `Ws` on success;
/// `STLR` (o2=1, L=0, o1=0, Rs=11111, o0=1) is the release
/// store. `reg()` masks the register numbers to 5 bits, so
/// `XZR` (31) is encodable as `Rt` (e.g. `stlr xzr, [x9]`).
pub fn enc_ldaxr(rt: u8, rn: u8) -> u32 {
    (0b11 << 30) | (0b001000 << 24) | (1 << 22) | (0x1F << 16) | (1 << 15) | (0x1F << 10)
        | ((rn as u32) << 5)
        | rt as u32
}

/// `STXR Ws, Xt, [Xn]` — store-exclusive (64-bit); `Ws` is 0
/// on success, 1 when the exclusive monitor was cleared
/// (another core stored first — retry).
pub fn enc_stxr(ws: u8, rt: u8, rn: u8) -> u32 {
    (0b11 << 30) | (0b001000 << 24) | ((ws as u32) << 16) | (0x1F << 10)
        | ((rn as u32) << 5)
        | rt as u32
}

/// `STLR Xt, [Xn]` — release store (64-bit).
pub fn enc_stlr(rt: u8, rn: u8) -> u32 {
    (0b11 << 30)
        | (0b001000 << 24)
        | (1 << 23)
        | (0x1F << 16)
        | (1 << 15)
        | (0x1F << 10)
        | ((rn as u32) << 5)
        | rt as u32
}

/// `LDP`/`STP` shared core: `size64 10100 mode L imm7 Rt2 Rn Rt`;
/// `imm7` is a signed offset scaled by the access size (-512..504
/// for 64-bit pairs, -256..252 for 32-bit pairs).
pub fn enc_ldp_stp(
    is64: bool,
    is_load: bool,
    mode: PairMode,
    rt: u8,
    rt2: u8,
    rn: u8,
    byte_offset: i32,
) -> Result<u32, String> {
    let scale: i32 = if is64 { 8 } else { 4 };
    if byte_offset % scale != 0 {
        return Err(format!("pair offset {byte_offset} is not a multiple of {scale}"));
    }
    let imm7 = byte_offset / scale;
    if !(-64..=63).contains(&imm7) {
        return Err(format!("pair offset {byte_offset} out of range"));
    }
    Ok(((is64 as u32) << 31)
        | (0b10100 << 25)
        | ((mode as u32) << 23)
        | ((is_load as u32) << 22)
        | (((imm7 as u32) & 0x7F) << 15)
        | (reg(rt2) << 10)
        | (reg(rn) << 5)
        | reg(rt))
}

/// `ldp rt, rt2, [rn, #byte_offset]`.
pub fn enc_ldp(is64: bool, rt: u8, rt2: u8, rn: u8, byte_offset: i32) -> Result<u32, String> {
    enc_ldp_stp(is64, true, PairMode::Signed, rt, rt2, rn, byte_offset)
}

/// `stp rt, rt2, [rn, #byte_offset]`.
pub fn enc_stp(is64: bool, rt: u8, rt2: u8, rn: u8, byte_offset: i32) -> Result<u32, String> {
    enc_ldp_stp(is64, false, PairMode::Signed, rt, rt2, rn, byte_offset)
}

/// `ldp rt, rt2, [rn, #byte_offset]!` (pre-index).
pub fn enc_ldp_pre(is64: bool, rt: u8, rt2: u8, rn: u8, byte_offset: i32) -> Result<u32, String> {
    enc_ldp_stp(is64, true, PairMode::Pre, rt, rt2, rn, byte_offset)
}

/// `stp rt, rt2, [rn, #byte_offset]!` (pre-index).
pub fn enc_stp_pre(is64: bool, rt: u8, rt2: u8, rn: u8, byte_offset: i32) -> Result<u32, String> {
    enc_ldp_stp(is64, false, PairMode::Pre, rt, rt2, rn, byte_offset)
}

/// `ldp rt, rt2, [rn], #byte_offset` (post-index).
pub fn enc_ldp_post(is64: bool, rt: u8, rt2: u8, rn: u8, byte_offset: i32) -> Result<u32, String> {
    enc_ldp_stp(is64, true, PairMode::Post, rt, rt2, rn, byte_offset)
}

/// `stp rt, rt2, [rn], #byte_offset` (post-index).
pub fn enc_stp_post(is64: bool, rt: u8, rt2: u8, rn: u8, byte_offset: i32) -> Result<u32, String> {
    enc_ldp_stp(is64, false, PairMode::Post, rt, rt2, rn, byte_offset)
}

/// `LDR (literal)`: `0 0 011000 imm19 Rt`; `imm19` is a signed
/// word offset (±1 MiB) from the instruction.
///
/// NOTE — §2.6.3 table error: the row quotes the 32-bit base as
/// `0x10000000`, but that is the `ADR` base. The layout string
/// (`0 0 011000`) gives `0x18000000`, and the table's own example
/// (`ldr w16, #8` = `0x18000050`) agrees — this encoder uses
/// `0x18000000` / `0x58000000`.
pub fn enc_ldr_literal(is64: bool, rt: u8, word_offset: i32) -> Result<u32, String> {
    if !(-524288..=524287).contains(&word_offset) {
        return Err(format!("literal offset {word_offset} words out of range (+/-1 MiB)"));
    }
    Ok(((is64 as u32) << 30)
        | (0b011000 << 24)
        | (((word_offset as u32) & 0x7FFFF) << 5)
        | reg(rt))
}

/// `LDR (literal)` from absolute addresses: `imm19 =
/// (target - pc) / 4`.
pub fn enc_ldr_literal_from_pc(is64: bool, rt: u8, pc: u64, target: u64) -> Result<u32, String> {
    let off = word_offset(target as i64 - pc as i64, 19, "LDR (literal)")?;
    enc_ldr_literal(is64, rt, off)
}

// ---------- branches, calls, returns ----------

/// `ADR`: `0 immlo 10000 immhi Rd`; `imm` = sign-extended
/// `immhi:immlo`, range ±1 MiB (byte offset, not scaled).
pub fn enc_adr(rd: u8, byte_offset: i32) -> Result<u32, String> {
    if !(-1048576..=1048575).contains(&byte_offset) {
        return Err(format!("ADR offset {byte_offset} out of range (+/-1 MiB)"));
    }
    let u = (byte_offset as u32) & 0x1F_FFFF;
    Ok((0b10000 << 24) | ((u & 0b11) << 29) | ((u >> 2) << 5) | reg(rd))
}

/// `ADRP`: `1 immlo 10000 immhi Rd`; `imm` = sign-extended
/// `immhi:immlo` × 4096, range ±4 GiB in pages. `page_offset`
/// is in 4 KiB pages, not bytes.
pub fn enc_adrp(rd: u8, page_offset: i32) -> Result<u32, String> {
    if !(-1048576..=1048575).contains(&page_offset) {
        return Err(format!("ADRP page offset {page_offset} out of range (+/-1M pages)"));
    }
    let u = (page_offset as u32) & 0x1F_FFFF;
    Ok((1u32 << 31) | (0b10000 << 24) | ((u & 0b11) << 29) | ((u >> 2) << 5) | reg(rd))
}

/// `ADRP` from absolute addresses: `imm =
/// page(target) - page(pc)`.
pub fn enc_adrp_from_pc(rd: u8, pc: u64, target: u64) -> Result<u32, String> {
    let pages = (target >> 12) as i64 - (pc >> 12) as i64;
    if !(-1048576..=1048575).contains(&pages) {
        return Err(format!("ADRP page offset {pages} out of range (+/-1M pages)"));
    }
    enc_adrp(rd, pages as i32)
}

/// `ADR` from absolute addresses: `imm = target - pc`.
pub fn enc_adr_from_pc(rd: u8, pc: u64, target: u64) -> Result<u32, String> {
    enc_adr(rd, (target as i64 - pc as i64) as i32)
}

/// `B` / `BL` shared core: `op 00101 imm26`; `imm26` × 4,
/// range ±128 MiB. `word_offset` is in words ((target-pc)/4).
pub fn enc_b(is_link: bool, word_offset: i32) -> Result<u32, String> {
    if !(-33554432..=33554431).contains(&word_offset) {
        return Err(format!("branch offset {word_offset} words out of range (+/-128 MiB)"));
    }
    Ok((((is_link as u32) << 31) | (0b00101 << 26)) | (((word_offset as u32) & 0x3FF_FFFF)))
}

/// `b #offset` (word offset).
pub fn enc_b_op(word_offset: i32) -> Result<u32, String> {
    enc_b(false, word_offset)
}

/// `bl #offset` (word offset).
pub fn enc_bl(word_offset: i32) -> Result<u32, String> {
    enc_b(true, word_offset)
}

/// `b target` from absolute addresses.
pub fn enc_b_from_pc(pc: u64, target: u64) -> Result<u32, String> {
    let off = word_offset(target as i64 - pc as i64, 26, "B")?;
    enc_b(false, off)
}

/// `bl target` from absolute addresses.
pub fn enc_bl_from_pc(pc: u64, target: u64) -> Result<u32, String> {
    let off = word_offset(target as i64 - pc as i64, 26, "BL")?;
    enc_b(true, off)
}

/// `B.cond`: `01010100 imm19 0 cond`; `imm19` × 4, range ±1 MiB.
/// `word_offset` is in words ((target-pc)/4).
pub fn enc_bcond(cond: Cond, word_offset: i32) -> Result<u32, String> {
    if !(-524288..=524287).contains(&word_offset) {
        return Err(format!("B.cond offset {word_offset} words out of range (+/-1 MiB)"));
    }
    Ok((0x54000000) | (((word_offset as u32) & 0x7FFFF) << 5) | (cond as u32))
}

/// `b.cond target` from absolute addresses.
pub fn enc_bcond_from_pc(cond: Cond, pc: u64, target: u64) -> Result<u32, String> {
    let off = word_offset(target as i64 - pc as i64, 19, "B.cond")?;
    enc_bcond(cond, off)
}

/// `CBZ` / `CBNZ` shared core: `sf 011010 op imm19 Rt`;
/// `imm19` × 4, range ±1 MiB.
pub fn enc_cbz(sf64: bool, is_nz: bool, rt: u8, word_offset: i32) -> Result<u32, String> {
    if !(-524288..=524287).contains(&word_offset) {
        return Err(format!("CBZ/CBNZ offset {word_offset} words out of range (+/-1 MiB)"));
    }
    Ok(((sf64 as u32) << 31)
        | (0b011010 << 25)
        | ((is_nz as u32) << 24)
        | (((word_offset as u32) & 0x7FFFF) << 5)
        | reg(rt))
}

/// `cbz rt, #offset` (word offset).
pub fn enc_cbz_op(sf64: bool, rt: u8, word_offset: i32) -> Result<u32, String> {
    enc_cbz(sf64, false, rt, word_offset)
}

/// `cbnz rt, #offset` (word offset).
pub fn enc_cbnz(sf64: bool, rt: u8, word_offset: i32) -> Result<u32, String> {
    enc_cbz(sf64, true, rt, word_offset)
}

/// `cbz rt, target` from absolute addresses.
pub fn enc_cbz_from_pc(sf64: bool, rt: u8, pc: u64, target: u64) -> Result<u32, String> {
    let off = word_offset(target as i64 - pc as i64, 19, "CBZ")?;
    enc_cbz(sf64, false, rt, off)
}

/// `cbnz rt, target` from absolute addresses.
pub fn enc_cbnz_from_pc(sf64: bool, rt: u8, pc: u64, target: u64) -> Result<u32, String> {
    let off = word_offset(target as i64 - pc as i64, 19, "CBNZ")?;
    enc_cbz(sf64, true, rt, off)
}

/// `TBZ` / `TBNZ` shared core: `sf 011011 op b40 imm14 Rt`;
/// the tested bit number is 6 bits: bit 5 is bit 31 (`sf`),
/// bits 4–0 are `b40` (bits 23–19). Testing bit ≥ 32 forces the
/// `x` form; testing bit < 32 of an `x` register encodes as the
/// `w` form (same semantics — the low 32 bits are identical).
/// `imm14` × 4, range ±64 KiB.
pub fn enc_tbz(is_nz: bool, rt: u8, bit: u32, word_offset: i32) -> Result<u32, String> {
    if bit > 63 {
        return Err(format!("TBZ/TBNZ bit {bit} out of range (0..63)"));
    }
    if !(-8192..=8191).contains(&word_offset) {
        return Err(format!("TBZ/TBNZ offset {word_offset} words out of range (+/-64 KiB)"));
    }
    let sf = bit >= 32;
    Ok(((sf as u32) << 31)
        | (0b011011 << 25)
        | ((is_nz as u32) << 24)
        | ((bit & 0x1F) << 19)
        | (((word_offset as u32) & 0x3FFF) << 5)
        | reg(rt))
}

/// `tbz rt, #bit, #offset` (word offset).
pub fn enc_tbz_op(rt: u8, bit: u32, word_offset: i32) -> Result<u32, String> {
    enc_tbz(false, rt, bit, word_offset)
}

/// `tbnz rt, #bit, #offset` (word offset).
pub fn enc_tbnz(rt: u8, bit: u32, word_offset: i32) -> Result<u32, String> {
    enc_tbz(true, rt, bit, word_offset)
}

/// `tbz rt, #bit, target` from absolute addresses.
pub fn enc_tbz_from_pc(rt: u8, bit: u32, pc: u64, target: u64) -> Result<u32, String> {
    let off = word_offset(target as i64 - pc as i64, 14, "TBZ")?;
    enc_tbz(false, rt, bit, off)
}

/// `tbnz rt, #bit, target` from absolute addresses.
pub fn enc_tbnz_from_pc(rt: u8, bit: u32, pc: u64, target: u64) -> Result<u32, String> {
    let off = word_offset(target as i64 - pc as i64, 14, "TBNZ")?;
    enc_tbz(true, rt, bit, off)
}

/// `ret` — return to `x30` (LR).
pub fn enc_ret() -> u32 {
    enc_ret_reg(X30)
}

/// `ret rn`.
pub fn enc_ret_reg(rn: u8) -> u32 {
    0xD65F0000 | (reg(rn) << 5)
}

/// `br rn`.
pub fn enc_br(rn: u8) -> u32 {
    0xD61F0000 | (reg(rn) << 5)
}

/// `blr rn`.
pub fn enc_blr(rn: u8) -> u32 {
    0xD63F0000 | (reg(rn) << 5)
}

/// `nop` (`HINT #0`).
pub fn enc_nop() -> u32 {
    0xD503201F
}

/// `yield` (`HINT #1`) — the spin-loop pause hint, the
/// AArch64 counterpart of x86 `pause` in the macOS allocator
/// spinlock.
pub fn enc_yield() -> u32 {
    0xD503203F
}

// ---------- floating-point ----------

/// `ftype` field: 0 = single (`s`), 1 = double (`d`).
/// (Half, `11`, is not used — Ferra has no `f16`.)
fn ftype(f64_: bool) -> u32 {
    f64_ as u32
}

/// `SCVTF`/`UCVTF`/`FCVTZS`/`FCVTZU`/`FCVTMS` shared core
/// (scalar, integer): `sf 0 0 1 1 1 1 0 ftype bit21 rmode opcode
/// Rn Rd` — bit 21 = 1 (integer variant), `rmode` = bits 20–19,
/// `opcode` = bits 18–16.
fn enc_cvt_int(sf64: bool, f64_: bool, rmode: u32, opcode: u32, rd: u8, rn: u8) -> u32 {
    ((sf64 as u32) << 31)
        | (0b11110 << 24)
        | (ftype(f64_) << 22)
        | (1 << 21)
        | (rmode << 19)
        | (opcode << 16)
        | (reg(rn) << 5)
        | reg(rd)
}

/// `scvtf fd, rn` — signed integer to float (`rmode=00`,
/// `opcode=010`).
pub fn enc_scvtf(rd: u8, rn: u8, int64: bool, float64: bool) -> u32 {
    enc_cvt_int(int64, float64, 0b00, 0b010, rd, rn)
}

/// `ucvtf fd, rn` — unsigned integer to float (`opcode=011`).
pub fn enc_ucvtf(rd: u8, rn: u8, int64: bool, float64: bool) -> u32 {
    enc_cvt_int(int64, float64, 0b00, 0b011, rd, rn)
}

/// `fcvtzs rd, fn` — float to signed integer, round to zero
/// (`rmode=11`, `opcode=000`).
pub fn enc_fcvtzs(rd: u8, rn: u8, int64: bool, float64: bool) -> u32 {
    enc_cvt_int(int64, float64, 0b11, 0b000, rd, rn)
}

/// `fcvtzu rd, fn` — float to unsigned integer, round to zero
/// (`rmode=11`, `opcode=001`).
pub fn enc_fcvtzu(rd: u8, rn: u8, int64: bool, float64: bool) -> u32 {
    enc_cvt_int(int64, float64, 0b11, 0b001, rd, rn)
}

/// `fcvtms rd, fn` — float to signed integer, round to −inf
/// (`rmode=10`, `opcode=000`).
pub fn enc_fcvtms(rd: u8, rn: u8, int64: bool, float64: bool) -> u32 {
    enc_cvt_int(int64, float64, 0b10, 0b000, rd, rn)
}

/// `fcvtmu rd, fn` — float to unsigned integer, round to −inf
/// (`rmode=10`, `opcode=001`).
pub fn enc_fcvtmu(rd: u8, rn: u8, int64: bool, float64: bool) -> u32 {
    enc_cvt_int(int64, float64, 0b10, 0b001, rd, rn)
}

/// `FADD`/`FSUB`/`FMUL`/`FDIV`/`FMAX`/`FMIN` shared core
/// (scalar, 2-source): `0 0 0 1 1 1 1 0 ftype 1 Rm opcode Rn Rd`
/// (`opcode` = bits 15–12, bits 11–10 = `10`).
fn enc_farith2(opcode: u32, rd: u8, rn: u8, rm: u8, f64_: bool) -> u32 {
    (0b11110 << 24)
        | (ftype(f64_) << 22)
        | (1 << 21)
        | (reg(rm) << 16)
        | (opcode << 12)
        | (0b10 << 10)
        | (reg(rn) << 5)
        | reg(rd)
}

/// `fadd fd, fn, fm`.
pub fn enc_fadd(rd: u8, rn: u8, rm: u8, f64_: bool) -> u32 {
    enc_farith2(0b0010, rd, rn, rm, f64_)
}

/// `fsub fd, fn, fm`.
pub fn enc_fsub(rd: u8, rn: u8, rm: u8, f64_: bool) -> u32 {
    enc_farith2(0b0011, rd, rn, rm, f64_)
}

/// `fmul fd, fn, fm`.
pub fn enc_fmul(rd: u8, rn: u8, rm: u8, f64_: bool) -> u32 {
    enc_farith2(0b0000, rd, rn, rm, f64_)
}

/// `fdiv fd, fn, fm`.
pub fn enc_fdiv(rd: u8, rn: u8, rm: u8, f64_: bool) -> u32 {
    enc_farith2(0b0001, rd, rn, rm, f64_)
}

/// `fmax fd, fn, fm`.
pub fn enc_fmax(rd: u8, rn: u8, rm: u8, f64_: bool) -> u32 {
    enc_farith2(0b0100, rd, rn, rm, f64_)
}

/// `fmin fd, fn, fm`.
pub fn enc_fmin(rd: u8, rn: u8, rm: u8, f64_: bool) -> u32 {
    enc_farith2(0b0101, rd, rn, rm, f64_)
}

/// `FMADD`/`FMSUB` shared core (scalar, 3-source):
/// `0 0 0 1 1 1 1 1 ftype o1 Rm o0 Ra Rn Rd` (`o1` = bit 21,
/// `o0` = bit 15).
pub fn enc_fmadd_fmsub(is_sub: bool, rd: u8, rn: u8, rm: u8, ra: u8, f64_: bool) -> u32 {
    (0b11111 << 24)
        | (ftype(f64_) << 22)
        | (reg(rm) << 16)
        | ((is_sub as u32) << 15)
        | (reg(ra) << 10)
        | (reg(rn) << 5)
        | reg(rd)
}

/// `fmadd fd, fn, fm, fa` — `fd = fa + fn * fm`.
pub fn enc_fmadd(rd: u8, rn: u8, rm: u8, ra: u8, f64_: bool) -> u32 {
    enc_fmadd_fmsub(false, rd, rn, rm, ra, f64_)
}

/// `fmsub fd, fn, fm, fa` — `fd = fa - fn * fm`.
pub fn enc_fmsub(rd: u8, rn: u8, rm: u8, ra: u8, f64_: bool) -> u32 {
    enc_fmadd_fmsub(true, rd, rn, rm, ra, f64_)
}

/// `FCMP` (scalar): `0 0 0 1 1 1 1 0 ftype 1 Rm 001000 Rn 00000`.
///
/// NOTE — §2.6.3 table error: the row writes bits 15–10 as
/// `100000`, but the table's own example words (`fcmp s1, s2` =
/// `0x1E222020`, `fcmp d1, d2` = `0x1E622020`) have bits 15–10 =
/// `001000` (bit 13 set, not bit 15), and capstone reads those
/// words as `fcmp`. This encoder uses `001000`.
pub fn enc_fcmp(rn: u8, rm: u8, f64_: bool) -> u32 {
    (0b11110 << 24)
        | (ftype(f64_) << 22)
        | (1 << 21)
        | (reg(rm) << 16)
        | (0b001000 << 10)
        | (reg(rn) << 5)
}

/// `FCVT` (precision): `0 0 0 1 1 1 1 0 ftype 1 0001 opc 10 000
/// Rn Rd` — `ftype` = source (`00` single, `01` double),
/// `opc` = dest (`00` single, `01` double).
pub fn enc_fcvt(rd: u8, rn: u8, src64: bool, dst64: bool) -> u32 {
    (0b11110 << 24)
        | (ftype(src64) << 22)
        | (1 << 21)
        | (0b0001 << 17)
        | (ftype(dst64) << 15)
        | (0b10000 << 10)
        | (reg(rn) << 5)
        | reg(rd)
}

/// `FMOV`/`FABS`/`FNEG`/`FSQRT`/`FRINT*` shared core (scalar,
/// 1-source): `0 0 0 1 1 1 1 0 ftype 1 type opc 10000 Rn Rd` —
/// `type` = bits 20–17, `opc` = bits 16–15.
fn enc_f1src(type_: u32, opc: u32, rd: u8, rn: u8, f64_: bool) -> u32 {
    (0b11110 << 24)
        | (ftype(f64_) << 22)
        | (1 << 21)
        | (type_ << 17)
        | (opc << 15)
        | (0b10000 << 10)
        | (reg(rn) << 5)
        | reg(rd)
}

/// `fmov fd, fn` (register).
pub fn enc_fmov_reg(rd: u8, rn: u8, f64_: bool) -> u32 {
    enc_f1src(0b0000, 0b00, rd, rn, f64_)
}

/// `fabs fd, fn`.
pub fn enc_fabs(rd: u8, rn: u8, f64_: bool) -> u32 {
    enc_f1src(0b0000, 0b01, rd, rn, f64_)
}

/// `fneg fd, fn`.
pub fn enc_fneg(rd: u8, rn: u8, f64_: bool) -> u32 {
    enc_f1src(0b0000, 0b10, rd, rn, f64_)
}

/// `fsqrt fd, fn`.
pub fn enc_fsqrt(rd: u8, rn: u8, f64_: bool) -> u32 {
    enc_f1src(0b0000, 0b11, rd, rn, f64_)
}

/// `frintn fd, fn` (round to nearest, ties to even).
pub fn enc_frintn(rd: u8, rn: u8, f64_: bool) -> u32 {
    enc_f1src(0b0010, 0b00, rd, rn, f64_)
}

/// `frintp fd, fn` (round to +inf).
pub fn enc_frintp(rd: u8, rn: u8, f64_: bool) -> u32 {
    enc_f1src(0b0010, 0b01, rd, rn, f64_)
}

/// `frintm fd, fn` (round to −inf).
pub fn enc_frintm(rd: u8, rn: u8, f64_: bool) -> u32 {
    enc_f1src(0b0010, 0b10, rd, rn, f64_)
}

/// `frintz fd, fn` (round to zero).
pub fn enc_frintz(rd: u8, rn: u8, f64_: bool) -> u32 {
    enc_f1src(0b0010, 0b11, rd, rn, f64_)
}

/// `FMOV` (general, GPR ↔ FP) shared core: same convert class
/// as `SCVTF`, bits 18–17 = `11`, bit 16 = direction
/// (`1` = GPR→FP, `0` = FP→GPR).
fn enc_fmov_gpr(dir_gpr_to_fp: bool, rd: u8, rn: u8, int64: bool, float64: bool) -> u32 {
    ((int64 as u32) << 31)
        | (0b11110 << 24)
        | (ftype(float64) << 22)
        | (1 << 21)
        | (0b11 << 17)
        | ((dir_gpr_to_fp as u32) << 16)
        | (reg(rn) << 5)
        | reg(rd)
}

/// `fmov fd, rn` — move a GPR bit pattern into an FP register.
pub fn enc_fmov_gpr_to_fp(rd: u8, rn: u8, int64: bool, float64: bool) -> u32 {
    enc_fmov_gpr(true, rd, rn, int64, float64)
}

/// `fmov rd, fn` — move an FP bit pattern into a GPR.
pub fn enc_fmov_fp_to_gpr(rd: u8, rn: u8, int64: bool, float64: bool) -> u32 {
    enc_fmov_gpr(false, rd, rn, int64, float64)
}

/// Encode a float as an `FMOV (immediate)` `imm8`, or `None` if
/// it is not representable. The immediate packs sign (bit 7),
/// exponent (bits 6–4) and mantissa (bits 3–0) as
/// `value = (-1)^sign * (16 + mantissa) * 2^e`, where `e =
/// exp - 3` for `exp < 4` and `e = exp - 11` for `exp >= 4`
/// (VFPExpandImm; verified against capstone's rendering of all
/// 256 `imm8` values). `0.0` is **not** representable.
pub fn encode_fmov_imm8(value: f64) -> Option<u8> {
    if value == 0.0 || !value.is_finite() {
        return None;
    }
    let sign: u8 = if value < 0.0 { 0x80 } else { 0 };
    let mag = value.abs();
    for exp in 0u8..8 {
        let e: i32 = if exp < 4 { exp as i32 - 3 } else { exp as i32 - 11 };
        let mult = 2f64.powi(e);
        let q = mag / mult;
        if q.fract() == 0.0 && (16.0..=31.0).contains(&q) {
            return Some(sign | (exp << 4) | ((q as u8) - 16));
        }
    }
    None
}

/// `FMOV (immediate)`: `0 0 0 1 1 1 1 0 ftype 1 0000 imm8 10000
/// Rd` — only a small set of FP constants is representable
/// (see `encode_fmov_imm8`); float literals normally go through
/// the literal pool (`LDR (literal)`).
pub fn enc_fmov_imm(rd: u8, value: f64, f64_: bool) -> Result<u32, String> {
    let imm8 = encode_fmov_imm8(value)
        .ok_or_else(|| format!("FMOV immediate {value} is not representable as imm8"))?;
    Ok((0b11110 << 24)
        | (ftype(f64_) << 22)
        | (1 << 21)
        | ((imm8 as u32) << 13)
        | (0b100 << 10)
        | reg(rd))
}

// ---------- Arm64Emitter methods (thin wrappers over enc_*) ----------

impl Arm64Emitter {
    // ----- data-processing, immediate -----

    pub fn add_imm(&mut self, sf64: bool, rd: u8, rn: u8, imm12: u32, shift12: bool) -> Result<(), String> {
        self.word(enc_add_imm(sf64, rd, rn, imm12, shift12)?);
        Ok(())
    }

    pub fn sub_imm(&mut self, sf64: bool, rd: u8, rn: u8, imm12: u32, shift12: bool) -> Result<(), String> {
        self.word(enc_sub_imm(sf64, rd, rn, imm12, shift12)?);
        Ok(())
    }

    pub fn adds_imm(&mut self, sf64: bool, rd: u8, rn: u8, imm12: u32, shift12: bool) -> Result<(), String> {
        self.word(enc_adds_imm(sf64, rd, rn, imm12, shift12)?);
        Ok(())
    }

    pub fn subs_imm(&mut self, sf64: bool, rd: u8, rn: u8, imm12: u32, shift12: bool) -> Result<(), String> {
        self.word(enc_subs_imm(sf64, rd, rn, imm12, shift12)?);
        Ok(())
    }

    pub fn cmp_imm(&mut self, sf64: bool, rn: u8, imm12: u32, shift12: bool) -> Result<(), String> {
        self.word(enc_cmp_imm(sf64, rn, imm12, shift12)?);
        Ok(())
    }

    pub fn cmn_imm(&mut self, sf64: bool, rn: u8, imm12: u32, shift12: bool) -> Result<(), String> {
        self.word(enc_cmn_imm(sf64, rn, imm12, shift12)?);
        Ok(())
    }

    pub fn movz(&mut self, sf64: bool, rd: u8, imm16: u16, shift: u32) -> Result<(), String> {
        self.word(enc_movz(sf64, rd, imm16, shift)?);
        Ok(())
    }

    pub fn movk(&mut self, sf64: bool, rd: u8, imm16: u16, shift: u32) -> Result<(), String> {
        self.word(enc_movk(sf64, rd, imm16, shift)?);
        Ok(())
    }

    pub fn movn(&mut self, sf64: bool, rd: u8, imm16: u16, shift: u32) -> Result<(), String> {
        self.word(enc_movn(sf64, rd, imm16, shift)?);
        Ok(())
    }

    /// Emit the 1–4 word `MOVZ`/`MOVK` sequence for any 64-bit
    /// constant into `rd`.
    pub fn mov_imm64(&mut self, rd: u8, value: u64) {
        for w in mov_imm64_words(rd, value) {
            self.word(w);
        }
    }

    /// Emit the 1–2 word `MOVZ`/`MOVK` sequence for any 32-bit
    /// constant into a `w` register.
    pub fn mov_imm32(&mut self, rd: u8, value: u32) {
        for w in mov_imm32_words(rd, value) {
            self.word(w);
        }
    }

    pub fn and_imm(&mut self, sf64: bool, rd: u8, rn: u8, value: u64) -> Result<(), String> {
        self.word(enc_and_imm(sf64, rd, rn, value)?);
        Ok(())
    }

    pub fn orr_imm(&mut self, sf64: bool, rd: u8, rn: u8, value: u64) -> Result<(), String> {
        self.word(enc_orr_imm(sf64, rd, rn, value)?);
        Ok(())
    }

    pub fn eor_imm(&mut self, sf64: bool, rd: u8, rn: u8, value: u64) -> Result<(), String> {
        self.word(enc_eor_imm(sf64, rd, rn, value)?);
        Ok(())
    }

    pub fn ands_imm(&mut self, sf64: bool, rd: u8, rn: u8, value: u64) -> Result<(), String> {
        self.word(enc_ands_imm(sf64, rd, rn, value)?);
        Ok(())
    }

    pub fn tst_imm(&mut self, sf64: bool, rn: u8, value: u64) -> Result<(), String> {
        self.word(enc_tst_imm(sf64, rn, value)?);
        Ok(())
    }

    // ----- data-processing, register -----

    pub fn add_reg(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8, shift: Shift, imm6: u32) -> Result<(), String> {
        self.word(enc_add_reg(sf64, rd, rn, rm, shift, imm6)?);
        Ok(())
    }

    pub fn sub_reg(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8, shift: Shift, imm6: u32) -> Result<(), String> {
        self.word(enc_sub_reg(sf64, rd, rn, rm, shift, imm6)?);
        Ok(())
    }

    pub fn adds_reg(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8, shift: Shift, imm6: u32) -> Result<(), String> {
        self.word(enc_adds_reg(sf64, rd, rn, rm, shift, imm6)?);
        Ok(())
    }

    pub fn subs_reg(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8, shift: Shift, imm6: u32) -> Result<(), String> {
        self.word(enc_subs_reg(sf64, rd, rn, rm, shift, imm6)?);
        Ok(())
    }

    pub fn cmp_reg(&mut self, sf64: bool, rn: u8, rm: u8, shift: Shift, imm6: u32) -> Result<(), String> {
        self.word(enc_cmp_reg(sf64, rn, rm, shift, imm6)?);
        Ok(())
    }

    pub fn cmn_reg(&mut self, sf64: bool, rn: u8, rm: u8, shift: Shift, imm6: u32) -> Result<(), String> {
        self.word(enc_cmn_reg(sf64, rn, rm, shift, imm6)?);
        Ok(())
    }

    pub fn neg(&mut self, sf64: bool, rd: u8, rm: u8) {
        self.word(enc_neg(sf64, rd, rm));
    }

    pub fn and_reg(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8, shift: Shift, imm6: u32) -> Result<(), String> {
        self.word(enc_and_reg(sf64, rd, rn, rm, shift, imm6)?);
        Ok(())
    }

    pub fn orr_reg(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8, shift: Shift, imm6: u32) -> Result<(), String> {
        self.word(enc_orr_reg(sf64, rd, rn, rm, shift, imm6)?);
        Ok(())
    }

    pub fn eor_reg(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8, shift: Shift, imm6: u32) -> Result<(), String> {
        self.word(enc_eor_reg(sf64, rd, rn, rm, shift, imm6)?);
        Ok(())
    }

    pub fn ands_reg(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8, shift: Shift, imm6: u32) -> Result<(), String> {
        self.word(enc_ands_reg(sf64, rd, rn, rm, shift, imm6)?);
        Ok(())
    }

    pub fn mov_reg(&mut self, sf64: bool, rd: u8, rm: u8) {
        self.word(enc_mov_reg(sf64, rd, rm));
    }

    pub fn tst_reg(&mut self, sf64: bool, rn: u8, rm: u8) {
        self.word(enc_tst_reg(sf64, rn, rm));
    }

    pub fn csel(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8, cond: Cond) {
        self.word(enc_csel_op(sf64, rd, rn, rm, cond));
    }

    pub fn csinc(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8, cond: Cond) {
        self.word(enc_csinc(sf64, rd, rn, rm, cond));
    }

    pub fn csinv(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8, cond: Cond) {
        self.word(enc_csinv(sf64, rd, rn, rm, cond));
    }

    pub fn csneg(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8, cond: Cond) {
        self.word(enc_csneg(sf64, rd, rn, rm, cond));
    }

    pub fn madd(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8, ra: u8) {
        self.word(enc_madd_op(sf64, rd, rn, rm, ra));
    }

    pub fn msub(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8, ra: u8) {
        self.word(enc_msub(sf64, rd, rn, rm, ra));
    }

    pub fn mul(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8) {
        self.word(enc_mul(sf64, rd, rn, rm));
    }

    pub fn sdiv(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8) {
        self.word(enc_sdiv(sf64, rd, rn, rm));
    }

    pub fn udiv(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8) {
        self.word(enc_udiv(sf64, rd, rn, rm));
    }

    pub fn lsl_reg(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8) {
        self.word(enc_lsl_reg(sf64, rd, rn, rm));
    }

    pub fn lsr_reg(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8) {
        self.word(enc_lsr_reg(sf64, rd, rn, rm));
    }

    pub fn asr_reg(&mut self, sf64: bool, rd: u8, rn: u8, rm: u8) {
        self.word(enc_asr_reg(sf64, rd, rn, rm));
    }

    pub fn sbfm(&mut self, sf64: bool, rd: u8, rn: u8, immr: u32, imms: u32) -> Result<(), String> {
        self.word(enc_sbfm(sf64, rd, rn, immr, imms)?);
        Ok(())
    }

    pub fn ubfm(&mut self, sf64: bool, rd: u8, rn: u8, immr: u32, imms: u32) -> Result<(), String> {
        self.word(enc_ubfm(sf64, rd, rn, immr, imms)?);
        Ok(())
    }

    pub fn sxtb(&mut self, sf64: bool, rd: u8, rn: u8) {
        self.word(enc_sxtb(sf64, rd, rn));
    }

    pub fn sxth(&mut self, sf64: bool, rd: u8, rn: u8) {
        self.word(enc_sxth(sf64, rd, rn));
    }

    pub fn sxtw(&mut self, rd: u8, rn: u8) {
        self.word(enc_sxtw(rd, rn));
    }

    pub fn uxtb(&mut self, sf64: bool, rd: u8, rn: u8) {
        self.word(enc_uxtb(sf64, rd, rn));
    }

    pub fn uxth(&mut self, sf64: bool, rd: u8, rn: u8) {
        self.word(enc_uxth(sf64, rd, rn));
    }

    pub fn lsl_imm(&mut self, sf64: bool, rd: u8, rn: u8, shift: u32) -> Result<(), String> {
        self.word(enc_lsl_imm(sf64, rd, rn, shift)?);
        Ok(())
    }

    pub fn lsr_imm(&mut self, sf64: bool, rd: u8, rn: u8, shift: u32) -> Result<(), String> {
        self.word(enc_lsr_imm(sf64, rd, rn, shift)?);
        Ok(())
    }

    pub fn asr_imm(&mut self, sf64: bool, rd: u8, rn: u8, shift: u32) -> Result<(), String> {
        self.word(enc_asr_imm(sf64, rd, rn, shift)?);
        Ok(())
    }

    // ----- loads and stores -----

    pub fn ldr_uoff(&mut self, size: MemSize, rt: u8, rn: u8, byte_offset: u32) -> Result<(), String> {
        self.word(enc_ldr_uoff(size, rt, rn, byte_offset)?);
        Ok(())
    }

    pub fn str_uoff(&mut self, size: MemSize, rt: u8, rn: u8, byte_offset: u32) -> Result<(), String> {
        self.word(enc_str_uoff(size, rt, rn, byte_offset)?);
        Ok(())
    }

    pub fn ldrb(&mut self, rt: u8, rn: u8, byte_offset: u32) -> Result<(), String> {
        self.word(enc_ldrb(rt, rn, byte_offset)?);
        Ok(())
    }

    pub fn strb(&mut self, rt: u8, rn: u8, byte_offset: u32) -> Result<(), String> {
        self.word(enc_strb(rt, rn, byte_offset)?);
        Ok(())
    }

    pub fn ldrh(&mut self, rt: u8, rn: u8, byte_offset: u32) -> Result<(), String> {
        self.word(enc_ldrh(rt, rn, byte_offset)?);
        Ok(())
    }

    pub fn strh(&mut self, rt: u8, rn: u8, byte_offset: u32) -> Result<(), String> {
        self.word(enc_strh(rt, rn, byte_offset)?);
        Ok(())
    }

    pub fn ldrsw(&mut self, rt: u8, rn: u8, byte_offset: u32) -> Result<(), String> {
        self.word(enc_ldrsw(rt, rn, byte_offset)?);
        Ok(())
    }

    pub fn ldur(&mut self, size: MemSize, rt: u8, rn: u8, imm9: i32) -> Result<(), String> {
        self.word(enc_ldur(size, rt, rn, imm9)?);
        Ok(())
    }

    pub fn stur(&mut self, size: MemSize, rt: u8, rn: u8, imm9: i32) -> Result<(), String> {
        self.word(enc_stur(size, rt, rn, imm9)?);
        Ok(())
    }

    // ----- load/store exclusive (the allocator lock) -----

    pub fn ldaxr(&mut self, rt: u8, rn: u8) {
        self.word(enc_ldaxr(rt, rn));
    }

    pub fn stxr(&mut self, ws: u8, rt: u8, rn: u8) {
        self.word(enc_stxr(ws, rt, rn));
    }

    pub fn stlr(&mut self, rt: u8, rn: u8) {
        self.word(enc_stlr(rt, rn));
    }

    pub fn ldr_pre(&mut self, size: MemSize, rt: u8, rn: u8, imm9: i32) -> Result<(), String> {
        self.word(enc_ldr_pre(size, rt, rn, imm9)?);
        Ok(())
    }

    pub fn str_pre(&mut self, size: MemSize, rt: u8, rn: u8, imm9: i32) -> Result<(), String> {
        self.word(enc_str_pre(size, rt, rn, imm9)?);
        Ok(())
    }

    pub fn ldr_post(&mut self, size: MemSize, rt: u8, rn: u8, imm9: i32) -> Result<(), String> {
        self.word(enc_ldr_post(size, rt, rn, imm9)?);
        Ok(())
    }

    pub fn str_post(&mut self, size: MemSize, rt: u8, rn: u8, imm9: i32) -> Result<(), String> {
        self.word(enc_str_post(size, rt, rn, imm9)?);
        Ok(())
    }

    pub fn ldtr(&mut self, size: MemSize, rt: u8, rn: u8, imm9: i32) -> Result<(), String> {
        self.word(enc_ldtr(size, rt, rn, imm9)?);
        Ok(())
    }

    pub fn sttr(&mut self, size: MemSize, rt: u8, rn: u8, imm9: i32) -> Result<(), String> {
        self.word(enc_sttr(size, rt, rn, imm9)?);
        Ok(())
    }

    pub fn ldp(&mut self, is64: bool, rt: u8, rt2: u8, rn: u8, byte_offset: i32) -> Result<(), String> {
        self.word(enc_ldp(is64, rt, rt2, rn, byte_offset)?);
        Ok(())
    }

    pub fn stp(&mut self, is64: bool, rt: u8, rt2: u8, rn: u8, byte_offset: i32) -> Result<(), String> {
        self.word(enc_stp(is64, rt, rt2, rn, byte_offset)?);
        Ok(())
    }

    pub fn ldp_pre(&mut self, is64: bool, rt: u8, rt2: u8, rn: u8, byte_offset: i32) -> Result<(), String> {
        self.word(enc_ldp_pre(is64, rt, rt2, rn, byte_offset)?);
        Ok(())
    }

    pub fn stp_pre(&mut self, is64: bool, rt: u8, rt2: u8, rn: u8, byte_offset: i32) -> Result<(), String> {
        self.word(enc_stp_pre(is64, rt, rt2, rn, byte_offset)?);
        Ok(())
    }

    pub fn ldp_post(&mut self, is64: bool, rt: u8, rt2: u8, rn: u8, byte_offset: i32) -> Result<(), String> {
        self.word(enc_ldp_post(is64, rt, rt2, rn, byte_offset)?);
        Ok(())
    }

    pub fn stp_post(&mut self, is64: bool, rt: u8, rt2: u8, rn: u8, byte_offset: i32) -> Result<(), String> {
        self.word(enc_stp_post(is64, rt, rt2, rn, byte_offset)?);
        Ok(())
    }

    pub fn ldr_literal(&mut self, is64: bool, rt: u8, word_offset: i32) -> Result<(), String> {
        self.word(enc_ldr_literal(is64, rt, word_offset)?);
        Ok(())
    }

    pub fn ldr_literal_from_pc(&mut self, is64: bool, rt: u8, pc: u64, target: u64) -> Result<(), String> {
        self.word(enc_ldr_literal_from_pc(is64, rt, pc, target)?);
        Ok(())
    }

    // ----- branches, calls, returns -----

    pub fn adr(&mut self, rd: u8, byte_offset: i32) -> Result<(), String> {
        self.word(enc_adr(rd, byte_offset)?);
        Ok(())
    }

    pub fn adrp(&mut self, rd: u8, page_offset: i32) -> Result<(), String> {
        self.word(enc_adrp(rd, page_offset)?);
        Ok(())
    }

    pub fn adrp_from_pc(&mut self, rd: u8, pc: u64, target: u64) -> Result<(), String> {
        self.word(enc_adrp_from_pc(rd, pc, target)?);
        Ok(())
    }

    pub fn adr_from_pc(&mut self, rd: u8, pc: u64, target: u64) -> Result<(), String> {
        self.word(enc_adr_from_pc(rd, pc, target)?);
        Ok(())
    }

    pub fn b(&mut self, word_offset: i32) -> Result<(), String> {
        self.word(enc_b_op(word_offset)?);
        Ok(())
    }

    pub fn bl(&mut self, word_offset: i32) -> Result<(), String> {
        self.word(enc_bl(word_offset)?);
        Ok(())
    }

    pub fn b_from_pc(&mut self, pc: u64, target: u64) -> Result<(), String> {
        self.word(enc_b_from_pc(pc, target)?);
        Ok(())
    }

    pub fn bl_from_pc(&mut self, pc: u64, target: u64) -> Result<(), String> {
        self.word(enc_bl_from_pc(pc, target)?);
        Ok(())
    }

    pub fn bcond(&mut self, cond: Cond, word_offset: i32) -> Result<(), String> {
        self.word(enc_bcond(cond, word_offset)?);
        Ok(())
    }

    pub fn bcond_from_pc(&mut self, cond: Cond, pc: u64, target: u64) -> Result<(), String> {
        self.word(enc_bcond_from_pc(cond, pc, target)?);
        Ok(())
    }

    pub fn cbz(&mut self, sf64: bool, rt: u8, word_offset: i32) -> Result<(), String> {
        self.word(enc_cbz_op(sf64, rt, word_offset)?);
        Ok(())
    }

    pub fn cbnz(&mut self, sf64: bool, rt: u8, word_offset: i32) -> Result<(), String> {
        self.word(enc_cbnz(sf64, rt, word_offset)?);
        Ok(())
    }

    pub fn cbz_from_pc(&mut self, sf64: bool, rt: u8, pc: u64, target: u64) -> Result<(), String> {
        self.word(enc_cbz_from_pc(sf64, rt, pc, target)?);
        Ok(())
    }

    pub fn cbnz_from_pc(&mut self, sf64: bool, rt: u8, pc: u64, target: u64) -> Result<(), String> {
        self.word(enc_cbnz_from_pc(sf64, rt, pc, target)?);
        Ok(())
    }

    pub fn tbz(&mut self, rt: u8, bit: u32, word_offset: i32) -> Result<(), String> {
        self.word(enc_tbz_op(rt, bit, word_offset)?);
        Ok(())
    }

    pub fn tbnz(&mut self, rt: u8, bit: u32, word_offset: i32) -> Result<(), String> {
        self.word(enc_tbnz(rt, bit, word_offset)?);
        Ok(())
    }

    pub fn tbz_from_pc(&mut self, rt: u8, bit: u32, pc: u64, target: u64) -> Result<(), String> {
        self.word(enc_tbz_from_pc(rt, bit, pc, target)?);
        Ok(())
    }

    pub fn tbnz_from_pc(&mut self, rt: u8, bit: u32, pc: u64, target: u64) -> Result<(), String> {
        self.word(enc_tbnz_from_pc(rt, bit, pc, target)?);
        Ok(())
    }

    pub fn ret(&mut self) {
        self.word(enc_ret());
    }

    pub fn ret_reg(&mut self, rn: u8) {
        self.word(enc_ret_reg(rn));
    }

    pub fn br(&mut self, rn: u8) {
        self.word(enc_br(rn));
    }

    pub fn blr(&mut self, rn: u8) {
        self.word(enc_blr(rn));
    }

    pub fn nop(&mut self) {
        self.word(enc_nop());
    }

    pub fn yield_hint(&mut self) {
        self.word(enc_yield());
    }

    // ----- floating-point -----

    pub fn scvtf(&mut self, rd: u8, rn: u8, int64: bool, float64: bool) {
        self.word(enc_scvtf(rd, rn, int64, float64));
    }

    pub fn ucvtf(&mut self, rd: u8, rn: u8, int64: bool, float64: bool) {
        self.word(enc_ucvtf(rd, rn, int64, float64));
    }

    pub fn fcvtzs(&mut self, rd: u8, rn: u8, int64: bool, float64: bool) {
        self.word(enc_fcvtzs(rd, rn, int64, float64));
    }

    pub fn fcvtzu(&mut self, rd: u8, rn: u8, int64: bool, float64: bool) {
        self.word(enc_fcvtzu(rd, rn, int64, float64));
    }

    pub fn fcvtms(&mut self, rd: u8, rn: u8, int64: bool, float64: bool) {
        self.word(enc_fcvtms(rd, rn, int64, float64));
    }

    pub fn fcvtmu(&mut self, rd: u8, rn: u8, int64: bool, float64: bool) {
        self.word(enc_fcvtmu(rd, rn, int64, float64));
    }

    pub fn fadd(&mut self, rd: u8, rn: u8, rm: u8, f64_: bool) {
        self.word(enc_fadd(rd, rn, rm, f64_));
    }

    pub fn fsub(&mut self, rd: u8, rn: u8, rm: u8, f64_: bool) {
        self.word(enc_fsub(rd, rn, rm, f64_));
    }

    pub fn fmul(&mut self, rd: u8, rn: u8, rm: u8, f64_: bool) {
        self.word(enc_fmul(rd, rn, rm, f64_));
    }

    pub fn fdiv(&mut self, rd: u8, rn: u8, rm: u8, f64_: bool) {
        self.word(enc_fdiv(rd, rn, rm, f64_));
    }

    pub fn fmax(&mut self, rd: u8, rn: u8, rm: u8, f64_: bool) {
        self.word(enc_fmax(rd, rn, rm, f64_));
    }

    pub fn fmin(&mut self, rd: u8, rn: u8, rm: u8, f64_: bool) {
        self.word(enc_fmin(rd, rn, rm, f64_));
    }

    pub fn fmadd(&mut self, rd: u8, rn: u8, rm: u8, ra: u8, f64_: bool) {
        self.word(enc_fmadd(rd, rn, rm, ra, f64_));
    }

    pub fn fmsub(&mut self, rd: u8, rn: u8, rm: u8, ra: u8, f64_: bool) {
        self.word(enc_fmsub(rd, rn, rm, ra, f64_));
    }

    pub fn fcmp(&mut self, rn: u8, rm: u8, f64_: bool) {
        self.word(enc_fcmp(rn, rm, f64_));
    }

    pub fn fcvt(&mut self, rd: u8, rn: u8, src64: bool, dst64: bool) {
        self.word(enc_fcvt(rd, rn, src64, dst64));
    }

    pub fn fmov_reg(&mut self, rd: u8, rn: u8, f64_: bool) {
        self.word(enc_fmov_reg(rd, rn, f64_));
    }

    pub fn fabs(&mut self, rd: u8, rn: u8, f64_: bool) {
        self.word(enc_fabs(rd, rn, f64_));
    }

    pub fn fneg(&mut self, rd: u8, rn: u8, f64_: bool) {
        self.word(enc_fneg(rd, rn, f64_));
    }

    pub fn fsqrt(&mut self, rd: u8, rn: u8, f64_: bool) {
        self.word(enc_fsqrt(rd, rn, f64_));
    }

    pub fn frintn(&mut self, rd: u8, rn: u8, f64_: bool) {
        self.word(enc_frintn(rd, rn, f64_));
    }

    pub fn frintp(&mut self, rd: u8, rn: u8, f64_: bool) {
        self.word(enc_frintp(rd, rn, f64_));
    }

    pub fn frintm(&mut self, rd: u8, rn: u8, f64_: bool) {
        self.word(enc_frintm(rd, rn, f64_));
    }

    pub fn frintz(&mut self, rd: u8, rn: u8, f64_: bool) {
        self.word(enc_frintz(rd, rn, f64_));
    }

    pub fn fmov_gpr_to_fp(&mut self, rd: u8, rn: u8, int64: bool, float64: bool) {
        self.word(enc_fmov_gpr_to_fp(rd, rn, int64, float64));
    }

    pub fn fmov_fp_to_gpr(&mut self, rd: u8, rn: u8, int64: bool, float64: bool) {
        self.word(enc_fmov_fp_to_gpr(rd, rn, int64, float64));
    }

    pub fn fmov_imm(&mut self, rd: u8, value: f64, f64_: bool) -> Result<(), String> {
        self.word(enc_fmov_imm(rd, value, f64_)?);
        Ok(())
    }
}

// ---------- tests: every word below is a capstone-verified
// example from docs/design/WINDOWS-MACOS.md §2.6.3 (or a direct consequence
// of the same layout). ----------

#[cfg(test)]
mod tests {
    use super::*;

    // ----- data-processing, immediate -----

    #[test]
    fn add_imm() {
        assert_eq!(enc_add_imm(true, 0, 1, 42, false).unwrap(), 0x9100A820);
        // LSL #12 variant: sh=1, imm12=1 -> 0x91400420
        assert_eq!(enc_add_imm(true, 0, 1, 1, true).unwrap(), 0x91400420);
        // 32-bit form: sf=0.
        assert_eq!(enc_add_imm(false, 0, 1, 42, false).unwrap(), 0x1100A820);
        assert!(enc_add_imm(true, 0, 1, 4096, false).is_err());
    }

    #[test]
    fn sub_imm() {
        assert_eq!(enc_sub_imm(true, 0, 1, 42, false).unwrap(), 0xD100A820);
    }

    #[test]
    fn adds_imm() {
        assert_eq!(enc_adds_imm(true, 0, 1, 1, false).unwrap(), 0xB1000420);
    }

    #[test]
    fn subs_cmp_imm() {
        assert_eq!(enc_subs_imm(true, 0, 1, 1, false).unwrap(), 0xF1000420);
        assert_eq!(enc_cmp_imm(true, 1, 42, false).unwrap(), 0xF100A83F);
    }

    #[test]
    fn cmn_imm() {
        // cmn x1, #42 = adds xzr, x1, #42.
        assert_eq!(enc_cmn_imm(true, 1, 42, false).unwrap(), 0xB100A83F);
    }

    #[test]
    fn movz_movk_movn() {
        assert_eq!(enc_movz(true, 0, 0x1234, 16).unwrap(), 0xD2A24680);
        assert_eq!(enc_movk(true, 0, 0x1234, 16).unwrap(), 0xF2A24680);
        assert_eq!(enc_movn(true, 0, 0, 0).unwrap(), 0x92800000);
        // 32-bit forms.
        assert_eq!(enc_movz(false, 0, 0x1234, 16).unwrap(), 0x52A24680);
        assert_eq!(enc_movk(false, 0, 0x1234, 0).unwrap(), 0x72824680);
        // hw is bits 22-21 (the §2.6.3 MOVK correction).
        assert_eq!(enc_movk(true, 0, 0x1234, 48).unwrap(), 0xF2E24680);
        assert!(enc_movz(true, 0, 0, 8).is_err());
        assert!(enc_movz(false, 0, 0, 32).is_err());
    }

    #[test]
    fn mov_imm64_synthesis() {
        // Single MOVZ (the §2.6.3 example).
        assert_eq!(mov_imm64_words(0, 0x12340000), vec![0xD2A24680]);
        // Zero is a single MOVZ #0.
        assert_eq!(mov_imm64_words(0, 0), vec![0xD2800000]);
        // Full 64-bit constant: MOVZ + 3x MOVK.
        let words = mov_imm64_words(0, 0x123456789ABCDEF0);
        assert_eq!(words.len(), 4);
        assert_eq!(words[0], enc_movz(true, 0, 0xDEF0, 0).unwrap());
        assert_eq!(words[1], enc_movk(true, 0, 0x9ABC, 16).unwrap());
        assert_eq!(words[2], enc_movk(true, 0, 0x5678, 32).unwrap());
        assert_eq!(words[3], enc_movk(true, 0, 0x1234, 48).unwrap());
        // Only nonzero chunks get a MOVK.
        assert_eq!(mov_imm64_words(0, 0x0000_0001_0000_0001).len(), 2);
        // 32-bit synthesis.
        assert_eq!(mov_imm32_words(0, 0x12340000), vec![0x52A24680]);
        assert_eq!(mov_imm32_words(0, 0x12345678).len(), 2);
    }

    #[test]
    fn logical_imm() {
        assert_eq!(enc_and_imm(true, 0, 1, 0xff).unwrap(), 0x92401C20);
        assert_eq!(enc_orr_imm(true, 0, 1, 3).unwrap(), 0xB2400420);
        assert_eq!(enc_eor_imm(true, 0, 1, 3).unwrap(), 0xD2400420);
        assert_eq!(enc_tst_imm(true, 1, 0xff).unwrap(), 0xF2401C3F);
        assert_eq!(enc_ands_imm(true, 0, 1, 0xff).unwrap(), 0xF2401C20);
        // 32-bit form: N=0.
        assert_eq!(enc_and_imm(false, 0, 1, 0xff).unwrap(), 0x12001C20);
        // Repeated pattern: 0x0101...01 uses element size 8, N=0.
        let (n, immr, imms) = encode_logical_imm(0x0101010101010101, true).unwrap();
        assert_eq!((n, immr, imms), (0, 0, 0x30));
        // Rotated run: 0x...f0 has immr != 0.
        let (n, immr, imms) = encode_logical_imm(0xf0, true).unwrap();
        assert_eq!((n, immr, imms), (1, 60, 3));
    }

    #[test]
    fn logical_imm_unrepresentable() {
        // All-zeros and all-ones are not representable.
        assert_eq!(encode_logical_imm(0, true), None);
        assert_eq!(encode_logical_imm(u64::MAX, true), None);
        assert_eq!(encode_logical_imm(0, false), None);
        assert_eq!(encode_logical_imm(0xFFFF_FFFF, false), None);
        // Arbitrary constants are not a single run of 1 bits.
        assert_eq!(encode_logical_imm(0x123456789ABCDEF0, true), None);
        assert_eq!(encode_logical_imm(0x101, true), None);
        assert!(enc_and_imm(true, 0, 1, 0x123456789ABCDEF0).is_err());
    }

    // ----- data-processing, register -----

    #[test]
    fn add_sub_reg() {
        assert_eq!(enc_add_reg(true, 0, 1, 2, Shift::Lsl, 0).unwrap(), 0x8B020020);
        assert_eq!(enc_add_reg(true, 0, 1, 2, Shift::Lsl, 3).unwrap(), 0x8B020C20);
        assert_eq!(enc_sub_reg(true, 0, 1, 2, Shift::Lsl, 0).unwrap(), 0xCB020020);
        // 32-bit form.
        assert_eq!(enc_add_reg(false, 0, 1, 2, Shift::Lsl, 0).unwrap(), 0x0B020020);
        assert!(enc_add_reg(true, 0, 1, 2, Shift::Lsl, 64).is_err());
    }

    #[test]
    fn cmp_cmn_reg() {
        assert_eq!(enc_cmp_reg(true, 1, 2, Shift::Lsl, 0).unwrap(), 0xEB02003F);
        assert_eq!(enc_cmn_reg(true, 0, 1, Shift::Lsl, 0).unwrap(), 0xAB01001F);
        assert_eq!(enc_adds_reg(true, 0, 1, 2, Shift::Lsl, 0).unwrap(), 0xAB020020);
        assert_eq!(enc_subs_reg(true, 0, 1, 2, Shift::Lsl, 0).unwrap(), 0xEB020020);
    }

    #[test]
    fn neg_mov_reg() {
        assert_eq!(enc_neg(true, 0, 1), 0xCB0103E0);
        assert_eq!(enc_mov_reg(true, 0, 1), 0xAA0103E0);
    }

    #[test]
    fn logical_reg() {
        assert_eq!(enc_and_reg(true, 0, 1, 2, Shift::Lsl, 0).unwrap(), 0x8A020020);
        assert_eq!(enc_orr_reg(true, 0, 1, 2, Shift::Lsl, 0).unwrap(), 0xAA020020);
        assert_eq!(enc_eor_reg(true, 0, 1, 2, Shift::Lsl, 0).unwrap(), 0xCA020020);
        assert_eq!(enc_tst_reg(true, 0, 1), 0xEA01001F);
        assert_eq!(enc_ands_reg(true, 0, 1, 2, Shift::Lsl, 0).unwrap(), 0xEA020020);
        // Shifted form: and x0, x1, x2, lsr #3.
        assert_eq!(enc_and_reg(true, 0, 1, 2, Shift::Lsr, 3).unwrap(), 0x8A420C20);
    }

    #[test]
    fn csel_family() {
        assert_eq!(enc_csel_op(true, 0, 1, 2, Cond::Eq), 0x9A820020);
        assert_eq!(enc_csinc(true, 0, 1, 2, Cond::Eq), 0x9A820420);
        assert_eq!(enc_csinv(true, 0, 1, 2, Cond::Eq), 0xDA820020);
        assert_eq!(enc_csneg(true, 0, 1, 2, Cond::Eq), 0xDA820420);
        assert_eq!(enc_csel_op(true, 0, 1, 2, Cond::Ne), 0x9A821020);
    }

    #[test]
    fn madd_msub_mul() {
        assert_eq!(enc_madd_op(true, 0, 1, 2, 3), 0x9B020C20);
        assert_eq!(enc_msub(true, 0, 1, 2, 3), 0x9B028C20);
        assert_eq!(enc_mul(true, 0, 1, 2), 0x9B027C20);
    }

    #[test]
    fn div() {
        assert_eq!(enc_sdiv(true, 0, 1, 2), 0x9AC20C20);
        assert_eq!(enc_udiv(true, 0, 1, 2), 0x9AC20820);
        assert_eq!(enc_sdiv(false, 0, 1, 2), 0x1AC20C20);
    }

    #[test]
    fn shift_reg() {
        assert_eq!(enc_lsl_reg(true, 0, 1, 2), 0x9AC22020);
        assert_eq!(enc_lsr_reg(true, 0, 1, 2), 0x9AC22420);
        assert_eq!(enc_asr_reg(true, 0, 1, 2), 0x9AC22820);
    }

    #[test]
    fn bitfield() {
        assert_eq!(enc_sxtw(0, 1), 0x93407C20);
        assert_eq!(enc_lsl_imm(true, 0, 1, 3).unwrap(), 0xD37DF020);
        assert_eq!(enc_lsr_imm(true, 0, 1, 3).unwrap(), 0xD343FC20);
        assert_eq!(enc_asr_imm(true, 0, 1, 3).unwrap(), 0x9343FC20);
        assert_eq!(enc_sxtb(true, 0, 1), enc_sbfm(true, 0, 1, 0, 7).unwrap());
        assert_eq!(enc_sxth(true, 0, 1), enc_sbfm(true, 0, 1, 0, 15).unwrap());
        assert_eq!(enc_uxtb(true, 0, 1), enc_ubfm(true, 0, 1, 0, 7).unwrap());
        assert_eq!(enc_uxth(true, 0, 1), enc_ubfm(true, 0, 1, 0, 15).unwrap());
        // 32-bit immediate shifts use element size 32.
        assert_eq!(enc_lsl_imm(false, 0, 1, 3).unwrap(), 0x531D7020);
        assert!(enc_lsl_imm(true, 0, 1, 64).is_err());
    }

    // ----- loads and stores -----

    #[test]
    fn ldst_uoff() {
        assert_eq!(enc_ldr_uoff(MemSize::X64, 0, 1, 16).unwrap(), 0xF9400820);
        assert_eq!(enc_str_uoff(MemSize::X64, 0, 1, 16).unwrap(), 0xF9000820);
        assert_eq!(enc_ldr_uoff(MemSize::W32, 0, 1, 4).unwrap(), 0xB9400420);
        assert_eq!(enc_str_uoff(MemSize::W32, 0, 1, 4).unwrap(), 0xB9000420);
        assert_eq!(enc_ldrb(0, 1, 0).unwrap(), 0x39400020);
        assert_eq!(enc_strb(0, 1, 0).unwrap(), 0x39000020);
        assert_eq!(enc_ldrh(0, 1, 0).unwrap(), 0x79400020);
        assert_eq!(enc_strh(0, 1, 0).unwrap(), 0x79000020);
        assert_eq!(enc_ldrsw(0, 1, 4).unwrap(), 0xB9800420);
        assert_eq!(enc_ldrsw(0, 1, 0).unwrap(), 0xB9800020);
        // Unaligned / out-of-range offsets are rejected.
        assert!(enc_ldr_uoff(MemSize::X64, 0, 1, 4).is_err());
        assert!(enc_ldr_uoff(MemSize::X64, 0, 1, 32768).is_err());
        assert!(enc_ldrh(0, 1, 1).is_err());
    }

    #[test]
    fn ldst_indexed() {
        assert_eq!(enc_ldr_pre(MemSize::X64, 0, SP, 16).unwrap(), 0xF8410FE0);
        assert_eq!(enc_str_pre(MemSize::X64, 0, SP, -16).unwrap(), 0xF81F0FE0);
        assert_eq!(enc_ldr_post(MemSize::X64, 0, SP, 16).unwrap(), 0xF84107E0);
        assert_eq!(enc_str_post(MemSize::X64, 0, SP, 16).unwrap(), 0xF80107E0);
        assert_eq!(enc_ldur(MemSize::X64, 0, 1, 8).unwrap(), 0xF8408020);
        assert_eq!(enc_stur(MemSize::X64, 0, 1, -8).unwrap(), 0xF81F8020);
        // LDTR is the unprivileged form — distinct from pre-index.
        assert_eq!(enc_ldtr(MemSize::X64, 0, SP, 16).unwrap(), 0xF8410BE0);
        assert!(enc_ldr_pre(MemSize::X64, 0, SP, 256).is_err());
        assert!(enc_ldr_pre(MemSize::X64, 0, SP, -257).is_err());
    }

    #[test]
    fn ldp_stp() {
        assert_eq!(enc_ldp(true, 0, 1, 2, 16).unwrap(), 0xA9410440);
        assert_eq!(enc_stp(true, 0, 1, SP, 16).unwrap(), 0xA90107E0);
        assert_eq!(enc_stp_pre(true, 0, 1, SP, -16).unwrap(), 0xA9BF07E0);
        assert_eq!(enc_ldp_post(true, 29, 30, SP, 16).unwrap(), 0xA8C17BFD);
        // The §2.6.2 prologue word and the §2.6.6 stub-helper word.
        assert_eq!(enc_stp_pre(true, 29, 30, SP, -16).unwrap(), 0xA9BF7BFD);
        assert_eq!(enc_stp_pre(true, 16, 17, SP, -16).unwrap(), 0xA9BF47F0);
        // 32-bit pair.
        assert_eq!(enc_ldp(false, 0, 1, 2, 8).unwrap(), 0x29410440);
        assert!(enc_stp(true, 0, 1, SP, 512).is_err());
        assert!(enc_stp(true, 0, 1, SP, 4).is_err());
    }

    #[test]
    fn ldr_literal() {
        assert_eq!(enc_ldr_literal(false, 16, 2).unwrap(), 0x18000050);
        assert_eq!(enc_ldr_literal(true, 0, 0).unwrap(), 0x58000000);
        assert_eq!(enc_ldr_literal_from_pc(false, 16, 0x1000, 0x1008).unwrap(), 0x18000050);
        assert!(enc_ldr_literal(true, 0, 524288).is_err());
        assert!(enc_ldr_literal_from_pc(true, 0, 0x1000, 0x1001).is_err());
    }

    // ----- branches, calls, returns -----

    #[test]
    fn adr_adrp() {
        assert_eq!(enc_adr(0, 0x100).unwrap(), 0x10000800);
        assert_eq!(enc_adrp(0, 1).unwrap(), 0xB0000000);
        assert_eq!(enc_adr(0, 0).unwrap(), 0x10000000);
        assert_eq!(enc_adrp(0, 0).unwrap(), 0x90000000);
        // Negative offsets use the 21-bit two's-complement form.
        assert_eq!(enc_adr(0, -4).unwrap(), 0x10FFFFE0);
        assert_eq!(enc_adrp_from_pc(0, 0x1010_0000, 0x1000_0000).unwrap(), 0x90FFF800);
        assert!(enc_adr(0, 1048576).is_err());
        assert!(enc_adrp(0, 1048576).is_err());
    }

    #[test]
    fn b_bl() {
        assert_eq!(enc_b_op(0).unwrap(), 0x14000000);
        assert_eq!(enc_bl(0).unwrap(), 0x94000000);
        assert_eq!(enc_b_op(0x40).unwrap(), 0x14000040);
        assert_eq!(enc_b_from_pc(0x1000, 0x1100).unwrap(), 0x14000040);
        assert_eq!(enc_bl_from_pc(0x1000, 0x1100).unwrap(), 0x94000040);
        assert!(enc_b_op(33554432).is_err());
        assert!(enc_b_from_pc(0x1000, 0x1001).is_err());
    }

    #[test]
    fn bcond() {
        assert_eq!(enc_bcond(Cond::Eq, 0x10).unwrap(), 0x54000200);
        assert_eq!(enc_bcond(Cond::Ne, 0x10).unwrap(), 0x54000201);
        assert_eq!(enc_bcond(Cond::Ge, 0x10).unwrap(), 0x5400020A);
        assert_eq!(enc_bcond(Cond::Lt, 0x10).unwrap(), 0x5400020B);
        assert_eq!(enc_bcond_from_pc(Cond::Eq, 0x1000, 0x1040).unwrap(), 0x54000200);
        assert!(enc_bcond(Cond::Eq, 524288).is_err());
    }

    #[test]
    fn cbz_cbnz() {
        assert_eq!(enc_cbz_op(true, 0, 0x10).unwrap(), 0xB4000200);
        assert_eq!(enc_cbnz(true, 0, 0x10).unwrap(), 0xB5000200);
        assert_eq!(enc_cbz_op(false, 0, 0x10).unwrap(), 0x34000200);
        assert_eq!(enc_cbz_from_pc(true, 0, 0x1000, 0x1040).unwrap(), 0xB4000200);
        assert!(enc_cbz_op(true, 0, 524288).is_err());
    }

    #[test]
    fn tbz_tbnz() {
        assert_eq!(enc_tbz_op(0, 5, 0x10).unwrap(), 0x36280200);
        assert_eq!(enc_tbnz(0, 5, 0x10).unwrap(), 0x37280200);
        assert_eq!(enc_tbz_op(1, 35, 0x08).unwrap(), 0xB6180101);
        assert_eq!(enc_tbz_from_pc(0, 5, 0x1000, 0x1040).unwrap(), 0x36280200);
        assert!(enc_tbz_op(0, 64, 0).is_err());
        assert!(enc_tbz_op(0, 5, 8192).is_err());
    }

    #[test]
    fn ret_br_blr_nop() {
        assert_eq!(enc_ret(), 0xD65F03C0);
        assert_eq!(enc_ret_reg(16), 0xD65F0200);
        assert_eq!(enc_br(16), 0xD61F0200);
        assert_eq!(enc_blr(16), 0xD63F0200);
        assert_eq!(enc_nop(), 0xD503201F);
    }

    #[test]
    fn load_store_exclusive() {
        // Words cross-checked against capstone (see
        // tools/verify_arm64_encodings.py): `ldaxr x11, [x9]`,
        // `stxr w12, x10, [x9]`, `stlr xzr, [x9]`, `yield`.
        assert_eq!(enc_ldaxr(11, 9), 0xC85FFD2B);
        assert_eq!(enc_stxr(12, 10, 9), 0xC80C7D2A);
        assert_eq!(enc_stlr(31, 9), 0xC89FFD3F);
        assert_eq!(enc_yield(), 0xD503203F);
    }

    // ----- floating-point -----

    #[test]
    fn cvt_int_float() {
        assert_eq!(enc_scvtf(0, 1, false, false), 0x1E220020);
        assert_eq!(enc_scvtf(0, 1, true, true), 0x9E620020);
        assert_eq!(enc_ucvtf(0, 1, false, false), 0x1E230020);
        assert_eq!(enc_fcvtzs(0, 1, false, false), 0x1E380020);
        assert_eq!(enc_fcvtzs(0, 1, true, true), 0x9E780020);
        assert_eq!(enc_fcvtzu(0, 1, false, false), 0x1E390020);
        assert_eq!(enc_fcvtms(0, 1, false, false), 0x1E300020);
    }

    #[test]
    fn farith2() {
        assert_eq!(enc_fadd(0, 1, 2, false), 0x1E222820);
        assert_eq!(enc_fsub(0, 1, 2, false), 0x1E223820);
        assert_eq!(enc_fmul(0, 1, 2, false), 0x1E220820);
        assert_eq!(enc_fdiv(0, 1, 2, false), 0x1E221820);
        assert_eq!(enc_fadd(0, 1, 2, true), 0x1E622820);
        assert_eq!(enc_fmax(0, 1, 2, false), 0x1E224820);
        assert_eq!(enc_fmin(0, 1, 2, false), 0x1E225820);
    }

    #[test]
    fn fmadd_fmsub() {
        assert_eq!(enc_fmadd(0, 1, 2, 3, true), 0x1F420C20);
        assert_eq!(enc_fmsub(0, 1, 2, 3, true), 0x1F428C20);
    }

    #[test]
    fn fcmp() {
        assert_eq!(enc_fcmp(1, 2, false), 0x1E222020);
        assert_eq!(enc_fcmp(1, 2, true), 0x1E622020);
    }

    #[test]
    fn fcvt() {
        assert_eq!(enc_fcvt(0, 1, false, true), 0x1E22C020);
        assert_eq!(enc_fcvt(0, 1, true, false), 0x1E624020);
    }

    #[test]
    fn f1src() {
        assert_eq!(enc_fmov_reg(0, 1, false), 0x1E204020);
        assert_eq!(enc_fmov_reg(0, 1, true), 0x1E604020);
        assert_eq!(enc_fabs(0, 1, false), 0x1E20C020);
        assert_eq!(enc_fneg(0, 1, false), 0x1E214020);
        assert_eq!(enc_fsqrt(0, 1, false), 0x1E21C020);
        assert_eq!(enc_fsqrt(0, 1, true), 0x1E61C020);
        assert_eq!(enc_frintn(0, 1, false), 0x1E244020);
        assert_eq!(enc_frintp(0, 1, false), 0x1E24C020);
        assert_eq!(enc_frintm(0, 1, false), 0x1E254020);
        assert_eq!(enc_frintz(0, 1, false), 0x1E25C020);
    }

    #[test]
    fn fmov_gpr() {
        assert_eq!(enc_fmov_gpr_to_fp(0, 1, false, false), 0x1E270020);
        assert_eq!(enc_fmov_fp_to_gpr(0, 1, false, false), 0x1E260020);
        assert_eq!(enc_fmov_gpr_to_fp(0, 1, true, true), 0x9E670020);
        assert_eq!(enc_fmov_fp_to_gpr(0, 1, true, true), 0x9E660020);
    }

    #[test]
    fn fmov_imm() {
        assert_eq!(encode_fmov_imm8(1.0), Some(0x70));
        assert_eq!(encode_fmov_imm8(0.5), Some(0x60));
        assert_eq!(encode_fmov_imm8(2.0), Some(0x00));
        assert_eq!(encode_fmov_imm8(-1.0), Some(0xF0));
        assert_eq!(encode_fmov_imm8(0.0), None);
        assert_eq!(encode_fmov_imm8(3.0), Some(0x08));
        assert_eq!(encode_fmov_imm8(1.5), Some(0x78));
        assert_eq!(encode_fmov_imm8(0.1), None);
        assert_eq!(enc_fmov_imm(0, 1.0, false).unwrap(), 0x1E2E1000);
        assert_eq!(enc_fmov_imm(0, 1.0, true).unwrap(), 0x1E6E1000);
        assert!(enc_fmov_imm(0, 0.0, false).is_err());
    }

    // ----- emitter behaviour -----

    #[test]
    fn emitter_appends_little_endian_and_patches() {
        let mut e = Arm64Emitter::new();
        e.add_imm(true, 0, 1, 42, false).unwrap();
        e.movk(true, 0, 0x1234, 16).unwrap();
        e.ret();
        assert_eq!(e.len(), 12);
        assert_eq!(e.word_at(0), 0x9100A820);
        assert_eq!(e.word_at(4), 0xF2A24680);
        assert_eq!(e.word_at(8), 0xD65F03C0);
        assert_eq!(e.bytes(), &[0x20, 0xA8, 0x00, 0x91, 0x80, 0x46, 0xA2, 0xF2, 0xC0, 0x03, 0x5F, 0xD6]);
        // Patch the first word in place (branch-fixup use).
        e.patch(0, 0x14000000);
        assert_eq!(e.word_at(0), 0x14000000);
        patch_u32(&mut e.buf, 4, 0xD503201F);
        assert_eq!(e.word_at(4), 0xD503201F);
    }

    #[test]
    fn emitter_mov_imm64_sequence() {
        let mut e = Arm64Emitter::new();
        e.mov_imm64(0, 0x123456789ABCDEF0);
        assert_eq!(e.len(), 16);
        assert_eq!(e.word_at(0), enc_movz(true, 0, 0xDEF0, 0).unwrap());
        assert_eq!(e.word_at(12), enc_movk(true, 0, 0x1234, 48).unwrap());
    }

    #[test]
    fn prologue_epilogue_sequence() {
        // The §2.6.2 non-leaf prologue/epilogue, as phase 3 will emit it.
        let mut e = Arm64Emitter::new();
        e.stp_pre(true, 29, 30, SP, -16).unwrap();
        e.mov_reg(true, 29, SP);
        e.sub_imm(true, SP, SP, 32, false).unwrap();
        e.add_imm(true, SP, SP, 32, false).unwrap();
        e.ldp_post(true, 29, 30, SP, 16).unwrap();
        e.ret();
        assert_eq!(e.word_at(0), 0xA9BF7BFD);
        assert_eq!(e.word_at(4), 0xAA1F03FD); // mov x29, sp
        assert_eq!(e.word_at(8), 0xD10083FF);
        assert_eq!(e.word_at(12), 0x910083FF);
        assert_eq!(e.word_at(16), 0xA8C17BFD);
        assert_eq!(e.word_at(20), 0xD65F03C0);
    }
}
