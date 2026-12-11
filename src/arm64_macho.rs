// Mach-O writer for macOS aarch64 (Apple Silicon).
//
// Builds a complete Mach-O 64-bit arm64 executable from the
// `Arm64Output` of `src/arm64_emit.rs` (see docs/design/WINDOWS-MACOS.md
// §2.6): 32-byte `mach_header_64`, the §2.6.4 load commands in
// order, 16 KiB pages (`__text` at file offset 0x4000,
// `__TEXT` vmaddr 0x100000000), 12-byte `adrp`/`ldr`/`br`
// stubs, the 24-byte stub-helper header + 12-byte entries, the
// classic `LC_DYLD_INFO_ONLY` opcode streams, symbol tables,
// a deterministic `LC_UUID`, and the ad-hoc CodeDirectory
// 0x20400 signature (computed last, after every other byte —
// including the UUID — is final).
//
// The phase-3 emitter resolves its fixups against a
// provisional layout (code at 0x100004000, stubs, rodata);
// this writer re-resolves the retained fixup list against
// the real layout, so no provisional address leaks into the
// output. The seven writable quads at the rodata tail move to
// `__DATA.__data` after the 8-byte `__dyld_private` word,
// exactly as `resolve_fixups_macos` does for x86-64.

use crate::arm64::{
    enc_add_imm, enc_adrp_from_pc, enc_b_from_pc, enc_bl_from_pc, enc_bcond_from_pc,
    enc_cbz_from_pc, enc_cbnz_from_pc, enc_ldr_literal, enc_ldr_uoff, enc_stp_pre, MemSize,
    SP,
};
use crate::arm64_emit::{
    emit_arm64_program, Arm64BranchForm, Arm64FixupKind, Arm64Output, MAC64_DATA_QUADS_BYTES,
};
use crate::ir::IrProgram;

/// Mach-O `__TEXT` base (docs/design/WINDOWS-MACOS.md §2.6.5).
const MAC64_TEXT_VADDR: u64 = 0x1_0000_0000;
/// arm64 page size: 16 KiB (docs/design/WINDOWS-MACOS.md §2.6.4).
const MAC64_PAGE: u64 = 0x4000;
/// File offset of `__text` (the header + load commands occupy
/// the first 16 KiB page).
const MAC64_TEXT_OFF: u64 = 0x4000;
/// `__PAGEZERO` size: 4 GiB guard reservation.
const MAC64_PAGEZERO_SIZE: u64 = 0x1_0000_0000;
/// `CPU_TYPE_ARM64` (docs/design/WINDOWS-MACOS.md §2.6.4).
const MAC64_CPU_TYPE: u32 = 0x0100000C;
/// `CPU_SUBTYPE_ARM64_ALL`.
const MAC64_CPU_SUBTYPE: u32 = 0;

/// The 21 libSystem imports, in the same order as
/// `MAC_IMPORTS` in `src/elf.rs` and `MAC64_IMPORTS` in
/// `src/arm64_emit.rs` (this list mirrors them; it is not
/// shared because `elf.rs` is owned by the parallel
/// coordinators). The Mach-O writer adds the leading
/// underscore (`_mmap`, …) in the lazy-bind stream and the
/// symbol table. `dyld_stub_binder` is NOT in this list: it
/// is bound non-lazily into the `__got` slot (see
/// `write_macho_arm64`), and its bind-stream name carries no
/// underscore.
const ARM64_MAC_IMPORTS: &[&str] = &[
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
    "pthread_mutex_trylock",
    "pthread_mutex_unlock",
    "read",
    "write",
];

/// Layout of a Mach-O arm64 file produced by
/// `write_macho_arm64`, computed once from the code + rodata
/// sizes so `resolve_fixups_arm64` and `write_macho_arm64`
/// agree on every address (see docs/design/WINDOWS-MACOS.md §2.6.5).
/// Unlike x86-64 (§2.5.3), a file offset inside `__TEXT`
/// does NOT map 1:1 onto `vmaddr - 0x100000000`: `__text`
/// starts at file offset 0x4000, so
/// `fileoff == vmaddr - 0x100000000 + 0x4000` there.
struct MachoArm64Layout {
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
    /// length (rodata without the 56-byte writable-quad tail,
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

fn macho_arm64_layout(code_len: usize, rodata_len: usize) -> MachoArm64Layout {
    let stubs_len = ARM64_MAC_IMPORTS.len() * 12;
    let helper_len = 24 + ARM64_MAC_IMPORTS.len() * 12;
    let const_len = rodata_len - MAC64_DATA_QUADS_BYTES;
    let text_vaddr = MAC64_TEXT_VADDR + MAC64_TEXT_OFF;
    // The code is a sequence of 4-byte words; align the stubs
    // defensively (the gap, if any, stays zero).
    let stubs_off = code_len.next_multiple_of(4);
    let helper_off = stubs_off + stubs_len;
    let const_off = helper_off + helper_len;
    let text_filesz = align_up(MAC64_TEXT_OFF + (const_off + const_len) as u64, MAC64_PAGE);
    let data_fileoff = text_filesz;
    let data_vaddr = MAC64_TEXT_VADDR + data_fileoff;
    // `__data` is 8 (`__dyld_private`) + 56 (seven writable
    // quads) = 64 bytes, so the lazy pointers start at data +
    // 64 and the single `__got` slot at data + 232 (64 + 21*8).
    let data_end = 8 + MAC64_DATA_QUADS_BYTES as u64;
    MachoArm64Layout {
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
        // `__data` is 64 bytes (8-byte `__dyld_private` word
        // + the seven writable quads), so the lazy pointers start
        // at data + 64 and the single `__got` slot at data + 232.
        la_vaddr: data_vaddr + data_end,
        got_vaddr: data_vaddr + data_end + (ARM64_MAC_IMPORTS.len() * 8) as u64,
        linkedit_fileoff: data_fileoff + MAC64_PAGE,
        linkedit_vaddr: MAC64_TEXT_VADDR + data_fileoff + MAC64_PAGE,
    }
}

/// Emit a Ferra program as a Mach-O 64-bit arm64 executable
/// (see docs/design/WINDOWS-MACOS.md §2.6). `ident` is the CodeDirectory
/// identifier: the output file's stem (e.g. `fib`).
/// Structural only: no macOS runner exists on the Linux build
/// host, so execution is unverified (see docs/design/WINDOWS-MACOS.md §7.7).
pub fn emit_macos_arm64(prog: &IrProgram, ident: &str) -> Result<Vec<u8>, String> {
    let mut out = emit_arm64_program(prog)?;
    let layout = macho_arm64_layout(out.code.len(), out.rodata.len());
    let main_off = *out
        .symbols
        .get("main")
        .ok_or_else(|| "internal error: unresolved code symbol `main`".to_string())?;
    let entry_off = *out
        .symbols
        .get("ferra_macos_entry_arm64")
        .ok_or_else(|| "internal error: unresolved code symbol `ferra_macos_entry_arm64`".to_string())?;
    let mut code = std::mem::take(&mut out.code);
    resolve_fixups_arm64(&mut code, &out, &layout)?;
    Ok(write_macho_arm64(
        &code,
        &out.rodata,
        &layout,
        main_off,
        entry_off,
        ident,
    ))
}

/// Patch every arm64 fixup against the real Mach-O layout.
/// Code and local labels resolve against `__text`; `.rodata`
/// symbols resolve against `__const`, EXCEPT the seven writable
/// quads at the rodata tail, which live in `__DATA.__data`
/// after the 8-byte `__dyld_private` word; imports resolve
/// to the `__stubs` slot for that symbol. This re-resolves
/// the fixups the phase-3 emitter already resolved against
/// its provisional layout — the `enc_*_from_pc` helpers
/// recompute each word from scratch (keeping only the
/// register field of the placeholder), so the provisional
/// addresses never leak into the output.
fn resolve_fixups_arm64(
    code: &mut [u8],
    out: &Arm64Output,
    layout: &MachoArm64Layout,
) -> Result<(), String> {
    // The seven writable quads are the last 56 bytes of the
    // rodata buffer (`build_rodata` appends them last).
    let quads_base = out.rodata.len() - MAC64_DATA_QUADS_BYTES;
    for fx in &out.fixups {
        let target = match &fx.kind {
            Arm64FixupKind::Code(name) => match out.symbols.get(name) {
                Some(&off) => layout.text_vaddr + off as u64,
                None => {
                    return Err(format!(
                        "internal error: unresolved code symbol `{name}` \
                         (no such function — is `main` missing?)"
                    ))
                }
            },
            Arm64FixupKind::Data(name) => match out.data.get(name) {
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
            Arm64FixupKind::Label(f, l) => match out.labels.get(&(*f, *l)) {
                Some(&off) => layout.text_vaddr + off as u64,
                None => {
                    return Err(format!(
                        "internal error: unresolved label L{l} in function {f}"
                    ))
                }
            },
            Arm64FixupKind::Local(name) => {
                match out.locals.get(&(fx.scope.clone(), name.clone())) {
                    Some(&off) => layout.text_vaddr + off as u64,
                    None => {
                        return Err(format!(
                            "internal error: unresolved local label `{name}` in `{}`",
                            fx.scope
                        ))
                    }
                }
            }
            Arm64FixupKind::Import(name) => {
                match ARM64_MAC_IMPORTS.iter().position(|n| *n == name) {
                    Some(i) => layout.stubs_vaddr + (i * 12) as u64,
                    None => {
                        return Err(format!(
                            "internal error: unresolved macOS import `{name}`"
                        ))
                    }
                }
            }
        };
        let pc = layout.text_vaddr + fx.pos as u64;
        let old = u32::from_le_bytes(code[fx.pos..fx.pos + 4].try_into().unwrap());
        match fx.branch {
            Arm64BranchForm::Bl => {
                let w = enc_bl_from_pc(pc, target)?;
                code[fx.pos..fx.pos + 4].copy_from_slice(&w.to_le_bytes());
            }
            Arm64BranchForm::B => {
                let w = enc_b_from_pc(pc, target)?;
                code[fx.pos..fx.pos + 4].copy_from_slice(&w.to_le_bytes());
            }
            Arm64BranchForm::Bcond(cond) => {
                let w = enc_bcond_from_pc(cond, pc, target)?;
                code[fx.pos..fx.pos + 4].copy_from_slice(&w.to_le_bytes());
            }
            Arm64BranchForm::Cbz(sf64) => {
                let rt = (old & 0x1f) as u8;
                let w = enc_cbz_from_pc(sf64, rt, pc, target)?;
                code[fx.pos..fx.pos + 4].copy_from_slice(&w.to_le_bytes());
            }
            Arm64BranchForm::Cbnz(sf64) => {
                let rt = (old & 0x1f) as u8;
                let w = enc_cbnz_from_pc(sf64, rt, pc, target)?;
                code[fx.pos..fx.pos + 4].copy_from_slice(&w.to_le_bytes());
            }
            Arm64BranchForm::AdrpAdd { add_off } => {
                let rd = (old & 0x1f) as u8;
                let adrp = enc_adrp_from_pc(rd, pc, target)?;
                code[fx.pos..fx.pos + 4].copy_from_slice(&adrp.to_le_bytes());
                let add = enc_add_imm(true, rd, rd, (target & 0xfff) as u32, false)?;
                code[add_off..add_off + 4].copy_from_slice(&add.to_le_bytes());
            }
        }
    }
    Ok(())
}

// ---------- little helpers (mirroring src/elf.rs) ----------

fn put_u32(out: &mut [u8], off: usize, v: u32) {
    out[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_u32_be(out: &mut [u8], off: usize, v: u32) {
    out[off..off + 4].copy_from_slice(&v.to_be_bytes());
}

fn put_u64(out: &mut [u8], off: usize, v: u64) {
    out[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn put_u64_be(out: &mut [u8], off: usize, v: u64) {
    out[off..off + 8].copy_from_slice(&v.to_be_bytes());
}

fn align_up(v: u64, align: u64) -> u64 {
    v.div_ceil(align) * align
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
/// `main_vaddr` (same shape as `build_export_trie` in
/// `src/elf.rs`): root node with one child, the child node
/// with a terminal entry (flags 0 =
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

// ---------- Mach-O arm64 writer (docs/design/WINDOWS-MACOS.md §2.6) ----------

/// Mach-O 64-bit header + load commands + segments for the
/// macOS aarch64 target (see docs/design/WINDOWS-MACOS.md §2.6).
/// `main_off` is the offset of `main` in `code` (for the
/// `_main` export and the symtab); `entry_off` is the offset
/// of `ferra_macos_entry_arm64` in `code` (for `LC_MAIN`).
fn write_macho_arm64(
    code: &[u8],
    rodata: &[u8],
    layout: &MachoArm64Layout,
    main_off: usize,
    entry_off: usize,
    ident: &str,
) -> Vec<u8> {
    let main_vaddr = layout.text_vaddr + main_off as u64;
    let n_imports = ARM64_MAC_IMPORTS.len();
    // `__data` offsets: the 8-byte `__dyld_private` word, then
    // the seven writable quads, then the lazy-pointer slots,
    // then the single `__got` slot.
    let la_off = 8 + MAC64_DATA_QUADS_BYTES;
    let got_off = la_off + n_imports * 8;
    // --- dyld info streams (in __LINKEDIT, in this order) ---
    // Rebase: one REBASE_TYPE_POINTER entry per __la_symbol_ptr
    // slot — each slot initially holds an absolute address (its
    // __stub_helper entry), so dyld must add the ASLR slide.
    // Segment indices are 0-based over the LC_SEGMENT_64s in
    // file order (__PAGEZERO=0, __TEXT=1, __DATA=2, __LINKEDIT=3).
    let mut rebase = vec![0x11u8]; // REBASE_OPCODE_SET_TYPE_IMM(1)
    rebase.push(0x20); // REBASE_OPCODE_SET_SEGMENT_AND_OFFSET_ULEB
    uleb(2, &mut rebase); // __DATA
    uleb(la_off as u64, &mut rebase); // offset of the first lazy-pointer slot
    rebase.push(0x60); // REBASE_OPCODE_DO_REBASE_ULEB_TIMES
    uleb(n_imports as u64, &mut rebase);
    rebase.push(0x00); // REBASE_OPCODE_DONE
    // Bind: exactly one entry — `dyld_stub_binder` (no leading
    // underscore), bound non-lazily at load time from libSystem
    // (ordinal 1) into the single `__got` slot.
    let mut bind = vec![0x70u8]; // BIND_OPCODE_SET_SEGMENT_AND_OFFSET_ULEB
    uleb(2, &mut bind); // __DATA
    uleb(got_off as u64, &mut bind); // offset of the __got slot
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
    // __stub_helper entry for that import loads it.
    let mut lazy_bind = Vec::new();
    let mut lazy_offs = Vec::new();
    for (i, name) in ARM64_MAC_IMPORTS.iter().enumerate() {
        lazy_offs.push(lazy_bind.len());
        lazy_bind.push(0x70); // BIND_OPCODE_SET_SEGMENT_AND_OFFSET_ULEB
        uleb(2, &mut lazy_bind); // __DATA
        uleb((la_off + i * 8) as u64, &mut lazy_bind); // this slot's offset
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
    for name in ARM64_MAC_IMPORTS {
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
    // CodeDirectory 0x20400 (docs/design/WINDOWS-MACOS.md §2.6.8): 88-byte
    // header, identifier first, then the page hashes.
    let cd_len = 88 + ident.len() + 1 + 32 * n_code_slots as usize;
    let sig_len = align_up(20 + cd_len as u64, 16);
    let total = sig_off + sig_len;
    let linkedit_filesz = total - le;
    let linkedit_vmsize = align_up(linkedit_filesz, MAC64_PAGE);
    // --- load commands (13, in the §2.6.4 order) ---
    let mut cmds = Vec::new();
    let seg = |cmds: &mut Vec<u8>, name: &str, vmaddr: u64, vmsize: u64, fileoff: u64,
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
    seg(&mut cmds, "__PAGEZERO", 0, MAC64_PAGEZERO_SIZE, 0, 0, 0, 0, 0);
    let text_at = cmds.len();
    seg(
        &mut cmds,
        "__TEXT",
        MAC64_TEXT_VADDR,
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
        MAC64_TEXT_OFF,
        2,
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
        (n_imports * 12) as u64,
        MAC64_TEXT_OFF + layout.stubs_off as u64,
        2,
        0x80000408, // S_SYMBOL_STUBS | S_ATTR_PURE_INSTRUCTIONS | S_ATTR_SOME_INSTRUCTIONS
        12,         // reserved1: stub size
        n_imports as u32, // reserved2: stub count
    );
    put_section(
        &mut cmds,
        text_at + 72 + 160,
        "__stub_helper",
        "__TEXT",
        layout.helper_vaddr,
        (24 + n_imports * 12) as u64,
        MAC64_TEXT_OFF + layout.helper_off as u64,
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
        MAC64_TEXT_OFF + layout.const_off as u64,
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
        MAC64_PAGE,
        layout.data_fileoff,
        MAC64_PAGE,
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
        (8 + MAC64_DATA_QUADS_BYTES) as u64,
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
        layout.data_fileoff + la_off as u64,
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
        layout.data_fileoff + got_off as u64,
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
    let lc = |cmds: &mut Vec<u8>, cmd: u32, size: u32| {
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
    let at = lc(&mut cmds, 0x32, 24); // LC_BUILD_VERSION
    put_u32(&mut cmds, at + 8, 1); // platform: PLATFORM_MACOS
    put_u32(&mut cmds, at + 12, 0x000B0000); // minos 11.0
    put_u32(&mut cmds, at + 16, 0); // sdk
    put_u32(&mut cmds, at + 20, 0); // ntools
    let uuid_at = lc(&mut cmds, 0x1b, 24); // LC_UUID (bytes filled in below)
    let at = lc(&mut cmds, 0x80000028, 24); // LC_MAIN
    put_u64(&mut cmds, at + 8, MAC64_TEXT_OFF + entry_off as u64); // entryoff
    put_u64(&mut cmds, at + 16, 0); // stacksize
    let at = lc(&mut cmds, 0x1d, 16); // LC_CODE_SIGNATURE
    put_u32(&mut cmds, at + 8, sig_off as u32);
    put_u32(&mut cmds, at + 12, sig_len as u32);
    // The load commands must fit in the first 16 KiB page:
    // 32 (header) + sizeofcmds must be <= 0x4000.
    debug_assert!(32 + cmds.len() <= MAC64_TEXT_OFF as usize);
    // --- assemble the file ---
    let mut out = vec![0u8; total as usize];
    put_u32(&mut out, 0, 0xFEEDFACF); // MH_MAGIC_64
    put_u32(&mut out, 4, MAC64_CPU_TYPE); // CPU_TYPE_ARM64
    put_u32(&mut out, 8, MAC64_CPU_SUBTYPE); // CPU_SUBTYPE_ARM64_ALL
    put_u32(&mut out, 12, 2); // MH_EXECUTE
    put_u32(&mut out, 16, 13); // ncmds
    put_u32(&mut out, 20, cmds.len() as u32); // sizeofcmds
    put_u32(
        &mut out,
        24,
        0x1 | 0x4 | 0x80 | 0x200000, // MH_NOUNDEFS | MH_DYLDLINK | MH_TWOLEVEL | MH_PIE
    );
    put_u32(&mut out, 28, 0); // reserved
    out[32..32 + cmds.len()].copy_from_slice(&cmds);
    // __text: the emitted code.
    let text_base = MAC64_TEXT_OFF as usize;
    out[text_base..text_base + code.len()].copy_from_slice(code);
    // __stubs: one 12-byte `adrp x16, slot@page` /
    // `ldr x16, [x16, slot@pageoff]` / `br x16` per import
    // (docs/design/WINDOWS-MACOS.md §2.6.6).
    for i in 0..n_imports {
        let at = text_base + layout.stubs_off + i * 12;
        let stub_vaddr = layout.stubs_vaddr + (i * 12) as u64;
        let slot_vaddr = layout.la_vaddr + (i * 8) as u64;
        let adrp = enc_adrp_from_pc(16, stub_vaddr, slot_vaddr)
            .expect("arm64 stub ADRP in range");
        out[at..at + 4].copy_from_slice(&adrp.to_le_bytes());
        let ldr = enc_ldr_uoff(MemSize::X64, 16, 16, (slot_vaddr & 0xfff) as u32)
            .expect("arm64 stub LDR page offset in range");
        out[at + 4..at + 8].copy_from_slice(&ldr.to_le_bytes());
        out[at + 8..at + 12].copy_from_slice(&0xD61F0200u32.to_le_bytes()); // br x16
    }
    // __stub_helper: a 24-byte shared header, then one 12-byte
    // entry per import. Header: `adrp x17, __dyld_private@page`
    // / `add x17, x17, #pageoff` / `stp x16, x17, [sp, #-16]!`
    // / `adrp x16, __got@page` / `ldr x16, [x16, #pageoff]` /
    // `br x16`. Each entry: `ldr w16, <lazy-bind offset>` (the
    // literal is 8 bytes ahead) / `b <header>` /
    // `.long <lazy-bind offset>` (docs/design/WINDOWS-MACOS.md §2.6.6).
    let hbase = text_base + layout.helper_off;
    let adrp = enc_adrp_from_pc(17, layout.helper_vaddr, layout.data_vaddr)
        .expect("arm64 stub-helper ADRP in range");
    out[hbase..hbase + 4].copy_from_slice(&adrp.to_le_bytes());
    let add = enc_add_imm(true, 17, 17, (layout.data_vaddr & 0xfff) as u32, false)
        .expect("arm64 stub-helper ADD immediate in range");
    out[hbase + 4..hbase + 8].copy_from_slice(&add.to_le_bytes());
    let stp = enc_stp_pre(true, 16, 17, SP, -16).expect("arm64 stub-helper STP");
    out[hbase + 8..hbase + 12].copy_from_slice(&stp.to_le_bytes());
    let adrp = enc_adrp_from_pc(16, layout.helper_vaddr + 12, layout.got_vaddr)
        .expect("arm64 stub-helper ADRP in range");
    out[hbase + 12..hbase + 16].copy_from_slice(&adrp.to_le_bytes());
    let ldr = enc_ldr_uoff(MemSize::X64, 16, 16, (layout.got_vaddr & 0xfff) as u32)
        .expect("arm64 stub-helper LDR page offset in range");
    out[hbase + 16..hbase + 20].copy_from_slice(&ldr.to_le_bytes());
    out[hbase + 20..hbase + 24].copy_from_slice(&0xD61F0200u32.to_le_bytes()); // br x16
    for i in 0..n_imports {
        let at = hbase + 24 + i * 12;
        let entry_vaddr = layout.helper_vaddr + 24 + (i * 12) as u64;
        let ldr_lit = enc_ldr_literal(false, 16, 2).expect("arm64 stub-helper LDR literal");
        out[at..at + 4].copy_from_slice(&ldr_lit.to_le_bytes());
        let b = enc_b_from_pc(entry_vaddr + 4, layout.helper_vaddr)
            .expect("arm64 stub-helper branch in range");
        out[at + 4..at + 8].copy_from_slice(&b.to_le_bytes());
        out[at + 8..at + 12].copy_from_slice(&(lazy_offs[i] as u32).to_le_bytes());
    }
    // __const: rodata without the writable-quad tail.
    out[text_base + layout.const_off..text_base + layout.const_off + layout.const_len]
        .copy_from_slice(&rodata[..layout.const_len]);
    // __data: the `__dyld_private` word (zero; dyld fills it
    // in) followed by the seven writable quads (the rodata tail).
    let dbase = layout.data_fileoff as usize;
    out[dbase + 8..dbase + 8 + MAC64_DATA_QUADS_BYTES]
        .copy_from_slice(&rodata[rodata.len() - MAC64_DATA_QUADS_BYTES..]);
    // __la_symbol_ptr: each slot initially points at its
    // __stub_helper entry (dyld rebases these at load time,
    // then patches them with the bound address on first call).
    for i in 0..n_imports {
        let at = dbase + la_off + i * 8;
        let v = layout.helper_vaddr + 24 + (i * 12) as u64;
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
    // --- LC_UUID (deterministic, docs/design/WINDOWS-MACOS.md §9 Q11(m)) ---
    // The UUID is the first 16 bytes of the SHA-256 of
    // [0..codeLimit) with the UUID field zeroed (it is zero
    // here: nothing has written it yet, and the signature
    // lies at codeLimit, outside the hashed range). Two
    // builds of the same input therefore produce the same
    // UUID — and the same file.
    let uuid = crate::elf::sha256(&out[..code_limit as usize]);
    let uuid_file_off = 32 + uuid_at + 8;
    out[uuid_file_off..uuid_file_off + 16].copy_from_slice(&uuid[..16]);
    // --- code signature (last: the hashes cover [0..codeLimit)) ---
    // SuperBlob (magic 0xFADE0CC0, length, count=1, one index
    // entry {type 0, offset 20}) containing a single
    // CodeDirectory (magic 0xFADE0C02, SHA-256, page size 4096,
    // flags CS_ADHOC|CS_LINKER_SIGNED, identifier = the output
    // file's stem). Version 0x20400: 88-byte header, the
    // identifier first, then the page hashes; execSegBase /
    // execSegLimit / execSegFlags describe the main executable
    // segment (docs/design/WINDOWS-MACOS.md §2.6.8).
    let hash_off = 88 + ident.len() + 1;
    let ident_off = 88usize;
    let mut cd = vec![0u8; cd_len];
    put_u32_be(&mut cd, 0, 0xFADE0C02);
    put_u32_be(&mut cd, 4, cd_len as u32);
    put_u32_be(&mut cd, 8, 0x20400);
    put_u32_be(&mut cd, 12, 0x20002); // CS_ADHOC | CS_LINKER_SIGNED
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
    put_u32_be(&mut cd, 52, 0); // spare3
    put_u64_be(&mut cd, 56, code_limit as u64); // codeLimit64
    put_u64_be(&mut cd, 64, 0); // execSegBase: __TEXT file offset
    put_u64_be(&mut cd, 72, layout.text_filesz); // execSegLimit: __TEXT size
    put_u64_be(&mut cd, 80, 1); // execSegFlags: CS_EXECSEG_MAIN_BINARY
    for p in 0..n_code_slots as usize {
        let start = p * 4096;
        let end = (start + 4096).min(code_limit as usize);
        let hash = crate::elf::sha256(&out[start..end]);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_list_mirrors_arm64_emit() {
        // The writer's import list must stay identical to the
        // emitter's (`MAC64_IMPORTS` in `src/arm64_emit.rs`,
        // itself the mirror of `MAC_IMPORTS` in `src/elf.rs`):
        // the fixup resolver and the dyld streams both index
        // into it, so a drift would silently misbind imports.
        assert_eq!(ARM64_MAC_IMPORTS, crate::arm64_emit::MAC64_IMPORTS);
    }
}
